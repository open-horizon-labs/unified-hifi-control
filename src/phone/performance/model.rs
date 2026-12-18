//! The JSON shapes the phone ops already speak, and the recording identity rules
//! from the iPhone build (`DJTrack.credits`, `sameSong`, `DJLineup.matches`).
use super::text::key;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

fn text<'de, D: Deserializer<'de>>(input: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(input)?.unwrap_or_default())
}

fn seconds<'de, D: Deserializer<'de>>(input: D) -> Result<f64, D::Error> {
    Ok(Option::<f64>::deserialize(input)?.unwrap_or_default())
}

fn count<'de, D: Deserializer<'de>>(input: D) -> Result<u64, D::Error> {
    Ok(Option::<u64>::deserialize(input)?.unwrap_or_default())
}

fn vote<'de, D: Deserializer<'de>>(input: D) -> Result<Option<Feedback>, D::Error> {
    Ok(match Option::<String>::deserialize(input)?.as_deref() {
        Some("like") => Some(Feedback::Like),
        Some("dislike") => Some(Feedback::Dislike),
        Some("skip") => Some(Feedback::Skip),
        _ => None,
    })
}

fn present(value: &Option<String>) -> Option<&str> {
    value.as_deref().filter(|s| !s.trim().is_empty())
}

/// A search row, discovery row, queue row or current recording.
/// Unknown display fields (artwork, numbers, format) pass through untouched.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Track {
    #[serde(default, deserialize_with = "text")]
    pub id: String,
    #[serde(default, deserialize_with = "text")]
    pub title: String,
    #[serde(default, deserialize_with = "text")]
    pub artist: String,
    #[serde(default)]
    pub album: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub genre: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// What a play target puts on the player, which decides how a write is proven.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Recording,
    Album,
    Artist,
    /// Playlists, stations and other containers whose rows can't be predicted.
    Collection,
}

impl Track {
    pub fn kind(&self) -> Kind {
        match self.kind.as_deref().map(str::to_lowercase).as_deref() {
            None | Some("" | "track" | "song") => Kind::Recording,
            Some("album") => Kind::Album,
            Some("artist") => Kind::Artist,
            _ => Kind::Collection,
        }
    }

    /// Has an exact play reference. Titles and paths are never play targets.
    pub fn sendable(&self) -> bool {
        !self.id.trim().is_empty() && !self.title.trim().is_empty()
    }

    /// A single recording the DJ may choose on its own (`DJProgram.playable`).
    pub fn playable(&self) -> bool {
        self.sendable() && self.kind() == Kind::Recording
    }

    pub fn label(&self) -> String {
        if self.artist.trim().is_empty() {
            format!("“{}”", self.title)
        } else {
            format!("“{}” by {}", self.title, self.artist)
        }
    }

    /// Roon browse subtitles list writers as well as performers; playback shows performers.
    /// Only a Roon browse reference has that ambiguity, never two observed queue rows.
    pub fn credits(&self, name: &str) -> bool {
        let normalized = key(name);
        if key(&self.artist) == normalized {
            return true;
        }
        if !self.id.starts_with("roon:") || !self.id.contains('|') || normalized.is_empty() {
            return false;
        }
        let credits: Vec<String> = self.artist.split(", ").map(key).collect();
        name.split(" / ").all(|part| {
            let part = key(part);
            !part.is_empty() && credits.contains(&part)
        })
    }

    pub fn same_song(&self, other: &Track) -> bool {
        !self.title.is_empty()
            && key(&self.title) == key(&other.title)
            && (self.credits(&other.artist) || other.credits(&self.artist))
    }

    pub fn recording_key(&self) -> String {
        format!("{}\n{}", key(&self.artist), key(&self.title))
    }
}

/// Search references expire and never identify rows in an observed queue, so compare
/// recordings, then reject a different release or a clearly different length.
pub(crate) fn matches(lhs: &Track, rhs: &Track) -> bool {
    if !lhs.same_song(rhs) {
        return false;
    }
    if let (Some(a), Some(b)) = (present(&lhs.album), present(&rhs.album)) {
        if key(a) != key(b) {
            return false;
        }
    }
    if let (Some(a), Some(b)) = (lhs.duration, rhs.duration) {
        if a > 0.0 && b > 0.0 && (a - b).abs() >= 2.0 {
            return false;
        }
    }
    true
}

pub(crate) fn same(lhs: Option<&Track>, rhs: Option<&Track>) -> bool {
    match (lhs, rhs) {
        (Some(a), Some(b)) => matches(a, b),
        (None, None) => true,
        _ => false,
    }
}

pub(crate) fn rows_match(lhs: &[Track], rhs: &[Track]) -> bool {
    lhs.len() == rhs.len() && lhs.iter().zip(rhs).all(|(a, b)| matches(a, b))
}

/// The `rooms` op projection. Capabilities are the engine's, never inferred here.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Room {
    pub id: String,
    #[serde(default, deserialize_with = "text")]
    pub name: String,
    #[serde(default)]
    pub playing: bool,
    #[serde(default)]
    pub current: Option<Track>,
    #[serde(default, rename = "outputID")]
    pub output_id: Option<String>,
    #[serde(default)]
    pub can_read_queue: bool,
    #[serde(default)]
    pub can_search: bool,
    #[serde(default)]
    pub can_queue: bool,
}

impl Room {
    pub fn label(&self) -> &str {
        if self.name.trim().is_empty() {
            &self.id
        } else {
            &self.name
        }
    }

    pub fn roon(&self) -> bool {
        self.id.starts_with("roon:")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Feedback {
    Like,
    Dislike,
    Skip,
}

/// One listening-memory event. Metadata only, never a play target.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Event {
    #[serde(rename = "roomID", default, deserialize_with = "text")]
    pub room_id: String,
    #[serde(default, deserialize_with = "text")]
    pub title: String,
    #[serde(default, deserialize_with = "text")]
    pub artist: String,
    #[serde(default)]
    pub album: Option<String>,
    #[serde(default)]
    pub genre: Option<String>,
    /// Unix seconds. Past queue rows have none and aren't proof of a listen.
    #[serde(default)]
    pub started_at: Option<f64>,
    #[serde(default, deserialize_with = "seconds")]
    pub observed_seconds: f64,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default, deserialize_with = "vote")]
    pub feedback: Option<Feedback>,
}

impl Event {
    pub fn track(&self) -> Track {
        Track {
            title: self.title.clone(),
            artist: self.artist.clone(),
            album: self.album.clone(),
            genre: self.genre.clone(),
            ..Track::default()
        }
    }

    /// Undated queue rows describe catalog items, and an observation without elapsed
    /// time or a vote isn't evidence that anything played.
    pub fn listened(&self) -> bool {
        self.source.as_deref() != Some("pastQueue")
            && (self.observed_seconds > 0.0 || self.feedback.is_some())
    }
}

/// Listens in one room, newest first, undated last.
pub(crate) fn observations<'a>(room: &str, history: &'a [Event]) -> Vec<&'a Event> {
    let mut events: Vec<&Event> = history
        .iter()
        .filter(|e| e.room_id == room && e.listened())
        .collect();
    events.sort_by(|a, b| match (a.started_at, b.started_at) {
        (Some(x), Some(y)) => y.total_cmp(&x),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
    events
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct QueuePage {
    #[serde(default)]
    pub items: Vec<Track>,
    #[serde(default)]
    pub next: Option<u64>,
    #[serde(default)]
    pub partial: bool,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct DiscoveryPage {
    #[serde(default, deserialize_with = "count")]
    pub offset: u64,
    #[serde(default, deserialize_with = "count")]
    pub total: u64,
    #[serde(default, deserialize_with = "count")]
    pub consumed: u64,
    #[serde(default)]
    pub tracks: Vec<Track>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn track(value: Value) -> Track {
        serde_json::from_value(value).unwrap_or_default()
    }

    #[test]
    fn roon_browse_credits_accept_performers_but_queue_rows_stay_strict() {
        let browse =
            track(json!({"id":"roon:z|t","title":"Blue","artist":"Joni Mitchell, Writer X"}));
        let row = track(json!({"title":"Blue","artist":"Joni Mitchell"}));
        assert!(browse.same_song(&row) && row.same_song(&browse));
        let other = track(json!({"title":"Blue","artist":"Joni Mitchell, Writer X"}));
        assert!(!other.same_song(&row));
        let duet = track(json!({"title":"Blue","artist":"A / B"}));
        let credited = track(json!({"id":"roon:z|t","title":"Blue","artist":"A, B, C"}));
        assert!(duet.same_song(&credited));
    }

    #[test]
    fn matches_rejects_other_releases_and_lengths_but_tolerates_missing_metadata() {
        let a = track(
            json!({"title":"So What","artist":"Miles Davis","album":"Kind of Blue","duration":562}),
        );
        let live = track(json!({"title":"So What","artist":"Miles Davis","album":"Live in Tokyo"}));
        let edit = track(json!({"title":"so what!","artist":"MILES DAVIS","duration":300}));
        let bare =
            track(json!({"title":"So What","artist":"Miles Davis","album":null,"duration":null}));
        assert!(!matches(&a, &live));
        assert!(!matches(&a, &edit));
        assert!(matches(&a, &bare));
        assert!(same(None, None) && !same(Some(&a), None));
    }

    #[test]
    fn null_and_missing_fields_decode_and_unknown_fields_round_trip() {
        let row = track(
            json!({"id":"lms:x|1","title":"Song","artist":null,"artworkKey":"k","trackNumber":3}),
        );
        assert_eq!(row.artist, "");
        assert_eq!(row.kind(), Kind::Recording);
        let back = serde_json::to_value(&row).unwrap_or_default();
        assert_eq!(back["artworkKey"], "k");
        assert_eq!(back["trackNumber"], 3);
        assert_eq!(track(json!({"kind":"Album"})).kind(), Kind::Album);
        assert_eq!(track(json!({"kind":"playlist"})).kind(), Kind::Collection);
        assert!(!track(json!({"id":" ","title":"x"})).sendable());
    }

    #[test]
    fn observations_drop_queue_rows_and_unheard_items_and_sort_newest_first() {
        let history: Vec<Event> = serde_json::from_value(json!([
            {"roomID":"r","title":"Old","artist":"A","startedAt":10,"observedSeconds":90},
            {"roomID":"r","title":"Queued","artist":"A","source":"pastQueue","observedSeconds":0},
            {"roomID":"r","title":"Glimpse","artist":"A","startedAt":30,"observedSeconds":0},
            {"roomID":"r","title":"Voted","artist":"A","feedback":"skip"},
            {"roomID":"r","title":"New","artist":"A","startedAt":20,"observedSeconds":null,"feedback":"like"},
            {"roomID":"other","title":"Else","artist":"A","startedAt":40,"observedSeconds":90},
            {"roomID":"r","title":"Cleared","artist":"A","startedAt":5,"observedSeconds":1,"feedback":"clear"}
        ]))
        .unwrap_or_default();
        let titles: Vec<_> = observations("r", &history)
            .iter()
            .map(|e| e.title.as_str())
            .collect();
        assert_eq!(titles, ["New", "Old", "Cleared", "Voted"]);
    }
}
