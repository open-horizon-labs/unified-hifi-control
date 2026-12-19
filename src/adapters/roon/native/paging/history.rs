//! One owner-selected profile on a fresh, short-lived session. HistoryPlayId
//! identifies a listen; neither the track nor a per-connection object ID does.
use super::{Graph, Method, Query, Rows, Session, PAGE_SIZE};
use crate::adapters::roon::{
    history::{RoonHistoryPlay, MAX_HISTORY_PLAYS},
    native::{plain_credit, playback, Object},
};
use anyhow::{ensure, Context, Result};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

const EPOCH: u64 = 621_355_968_000_000_000;
const TICKS_PER_SECOND: u64 = 10_000_000;
const MAX_ROW_BYTES: usize = 16 * 1024;
const MAX_HISTORY_BYTES: usize = 8 * 1024 * 1024;

impl Session {
    pub(in crate::adapters::roon) async fn read_history(
        &mut self,
        profile_id: &str,
        since: u64,
    ) -> Result<Vec<RoonHistoryPlay>> {
        let (_, profile) = super::super::personal::profile(self, profile_id)?;
        let library = self.root("Library")?;
        ensure!(
            self.graph.of_type("HistoryPlay").next().is_none(),
            "Roon history requires a fresh session"
        );
        let query = Query::for_method(Method::HistoryQuery)?;
        let criteria = self.inline_type("Sooloos.Broker.Api.HistoryQueryCriteria", &[], &[])?;
        let oid = self
            .open_query(library, Method::HistoryQuery, &profile, &criteria)
            .await?;
        let result = self.history_pages(oid, &query, since).await;
        if !self.broken {
            self.close_query(oid, &query).await?;
        }
        result
    }

    async fn history_pages(
        &mut self,
        oid: u64,
        query: &Query,
        since: u64,
    ) -> Result<Vec<RoonHistoryPlay>> {
        // An explicit zero is authoritative. An unloaded or missing Count
        // must not replace the previous listening history with an empty one.
        let count = self
            .wait_for(5000, |g| {
                let o = g.get(oid).filter(|o| o.loaded)?;
                Some(o.fields.get("Count")?.as_u64())
            })
            .await
            .context("missing Roon history count")?
            .context("invalid Roon history count")?;
        let total = u32::try_from(count)?;
        let mut history = History::new(since);
        let mut rows = history_rows(&self.graph);
        // This socket has no other consumers. Keep its bootstrap and query
        // objects, not the entire graph of tracks, credits and album art for
        // every page. The Core can send shared objects again after release.
        let roots: HashSet<_> = self.graph.objects.keys().copied().collect();
        let mut release = Vec::new();
        for page in 0..total.min(MAX_HISTORY_PLAYS as u32).div_ceil(PAGE_SIZE) {
            let want = (total - page * PAGE_SIZE).min(PAGE_SIZE) as usize;
            self.retained_page(oid, query, page, want, &mut rows, |g, ids| {
                history.ready(g, ids)
            })
            .await
            .with_context(|| format!("incomplete Roon history page {page}"))?;
            ensure!(rows.ids.len() == want, "ambiguous Roon history page");
            if !history.collect_page(&self.graph, &rows.ids)?
                || (page + 1) * PAGE_SIZE >= total.min(MAX_HISTORY_PLAYS as u32)
            {
                break;
            }
            release.clear();
            release.extend(
                self.graph
                    .objects
                    .keys()
                    .filter(|id| !roots.contains(*id))
                    .copied(),
            );
            self.release_objects(&release).await?;
            rows.next_page();
        }
        Ok(history.finish())
    }
}

// Unlike library searches this session has exactly one query. Include plays
// pushed with its Count, even if they precede the very first RetainPage.
fn history_rows(g: &Graph) -> Rows {
    let mut rows = Rows::default();
    for play in g.of_type("HistoryPlay").filter(|o| o.loaded) {
        rows.seen.insert(play.oid);
        rows.ids.push(play.oid);
    }
    rows
}

struct History {
    since: u64,
    remaining: usize,
    plays: HashMap<Value, (u64, u64, RoonHistoryPlay)>,
}

impl History {
    fn new(since: u64) -> Self {
        Self {
            since,
            remaining: MAX_HISTORY_BYTES,
            plays: HashMap::new(),
        }
    }

    // The callback can precede the plays, tracks, albums and genre lists.
    // Probe only their presence here; decode packed lists once per play.
    fn ready(&self, g: &Graph, ids: &[u64]) -> bool {
        ids.iter().all(|&id| {
            let Some(play) = g.get(id) else {
                return false;
            };
            let Some(time) = play.field("Time").as_u64() else {
                return false;
            };
            !play.field("HistoryPlayId").is_null()
                && (unix_seconds(time).is_some_and(|t| t < self.since)
                    || Display::read(g, play).is_ok())
        })
    }

    // History pages are newest first, but pushes within one page are not.
    // Only a whole page before the cutoff can end a bounded read early.
    fn collect_page(&mut self, g: &Graph, ids: &[u64]) -> Result<bool> {
        let mut in_window = false;
        for &oid in ids {
            let play = g.get(oid).context("missing Roon history play")?;
            let id = play.field("HistoryPlayId");
            ensure!(
                id.is_i64() || id.is_u64() || id.as_str().is_some_and(|s| !s.is_empty()),
                "invalid Roon history identity"
            );
            let time = play.field("Time").as_u64().context("missing play time")?;
            let started_at = unix_seconds(time).context("invalid Roon history time")?;
            if started_at < self.since {
                continue;
            }
            in_window = true;
            let ticks = time & TICKS_MASK;
            if self.plays.get(id).is_some_and(|(t, _, _)| *t >= ticks) {
                continue;
            }
            let display = Display::read(g, play)?;
            let row = display.project(g, play, started_at, &mut self.remaining)?;
            self.plays.insert(id.clone(), (ticks, oid, row));
        }
        Ok(in_window)
    }

    fn finish(self) -> Vec<RoonHistoryPlay> {
        let mut plays: Vec<_> = self.plays.into_values().collect();
        plays.sort_unstable_by_key(|&(ticks, oid, _)| (std::cmp::Reverse(ticks), oid));
        plays.into_iter().map(|(_, _, row)| row).collect()
    }
}

// .NET DateTime stores Kind in the upper two bits. Keep subsecond ticks
// through deduplication and ordering; the bus itself uses whole seconds.
const TICKS_MASK: u64 = (1 << 62) - 1;

fn unix_seconds(raw: u64) -> Option<u64> {
    Some((raw & TICKS_MASK).checked_sub(EPOCH)? / TICKS_PER_SECOND)
}

struct Display<'a> {
    title: &'a str,
    artist: &'a str,
    album: Option<&'a str>,
    track_id: &'a Value,
    length: Option<f64>,
    genres: &'a Value,
}

impl<'a> Display<'a> {
    fn read(g: &'a Graph, play: &'a Object) -> Result<Self> {
        let track = playback::fields(g, play.field("Track"))?;
        let album = playback::fields(g, track.get("Album").context("missing album")?)?;
        let text = |o: &'a Map<String, Value>, key: &str| o.get(key).and_then(Value::as_str);
        let genres = album
            .get("Genres")
            .or_else(|| track.get("Genres"))
            .unwrap_or(&Value::Null);
        if genres.get("$ref").is_some() {
            playback::fields(g, genres)?;
        }
        let base = play.field("TrackBase");
        let link = if base.is_null() {
            None
        } else {
            playback::fields(g, base)?.get("TrackId")
        };
        Ok(Self {
            title: text(track, "Title").context("missing history track title")?,
            artist: text(album, "PerformedBy").context("missing history artist")?,
            album: text(album, "Title"),
            track_id: link
                .or_else(|| track.get("TrackId"))
                .unwrap_or(&Value::Null),
            length: track.get("LengthSeconds").and_then(Value::as_f64),
            genres,
        })
    }

    fn project(
        self,
        g: &Graph,
        play: &Object,
        started_at: u64,
        remaining: &mut usize,
    ) -> Result<RoonHistoryPlay> {
        // An album or track can be shared by thousands of plays. Bound the
        // expansion into owned strings independently of the graph budget.
        let mut size = self.title.len()
            + self.artist.len()
            + self.album.map_or(0, str::len)
            + self.track_id.as_str().map_or(0, str::len)
            + play.field("HistoryPlayId").as_str().map_or(0, str::len);
        ensure!(
            size <= MAX_ROW_BYTES
                && self
                    .genres
                    .as_str()
                    .is_none_or(|s| s.len() <= 2 * MAX_ROW_BYTES),
            "oversized Roon history play"
        );
        let genres = playback::items(g, self.genres, 20)?;
        for genre in genres.iter() {
            size += size_of::<String>() + genre.as_str().context("invalid history genre")?.len();
            ensure!(size <= MAX_ROW_BYTES, "oversized Roon history play");
        }
        *remaining = remaining
            .checked_sub(size)
            .context("Roon history too large")?;
        ensure!(!self.title.trim().is_empty(), "blank Roon history title");
        let track_id = match self.track_id {
            Value::Null => None,
            Value::String(id) => Some(id.clone()),
            Value::Number(id) if id.is_u64() || id.is_i64() => Some(id.to_string()),
            _ => anyhow::bail!("invalid history track ID"),
        };
        let completion_pct = play
            .field("SecondsPlayed")
            .as_f64()
            .zip(self.length)
            .filter(|&(played, length)| played >= 0.0 && length > 0.0)
            .map(|(played, length)| ((played / length * 1000.0).round() / 10.0).min(100.0));
        Ok(RoonHistoryPlay {
            started_at,
            title: self.title.to_owned(),
            artist: plain_credit(self.artist).into_owned(),
            album: self.album.map(str::to_owned),
            track_id,
            completion_pct,
            genres: genres
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn insert(g: &mut Graph, oid: u64, kind: &str, fields: Value) {
        g.objects.insert(
            oid,
            Object {
                oid,
                kind: kind.into(),
                type_id: 1,
                loaded: true,
                fields: fields.as_object().unwrap().clone(),
            },
        );
    }

    fn graph() -> Graph {
        let mut g = Graph::default();
        insert(
            &mut g,
            91,
            "TrackLite",
            json!({
                "Title":"Waltz", "LengthSeconds":180, "Album":{"$ref":92}
            }),
        );
        insert(
            &mut g,
            92,
            "AlbumLite",
            json!({
                "PerformedBy":"[[42|Artist]]", "Title":"Dances", "Genres":"01044a617a7a"
            }),
        );
        g
    }

    fn play(g: &mut Graph, oid: u64, id: Value, ticks: u64, seconds: u32) {
        insert(
            g,
            oid,
            "HistoryPlay",
            json!({
                "HistoryPlayId":id, "Time":ticks, "Track":{"$ref":91},
                "TrackBase":{"$type":"TrackLink", "TrackId":u64::MAX}, "SecondsPlayed":seconds
            }),
        );
    }

    #[test]
    fn early_plays_count_but_a_patch_to_last_page_cannot_fill_the_next_one() {
        let mut g = graph();
        let at = 621_355_969_000_000_000;
        play(&mut g, 61, json!(1), at, 30);
        let mut rows = history_rows(&g);
        g.pushed = Some(vec![]);
        assert_eq!(rows.observe(&g, "HistoryPlay", 1), Some(()));
        assert_eq!(rows.ids, [61]);
        rows.next_page();
        g.pushed = Some(vec![61]);
        assert_eq!(rows.observe(&g, "HistoryPlay", 1), None);
        play(&mut g, 62, json!(2), at, 40);
        g.pushed = Some(vec![61, 62]);
        assert_eq!(rows.observe(&g, "HistoryPlay", 1), Some(()));
        assert_eq!(rows.ids, [62]);
    }

    #[test]
    fn replays_survive_page_overlap_and_datetime_kind_bits_do_not_reorder_them() -> Result<()> {
        let mut g = graph();
        // Two distinct plays of one track within Unix second 100. The older
        // copy of the first play has different DateTime kind bits and duration.
        let at = 621_355_969_000_000_000;
        play(&mut g, 61, json!(41), (at + 1) | (3 << 62), 1);
        play(&mut g, 62, json!("02ab"), (at + 2) | (1 << 62), 60);
        play(&mut g, 63, json!(41), at + 3, 201);
        play(&mut g, 64, json!(42), at - 1, 180);
        let mut history = History::new(100);
        history.collect_page(&g, &[61, 62])?;
        history.collect_page(&g, &[63, 64])?;
        let plays = history.finish();
        assert_eq!(plays.len(), 2);
        assert_eq!(plays[0].started_at, 100);
        assert_eq!(plays[0].completion_pct, Some(100.0));
        assert_eq!(plays[1].completion_pct, Some(33.3));
        assert_eq!(plays[1].track_id.as_deref(), Some("18446744073709551615"));
        assert_eq!(plays[1].artist, "Artist");
        assert_eq!(plays[1].title, "Waltz");
        assert_eq!(plays[1].album.as_deref(), Some("Dances"));
        assert_eq!(plays[1].genres, ["Jazz"]);
        Ok(())
    }

    #[test]
    fn waits_for_referenced_genres_and_never_invents_completion_for_unknown_duration() -> Result<()>
    {
        let mut g = graph();
        play(&mut g, 61, json!("abc"), 621_355_969_000_000_000, 80);
        insert(
            &mut g,
            91,
            "TrackLite",
            json!({
                "Title":"Waltz", "Album":{"$ref":92}
            }),
        );
        insert(
            &mut g,
            92,
            "AlbumLite",
            json!({
                "PerformedBy":"Artist", "Genres":{"$ref":93}
            }),
        );
        let mut history = History::new(0);
        assert!(!history.ready(&g, &[61]));
        insert(
            &mut g,
            93,
            "DataList<string>",
            json!({
                "$count":2, "$items":["Jazz", "Blues"]
            }),
        );
        assert!(history.ready(&g, &[61]));
        history.collect_page(&g, &[61])?;
        let plays = history.finish();
        assert_eq!(plays[0].genres, ["Jazz", "Blues"]);
        assert_eq!(plays[0].completion_pct, None);
        assert_eq!(plays[0].album, None);
        Ok(())
    }

    #[test]
    fn missing_identity_invalid_date_or_unresolved_track_cannot_publish_a_partial_snapshot() {
        let mut g = graph();
        let at = 621_355_969_000_000_000;
        play(&mut g, 61, json!(1), at, 50);
        play(&mut g, 62, Value::Null, at, 100);
        assert!(History::new(0).collect_page(&g, &[61, 62]).is_err());
        play(&mut g, 62, json!(2), 1, 100);
        assert!(History::new(0).collect_page(&g, &[61, 62]).is_err());
        play(&mut g, 62, json!(2), at, 100);
        g.objects.remove(&92);
        assert!(History::new(0).collect_page(&g, &[61, 62]).is_err());
    }
}
