//! Only walk newly created descendants of this query's page rows. An edge
//! from anywhere else (including an unrelated push) keeps its entire branch.
use super::{Graph, Rows};
use crate::adapters::roon::native::Handle;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub(super) struct Ownership {
    roots: Vec<u64>,
    returned: HashSet<u64>,
}

impl Ownership {
    pub(super) fn record(&mut self, rows: &Rows) {
        if !rows.wrappers.is_empty() {
            self.roots.extend_from_slice(&rows.wrappers);
        } else if rows.ids.len() == rows.expected {
            // Direct-only TrackLite/PlaylistItem pages have no Data links.
            // Don't claim a partial or ambiguous stream of same-kind pushes.
            self.roots.extend_from_slice(&rows.ids);
        }
    }

    // A later page can update an earlier object's links. Protect the handles
    // actually returned, even ones no longer reachable through those links.
    pub(super) fn keep(&mut self, item: &Value) {
        match item {
            Value::Array(items) => items.iter().for_each(|v| self.keep(v)),
            Value::Object(fields) => {
                if let Some(handle) = Handle::from_item(item) {
                    self.returned.insert(handle.oid);
                }
                fields.values().for_each(|v| self.keep(v));
            }
            _ => {}
        }
    }

    pub(super) fn unused(
        self,
        graph: &Graph,
        mut created: HashSet<u64>,
        query: u64,
        success: bool,
    ) -> Vec<u64> {
        if success {
            for id in self.returned {
                created.remove(&id);
            }
        }
        // Trial deletion: count only incoming edges internal to the candidate
        // subgraph. Newly created but unrelated objects are never roots.
        let mut internal = HashMap::<u64, usize>::new();
        let mut pending = Vec::new();
        for id in self.roots.into_iter().chain([query]) {
            if created.contains(&id) && internal.insert(id, 0).is_none() {
                pending.push(id);
            }
        }
        while let Some(id) = pending.pop() {
            graph.objects[&id].references(|target| {
                if created.contains(&target) {
                    *internal.entry(target).or_insert_with(|| {
                        pending.push(target);
                        0
                    }) += 1;
                }
            });
        }
        // Preserve all externally reachable nodes, including shared cycles.
        pending.extend(
            internal
                .iter()
                .filter_map(|(&id, &count)| (graph.incoming(id) > count).then_some(id)),
        );
        while let Some(id) = pending.pop() {
            if internal.remove(&id).is_some() {
                graph.objects[&id].references(|target| {
                    if internal.contains_key(&target) {
                        pending.push(target);
                    }
                });
            }
        }
        internal.into_keys().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::roon::native::Writer;
    use anyhow::Result;
    use serde_json::json;

    fn graph() -> Result<Graph> {
        let mut g = Graph::default();
        for (id, kind, fields) in [
            (
                1,
                "VirtualQueryElement<Roon.Broker.Api.TrackLite>",
                &["Data"][..],
            ),
            (2, "TrackLite", &["Album", "Credits"]),
            (3, "AlbumLite", &["Art"]),
            (4, "DataList<Credit>", &[]),
            (5, "Queue", &["Zone", "Playing"]),
            (6, "VirtualTrackLiteQuery", &[]),
            (7, "VirtualQueryElement<AlbumLite>", &["Data"]),
            (8, "PlaylistItem", &["Track"]),
        ] {
            let mut w = Writer::new();
            w.flex(id).string(kind).flex(fields.len() as u32);
            for field in fields {
                w.string(field).flex(23);
            }
            g.ingest(7, &w.finish())?;
        }
        Ok(g)
    }

    fn start(g: &mut Graph) -> Result<()> {
        g.page_created = Some(HashSet::new());
        g.ingest(3, &[10, 6, 0])?;
        g.pushed = Some(Vec::new());
        Ok(())
    }

    fn unused(g: &mut Graph, mut ownership: Ownership, rows: &Rows, success: bool) -> Vec<u64> {
        ownership.record(rows);
        let created = g.page_created.take().unwrap_or_default();
        let mut ids = ownership.unused(g, created, 10, success);
        ids.sort_unstable();
        ids
    }

    #[test]
    fn delayed_wrappers_override_direct_pushes_and_preserve_shared_branches() -> Result<()> {
        let mut g = graph()?;
        g.ingest(3, &[11, 5, 2, 41, 0])?; // unresolved queue reference
        g.ingest(3, &[12, 2, 0])?; // playable from an earlier query
        start(&mut g)?;
        let mut rows = Rows {
            expected: 3,
            ..Rows::default()
        };
        g.ingest(3, &[13, 2, 1, 42, 0])?; // unrelated same-kind push
        g.ingest(3, &[30, 2, 1, 40, 0])?;
        assert!(rows.observe(&g, "TrackLite", 3).is_none());
        g.ingest(3, &[20, 1, 1, 30, 0])?;
        g.ingest(3, &[21, 1, 1, 31, 0])?;
        g.ingest(3, &[22, 1, 1, 12, 0])?;
        g.ingest(5, &[12, 2, 0])?;
        assert!(rows.observe(&g, "TrackLite", 3).is_none());
        g.ingest(3, &[31, 2, 1, 41, 2, 50, 0])?;
        g.ingest(3, &[50, 4, 5, 40, 40, 42, 51, 51])?;
        g.ingest(3, &[40, 3, 1, 60, 0])?; // returned track shares this album
        g.ingest(3, &[41, 3, 1, 61, 0])?;
        g.ingest(3, &[42, 3, 1, 62, 0])?;
        g.ingest(3, &[51, 3, 1, 50, 0])?; // private cycle
        for id in 60..=62 {
            g.ingest(4, &[id, 3])?;
        }
        assert!(rows.observe(&g, "TrackLite", 3).is_some());
        assert_eq!(rows.ids, [30, 31, 12]);
        let mut ownership = Ownership::default();
        ownership.keep(&json!({"handle":{"epoch":1,"oid":30}}));
        let ids = unused(&mut g, ownership, &rows, true);
        assert_eq!(ids, [10, 20, 21, 22, 31, 50, 51]);
        for id in ids {
            assert!(g.release(id));
        }
        assert_eq!(g.incoming(40), 1);
        assert_eq!(g.incoming(42), 1);
        assert_eq!(g.incoming(51), 0);
        Ok(())
    }

    #[test]
    fn repeated_data_and_patches_preserve_positions_and_returned_handles() -> Result<()> {
        let mut g = graph()?;
        start(&mut g)?;
        let mut rows = Rows {
            expected: 2,
            ..Rows::default()
        };
        g.ingest(3, &[20, 7, 0])?;
        g.ingest(3, &[21, 7, 1, 30, 0])?;
        g.ingest(3, &[30, 3, 1, 40, 0])?;
        assert!(rows.observe(&g, "AlbumLite", 1).is_none());
        g.ingest(5, &[20, 7, 1, 30, 0])?;
        g.ingest(5, &[21, 7, 0])?;
        assert!(rows.observe(&g, "AlbumLite", 2).is_some());
        assert_eq!(rows.ids, [30, 30]);
        g.ingest(3, &[40, 3, 0])?;
        let mut ownership = Ownership::default();
        ownership
            .keep(&json!({"handle":{"epoch":1,"oid":30}, "Art":[{"handle":{"epoch":1,"oid":40}}]}));
        g.ingest(5, &[30, 3, 1, 0, 0])?;
        assert_eq!(g.incoming(40), 0);
        ownership.roots.push(40); // also reached as an unused row of another page
        assert_eq!(unused(&mut g, ownership, &rows, true), [10, 20, 21]);
        Ok(())
    }

    #[test]
    fn direct_playlist_rows_release_private_stubs_and_failed_projections() -> Result<()> {
        let mut g = graph()?;
        g.ingest(3, &[11, 5, 2, 30, 0])?;
        start(&mut g)?;
        let mut rows = Rows {
            expected: 2,
            ..Rows::default()
        };
        g.ingest(3, &[20, 8, 1, 30, 0])?;
        g.ingest(3, &[21, 8, 1, 30, 0])?;
        g.ingest(3, &[30, 2, 1, 40, 0])?;
        g.ingest(4, &[40, 3])?;
        g.ingest(5, &[11, 5, 1, 0, 0])?; // snapshot drops Playing
        assert!(rows.observe(&g, "PlaylistItem", 2).is_some());
        let mut ownership = Ownership::default();
        ownership.keep(&json!({"handle":{"epoch":1,"oid":20}}));
        assert_eq!(
            unused(&mut g, ownership, &rows, false),
            [10, 20, 21, 30, 40]
        );
        Ok(())
    }
}
