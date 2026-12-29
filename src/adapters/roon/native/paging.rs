use super::{Graph, Method, ProjectionBudget, Reader, Schema, Session, Writer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::HashSet;

mod history;
mod ownership;

use ownership::Ownership;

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
    // Zero for history, which uses its own readiness and deduplication rules.
    expected: usize,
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
        let mut refresh = false;
        for &id in &pushes[self.consumed..] {
            let Some(o) = g.get(id) else {
                continue;
            };
            let row = o
                .kind
                .strip_prefix("VirtualQueryElement<")
                .and_then(|s| s.strip_suffix('>'))
                .and_then(|s| s.rsplit('.').next());
            if self.expected != 0 {
                if row == Some(kind) {
                    // Once we have wrappers, their order and Data refs are
                    // authoritative. Direct pushes may be unrelated updates.
                    if self.wrappers.is_empty() {
                        self.seen.clear();
                        self.ids.clear();
                    }
                    if self.seen.insert(id) {
                        self.wrappers.push(id);
                    } else {
                        refresh = true;
                    }
                    continue;
                }
                if !self.wrappers.is_empty() {
                    continue;
                }
            }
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
        if self.expected != 0 && !self.wrappers.is_empty() {
            // A wrapper may be populated in a later patch. Never slide a
            // subsequent row into its position, or coalesce distinct rows
            // just because they reference the same object.
            if refresh {
                self.ids.clear();
            }
            self.ids.extend(
                self.wrappers
                    .iter()
                    .take(PAGE_SIZE as usize)
                    .skip(self.ids.len())
                    .map_while(|&id| g.get(id)?.reference("Data")),
            );
        }
        self.ready(g, kind, want).then_some(())
    }

    fn ready(&self, g: &Graph, kind: &str, want: usize) -> bool {
        self.ids.len() >= want
            && self.ids.iter().take(want).all(|id| {
                g.get(*id).is_some_and(|o| {
                    o.loaded
                        && o.kind == kind
                        && (kind != "PlaylistItem"
                            || o.reference("Track")
                                .and_then(|id| g.get(id))
                                .is_some_and(|t| t.loaded))
                })
            })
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
        self.graph.page_created = Some(HashSet::new());
        let oid = match self.open_query(target, method, profile, &criteria).await {
            Ok(oid) => oid,
            Err(error) => {
                self.graph.page_created = None;
                return Err(error);
            }
        };
        let mut ownership = Ownership::default();
        let result = self
            .read_pages(oid, &query, offset, limit, &mut ownership)
            .await;
        let created = self.graph.page_created.take().unwrap_or_default();
        if !self.broken {
            self.send(oid, query.dispose, Vec::new()).await?;
            let unused = ownership.unused(&self.graph, created, oid, result.is_ok());
            self.release_objects(&unused).await?;
        }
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
        let retained = self.call(oid, q.retain, arg.clone()).await.map(drop);
        let acquired = retained.is_ok();
        // RetainPage may reply before the page. Only the requested rows
        // justify the full observation deadline. Count is not a promise that
        // the Core will push all remaining rows.
        let observed = async {
            retained?;
            self.wait_for(5000, |g| {
                rows.observe(g, q.kind, want)?;
                ready(g, &rows.ids[..want]).then_some(())
            })
            .await?;
            if rows.expected != 0 {
                // Coalesce the rest of this page, including trailing wrappers
                // and metadata when direct data arrived first.
                let goal = rows.expected;
                self.settle_until(200, |g| rows.observe(g, q.kind, goal).is_some())
                    .await?;
                self.settle(40).await?;
            }
            Ok::<_, anyhow::Error>(())
        }
        .await;
        let complete = rows.observe(&self.graph, q.kind, want).is_some()
            && ready(&self.graph, &rows.ids[..want]);
        self.graph.pushed = None;
        if !self.broken && acquired {
            self.send(oid, q.release, arg).await?;
            if rows.expected == 0 {
                self.release_objects(&rows.wrappers).await?;
            }
        }
        observed?;
        ensure!(
            complete,
            "Roon observation did not arrive before its deadline"
        );
        ensure!(
            rows.ids.len() <= PAGE_SIZE as usize
                && (rows.expected == 0 || rows.wrappers.len() <= PAGE_SIZE as usize),
            "ambiguous native page membership"
        );
        Ok(())
    }

    async fn read_pages(
        &mut self,
        oid: u64,
        q: &Query,
        offset: u32,
        limit: u32,
        ownership: &mut Ownership,
    ) -> Result<Value> {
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
            let mut rows = Rows {
                expected: (total - page * PAGE_SIZE).min(PAGE_SIZE) as usize,
                ..Rows::default()
            };
            let retained = self
                .retained_page(oid, q, page, want, &mut rows, |_, _| true)
                .await;
            // Even a refused retain can have sent wrappers. Never infer
            // direct-only membership from traffic accompanying a failure.
            if retained.is_ok() || !rows.wrappers.is_empty() {
                ownership.record(&rows);
            }
            retained?;
            for &item in &rows.ids[skip..want] {
                let projection = self.project_object(item, 2, &mut budget)?;
                ownership.keep(&projection);
                items.push(projection);
            }
            at = next;
        }
        Ok(json!({"items":items,"offset":offset,"total":total}))
    }
}
