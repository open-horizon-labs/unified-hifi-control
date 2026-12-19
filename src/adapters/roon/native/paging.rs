use super::{Graph, Method, ProjectionBudget, Reader, Schema, Session, Writer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::HashSet;

mod history;

const PAGE_SIZE: u32 = 100;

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
            HistoryQuery => (
                "HistoryPlay",
                HistoryRetainPage,
                HistoryReleasePage,
                HistoryDispose,
            ),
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
    fn next_page(&mut self) {
        self.consumed = 0;
        self.ids.clear();
        self.wrappers.clear();
        // A sparse update to a previous row is not a new page member.
    }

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
        let oid = self.open_query(target, method, profile, &criteria).await?;
        let result = self.read_pages(oid, &query, offset, limit).await;
        self.close_query(oid, &query).await?;
        result
    }

    async fn open_query(
        &mut self,
        target: u64,
        method: Method,
        profile: &[u8],
        criteria: &[u8],
    ) -> Result<u64> {
        let params = self.inline(
            Schema::VirtualQueryParameters,
            &[("PageSize", Writer::new().flex(PAGE_SIZE).finish())],
        )?;
        let args = Writer::new()
            .sooid(profile)
            .bytes(criteria)
            .bytes(&params)
            .finish();
        let payload = self.call(target, method, args).await?;
        let oid = Reader::new(&payload).long()?;
        ensure!(oid >= 2, "missing virtual query reference");
        Ok(oid)
    }

    async fn close_query(&mut self, oid: u64, query: &Query) -> Result<()> {
        self.send(oid, query.dispose, Vec::new()).await?;
        self.release_objects(&[oid]).await
    }

    async fn retained_page(
        &mut self,
        oid: u64,
        q: &Query,
        page: u32,
        want: usize,
        rows: &mut Rows,
        ready: impl Fn(&Graph, &[u64]) -> bool,
    ) -> Result<()> {
        let arg = Writer::new().flex(page).finish();
        self.graph.pushed = Some(Vec::new());
        if let Err(error) = self.call(oid, q.retain, arg.clone()).await {
            self.graph.pushed = None;
            return Err(error);
        }
        let observed = self
            .wait_for(5000, |g| {
                rows.observe(g, q.kind, want)?;
                ready(g, &rows.ids[..want]).then_some(())
            })
            .await;
        self.graph.pushed = None;
        if !self.broken {
            self.send(oid, q.release, arg).await?;
            self.release_objects(&rows.wrappers).await?;
        }
        observed?;
        ensure!(
            rows.ids.len() <= PAGE_SIZE as usize,
            "ambiguous native page membership"
        );
        Ok(())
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
            let page = at / PAGE_SIZE;
            let skip = (at % PAGE_SIZE) as usize;
            let next = end.min((page + 1) * PAGE_SIZE);
            let want = skip + (next - at) as usize;
            let mut rows = Rows::default();
            self.retained_page(oid, q, page, want, &mut rows, |_, _| true)
                .await?;
            for &item in &rows.ids[skip..want] {
                items.push(self.project_object(item, 2, &mut budget)?);
            }
            at = next;
        }
        Ok(json!({"items":items,"offset":offset,"total":total}))
    }
}
