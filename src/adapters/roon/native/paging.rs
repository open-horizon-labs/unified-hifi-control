use super::{Graph, Method, ProjectionBudget, Reader, Schema, Session, Writer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::HashSet;

struct Query {
    kind: &'static str,
    retain: Method,
    release: Method,
    dispose: Method,
}
impl Query {
    fn for_method(method: Method) -> Result<Self> {
        use Method::*;
        let (kind, retain, release, dispose) = match method {
            TrackQuery => ("TrackLite", RetainPage, ReleasePage, Dispose),
            AlbumQuery => ("AlbumLite", AlbumRetainPage, AlbumReleasePage, AlbumDispose),
            PlaylistItems => (
                "PlaylistItem",
                PlaylistItemsRetainPage,
                PlaylistItemsReleasePage,
                PlaylistItemsDispose,
            ),
            _ => anyhow::bail!("not a virtual query"),
        };
        Ok(Self {
            kind,
            retain,
            release,
            dispose,
        })
    }
}

// Binding to the pushes during RetainPage is crucial. The graph also contains
// prior pages and unrelated objects (e.g. a now-playing album). Only the row's
// Data reference identifies a previously transmitted item on this page.
#[derive(Default)]
struct Rows {
    consumed: usize,
    ids: Vec<u64>,
    seen: HashSet<u64>,
    wrappers: Vec<u64>,
}
impl Rows {
    fn observe(&mut self, g: &Graph, kind: &str, want: usize) -> Option<()> {
        let pushes = g.pushed.as_ref()?;
        for &id in &pushes[self.consumed..] {
            let Some(o) = g.get(id) else {
                continue;
            };
            let row = o
                .kind
                .strip_prefix("VirtualQueryElement<")
                .and_then(|s| s.strip_suffix('>'))
                .and_then(|s| s.rsplit('.').next());
            let data = if row == Some(kind) {
                self.wrappers.push(id);
                o.reference("Data")
            } else if kind != "AlbumLite" && o.kind == kind {
                Some(id)
            } else {
                None
            };
            if let Some(oid) = data.filter(|v| self.seen.insert(*v)) {
                self.ids.push(oid);
            }
        }
        self.consumed = pushes.len();
        (self.ids.len() >= want
            && self.ids.iter().take(want).all(|id| {
                g.get(*id).is_some_and(|o| {
                    o.loaded
                        && o.kind == kind
                        && (kind != "PlaylistItem"
                            || o.reference("Track")
                                .and_then(|id| g.get(id))
                                .is_some_and(|t| t.loaded))
                })
            }))
        .then_some(())
    }
}

impl Session {
    pub(super) async fn page(
        &mut self,
        target: u64,
        method: Method,
        profile: &[u8],
        criteria: Vec<u8>,
        offset: u32,
        limit: u32,
    ) -> Result<Value> {
        let query = Query::for_method(method)?;
        ensure!(
            (1..=1000).contains(&limit) && offset <= i32::MAX as u32 - limit,
            "invalid native page"
        );
        let params = self.inline(
            Schema::VirtualQueryParameters,
            &[("PageSize", Writer::new().int(100).finish())],
        )?;
        let args = Writer::new()
            .sooid(profile)
            .bytes(&criteria)
            .bytes(&params)
            .finish();
        let payload = self.call(target, method, args).await?;
        let oid = Reader::new(&payload).long()?;
        ensure!(oid >= 2, "missing virtual query reference");
        let result = self.read_pages(oid, &query, offset, limit).await;
        self.send(oid, query.dispose, Vec::new()).await?;
        self.release_objects(&[oid]).await?;
        result
    }

    async fn read_pages(&mut self, oid: u64, q: &Query, offset: u32, limit: u32) -> Result<Value> {
        self.loaded(oid).await?;
        // Zero counts are elided. Preserve the window for empty results,
        // but release the shared command lane as soon as Count arrives.
        self.settle_until(3000, |graph| {
            graph.get(oid).is_none_or(|o| !o.field("Count").is_null())
        })
        .await?;
        let count = self
            .graph
            .get(oid)
            .context("query disappeared")?
            .field("Count");
        let total = if count.is_null() {
            0
        } else {
            u32::try_from(count.as_u64().context("invalid query count")?)?
        };
        let end = total.min(offset + limit);
        let mut items = Vec::new();
        let mut budget = ProjectionBudget::default();
        let mut at = offset;
        while at < end {
            let page = at / 100;
            let skip = (at % 100) as usize;
            let next = end.min((page + 1) * 100);
            let want = skip + (next - at) as usize;
            let arg = Writer::new().flex(page).finish();
            self.graph.pushed = Some(Vec::new());
            let mut rows = Rows::default();
            let acquired = self.call(oid, q.retain, arg.clone()).await;
            let result = if acquired.is_ok() {
                let observed = self.wait_for(5000, |g| rows.observe(g, q.kind, want)).await;
                self.graph.pushed = None;
                self.send(oid, q.release, arg).await?;
                self.release_objects(&rows.wrappers).await?;
                observed
            } else {
                self.graph.pushed = None;
                acquired.map(drop)
            };
            result?;
            ensure!(rows.ids.len() <= 100, "ambiguous native page membership");
            for &item in &rows.ids[skip..want] {
                items.push(self.project_object(item, 2, &mut budget)?);
            }
            at = next;
        }
        Ok(json!({"items":items,"offset":offset,"total":total}))
    }
}
