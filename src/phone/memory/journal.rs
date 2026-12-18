//! The device's own listening record and the merge with the engine's live play record.
//!
//! Only what this device observed or the listener said enters the journal: title, artist,
//! album, genre, elapsed time and feedback. A provider reference expires and can reach a
//! different item later, so none is ever stored. The aggregator's own play record and a
//! provider's past queue are read fresh and merged for display, never copied in.
use super::super::performance::text::key;
use chrono::{DateTime, Datelike, NaiveDate, TimeZone, Timelike, Weekday};
use serde_json::{json, Value};
use std::{
    collections::{hash_map::Entry, HashMap},
    sync::Arc,
};

/// A gap this long between two looks at a room means nobody was watching (the host was
/// suspended or the caller stopped polling). Credit starts again rather than spanning it.
pub(super) const MAX_SAMPLE_GAP: f64 = 30.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Feedback {
    Like,
    Dislike,
    Skip,
}

impl Feedback {
    pub(super) fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "like" => Self::Like,
            "dislike" => Self::Dislike,
            "skip" => Self::Skip,
            _ => return None,
        })
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Like => "like",
            Self::Dislike => "dislike",
            Self::Skip => "skip",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Source {
    /// Observed by this device, or a vote cast on it.
    Local,
    /// The engine's event-driven play record for this session.
    Aggregator,
    /// A provider's past queue: the item exists, nothing proves it was heard.
    PastQueue,
}

impl Source {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Aggregator => "aggregator",
            Self::PastQueue => "pastQueue",
        }
    }
}

pub(super) fn clean(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// Preserve titles like "..." that contain no foldable words.
pub(super) fn identity(text: &str) -> String {
    let folded = key(text);
    if folded.is_empty() {
        text.trim().to_lowercase()
    } else {
        folded
    }
}

/// What identifies a song across observations, with no reference that could expire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Recording {
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub genre: Option<String>,
}

impl Recording {
    pub(super) fn new(
        title: &str,
        artist: &str,
        album: Option<&str>,
        genre: Option<&str>,
    ) -> Option<Self> {
        Some(Self {
            title: clean(title)?,
            artist: clean(artist).unwrap_or_default(),
            album: album.and_then(clean),
            genre: genre.and_then(clean),
        })
    }

    pub(super) fn key(&self) -> RecordingKey {
        RecordingKey {
            title: identity(&self.title),
            artist: identity(&self.artist),
            album: self.album.as_deref().map(identity).unwrap_or_default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct RecordingKey {
    title: String,
    artist: String,
    album: String,
}

impl RecordingKey {
    /// Exact key and strictly less complete variants of it, never another edition.
    fn with_partial_keys(&self, mut visit: impl FnMut(&Self)) {
        visit(self);
        if !self.album.is_empty() {
            visit(&Self {
                album: String::new(),
                ..self.clone()
            });
        }
        if !self.artist.is_empty() {
            visit(&Self {
                artist: String::new(),
                ..self.clone()
            });
            if !self.album.is_empty() {
                visit(&Self {
                    artist: String::new(),
                    album: String::new(),
                    title: self.title.clone(),
                });
            }
        }
    }

    pub(super) fn compatible(&self, other: &Self) -> bool {
        let agrees = |a: &str, b: &str| a.is_empty() || b.is_empty() || a == b;
        self.title == other.title
            && agrees(&self.artist, &other.artist)
            && agrees(&self.album, &other.album)
    }

    pub(super) fn is_current(&self, current: &Self) -> bool {
        self.title == current.title
            && self.artist == current.artist
            && (self.album.is_empty() || self.album == current.album)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Event {
    pub room: String,
    /// Unix seconds. Past-queue items have none and aren't proof of a listen.
    pub started_at: Option<i64>,
    pub recording: Recording,
    pub feedback: Option<Feedback>,
    pub observed: u64,
    pub source: Source,
}

impl Event {
    pub(super) fn key(&self) -> RecordingKey {
        self.recording.key()
    }

    /// The same evidence rule the mix uses: elapsed play or an explicit vote.
    pub(super) fn evidence(&self) -> bool {
        self.source != Source::PastQueue && (self.observed > 0 || self.feedback.is_some())
    }

    pub(super) fn to_json(&self) -> Value {
        json!({
            "roomID": self.room, "title": self.recording.title,
            "artist": self.recording.artist, "album": self.recording.album,
            "genre": self.recording.genre, "startedAt": self.started_at,
            "observedSeconds": self.observed, "source": self.source.name(),
            "feedback": self.feedback.map(Feedback::name),
        })
    }
}

fn enrich_event(event: &mut Arc<Event>, other: &Recording) {
    let recording = &event.recording;
    if (recording.artist.is_empty() && !other.artist.is_empty())
        || (recording.album.is_none() && other.album.is_some())
        || (recording.genre.is_none() && other.genre.is_some())
    {
        enrich(&mut Arc::make_mut(event).recording, other);
    }
}

fn enrich(recording: &mut Recording, other: &Recording) -> bool {
    let mut changed = false;
    if recording.artist.is_empty() && !other.artist.is_empty() {
        recording.artist.clone_from(&other.artist);
        changed = true;
    }
    if recording.album.is_none() && other.album.is_some() {
        recording.album.clone_from(&other.album);
        changed = true;
    }
    if recording.genre.is_none() && other.genre.is_some() {
        recording.genre.clone_from(&other.genre);
        changed = true;
    }
    changed
}

fn interval_end(start: i64, seconds: u64) -> i64 {
    start.saturating_add(i64::try_from(seconds).unwrap_or(i64::MAX))
}

/// Keep feedback and distinct replays. Concurrent observations are evidence of one
/// interval, not two listens; never add their seconds together.
fn context(mut result: Vec<Arc<Event>>, room: &str, snapshot: &[Event]) -> Vec<Arc<Event>> {
    if snapshot.is_empty() {
        return result;
    }

    struct Interval {
        index: usize,
        start: i64,
        end: i64,
        // Earlier entries cannot overlap if even this maximum ends before the query.
        max_end: i64,
        recording: RecordingKey,
    }

    let (mut timeline, queue): (Vec<_>, Vec<_>) = snapshot
        .iter()
        .filter(|e| e.room == room)
        .partition(|e| e.source != Source::PastQueue);
    // Match exactly dated observations before using overlap, so an earlier partial
    // interval can't consume the local counterpart of a replay later in the snapshot.
    timeline.retain(|event| event.started_at.is_some());
    timeline.sort_by_key(|e| e.started_at);

    let mut observations: HashMap<String, Vec<Interval>> = timeline
        .iter()
        .map(|e| (identity(&e.recording.title), Vec::new()))
        .collect();
    for (index, event) in result.iter().enumerate() {
        if let Some(start) = event.started_at.filter(|_| event.feedback.is_none()) {
            if let Some(intervals) = observations.get_mut(&identity(&event.recording.title)) {
                let end = interval_end(start, event.observed);
                intervals.push(Interval {
                    index,
                    start,
                    end,
                    max_end: end,
                    recording: event.key(),
                });
            }
        }
    }
    for intervals in observations.values_mut() {
        intervals.sort_by_key(|i| i.start);
        let mut max_end = i64::MIN;
        for interval in intervals {
            max_end = max_end.max(interval.end);
            interval.max_end = max_end;
        }
    }

    let mut matched = vec![false; result.len()];
    let mut matches = vec![None; timeline.len()];
    for exact in [true, false] {
        for (event, target) in timeline
            .iter()
            .zip(&mut matches)
            .filter(|(_, m)| m.is_none())
        {
            let Some(start) = event.started_at else {
                continue;
            };
            let recording = event.key();
            let intervals = &observations[&recording.title];
            let end = interval_end(start, event.observed);
            let limit =
                intervals.partition_point(|i| i.start <= start || (!exact && i.start < end));
            let best = intervals[..limit]
                .iter()
                .rev()
                .take_while(|i| {
                    if exact {
                        i.start == start
                    } else {
                        i.start == start || i.max_end > start
                    }
                })
                .filter(|i| !matched[i.index] && i.recording.compatible(&recording))
                .filter(|i| i.start == start || (i.start < end && i.end > start))
                .min_by_key(|i| (i.recording != recording, i.start.abs_diff(start)));
            if let Some(interval) = best {
                matched[interval.index] = true;
                *target = Some(interval.index);
            }
        }
    }
    for (event, target) in timeline.into_iter().zip(matches) {
        if let Some(index) = target {
            let existing = &mut result[index];
            if event.observed > existing.observed {
                let mut replacement = event.clone();
                enrich(&mut replacement.recording, &existing.recording);
                *existing = Arc::new(replacement);
            } else {
                enrich_event(existing, &event.recording);
            }
        } else {
            result.push(Arc::new(event.clone()));
        }
    }

    // A past-queue row has no interval. Enrich only the latest exact recording;
    // never let undated or partially identified queue rows count as listening.
    if !queue.is_empty() {
        let mut latest = HashMap::new();
        for (index, event) in result
            .iter()
            .enumerate()
            .filter(|(_, e)| e.feedback.is_none())
        {
            let best = latest.entry(event.key()).or_insert(index);
            if event.started_at >= result[*best].started_at {
                *best = index;
            }
        }
        for event in queue {
            match latest.entry(event.key()) {
                Entry::Occupied(found) => {
                    enrich_event(&mut result[*found.get()], &event.recording);
                }
                Entry::Vacant(slot) => {
                    slot.insert(result.len());
                    result.push(Arc::new(event.clone()));
                }
            }
        }
    }
    result
}

pub(super) fn merged(
    room: Option<&str>,
    local: Vec<Arc<Event>>,
    snapshots: HashMap<String, Vec<Event>>,
) -> Vec<Arc<Event>> {
    if let Some(room) = room {
        return context(local, room, snapshots.get(room).map_or(&[], Vec::as_slice));
    }
    if snapshots.is_empty() {
        return local;
    }
    let mut result = Vec::new();
    let mut overlaps: HashMap<String, Vec<Arc<Event>>> = HashMap::new();
    for event in local {
        if snapshots.contains_key(&event.room) {
            overlaps.entry(event.room.clone()).or_default().push(event);
        } else {
            result.push(event);
        }
    }
    for (room, rows) in snapshots {
        result.extend(context(
            overlaps.remove(&room).unwrap_or_default(),
            &room,
            &rows,
        ));
    }
    result
}

/// One look at a room, taken from the aggregator's projection.
pub(super) struct Observed<'a> {
    pub id: &'a str,
    pub playing: bool,
    pub recording: Option<Recording>,
    pub seek: Option<f64>,
    pub duration: Option<f64>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Tick {
    /// Monotonic seconds: they don't advance while the host sleeps.
    pub mono: f64,
    /// Elapsed wall time between observations also detects suspend on monotonic clocks
    /// that stop in sleep. It never determines how many seconds to credit.
    pub wall: f64,
    /// Wall clock, only used to date an event.
    pub unix: i64,
}

struct Sample {
    recording: Recording,
    key: RecordingKey,
    start: i64,
    last: Tick,
    credited: f64,
    /// Unchanged positions may mean the provider publishes less often than the host polls.
    pending: f64,
    position_moves: bool,
    seek: Option<f64>,
    event: Option<usize>,
}

impl Sample {
    fn new(recording: &Recording, key: RecordingKey, room: &Observed, tick: Tick) -> Self {
        Self {
            key,
            recording: recording.clone(),
            start: tick.unix,
            last: tick,
            credited: 0.0,
            pending: 0.0,
            position_moves: false,
            seek: position(room.seek),
            event: None,
        }
    }

    /// A short run from the end back to the start is a replay, not a continuation.
    fn wrapped(&self, room: &Observed) -> bool {
        let (Some(old), Some(length), Some(new)) =
            (self.seek, position(room.duration), position(room.seek))
        else {
            return false;
        };
        let edge = (length / 4.0).min(3.0);
        length > 0.0 && old >= length - edge && old <= length + 1.0 && new <= edge
    }

    fn continues(&self, key: &RecordingKey, room: &Observed, at: Tick) -> bool {
        self.key.compatible(key)
            && (0.0..=MAX_SAMPLE_GAP).contains(&(at.mono - self.last.mono))
            && (0.0..=MAX_SAMPLE_GAP).contains(&(at.wall - self.last.wall))
            && !self.wrapped(room)
    }

    fn advance(&mut self, room: &Observed, at: Tick) {
        let elapsed = at.mono - self.last.mono;
        let seek = position(room.seek);
        match (self.seek, seek) {
            (Some(old), Some(new)) if new == old => self.pending += elapsed,
            (Some(old), Some(new)) => {
                let available = elapsed + self.pending;
                let moved = new - old;
                // A jump beyond plausible playback is a seek. It may credit only the
                // latest interval, not earlier silence from an unchanged position.
                self.credited += if moved < 0.0 || moved > available + 2.0 {
                    elapsed
                } else {
                    moved.min(available)
                };
                self.pending = 0.0;
                self.position_moves = true;
            }
            _ => {
                if !self.position_moves {
                    self.credited += self.pending;
                }
                self.pending = 0.0;
                self.credited += elapsed;
            }
        }
        self.last = at;
        self.seek = seek;
    }

    fn seconds(&self) -> u64 {
        let fallback = if self.position_moves {
            0.0
        } else {
            self.pending
        };
        (self.credited + fallback).floor() as u64
    }
}

fn position(value: Option<f64>) -> Option<f64> {
    value.filter(|v| v.is_finite() && *v >= 0.0)
}

#[derive(Default)]
struct Room {
    plays: Vec<Arc<Event>>,
    votes: HashMap<RecordingKey, Arc<Event>>,
    sample: Option<Sample>,
    seen_at: u64,
}

impl Room {
    fn events(&self) -> impl Iterator<Item = &Arc<Event>> {
        self.plays.iter().chain(self.votes.values())
    }

    /// Metadata can disappear on refresh. Reuse a more complete vote identity only
    /// when it identifies one edition; never guess which of two known albums to clear.
    fn vote_key(&self, recording: &Recording) -> RecordingKey {
        let key = recording.key();
        if !key.artist.is_empty() && !key.album.is_empty() {
            return key;
        }
        let mut more_complete = self.votes.keys().filter(|other| {
            *other != &key
                && other.title == key.title
                && (key.artist.is_empty() || other.artist == key.artist)
                && (key.album.is_empty() || other.album == key.album)
        });
        if let Some(candidate) = more_complete.next() {
            if more_complete.next().is_none() {
                return candidate.clone();
            }
        }
        key
    }
}

/// Local, persisted evidence plus the in-flight samples that produce it.
#[derive(Default)]
pub(super) struct Journal {
    rooms: HashMap<String, Room>,
    active: Vec<String>,
    last_tick: Option<f64>,
    observation: u64,
    /// Bumped by every change to `events`, so persistence can tell what is unsaved.
    pub revision: u64,
}

impl Journal {
    /// `now` drops entries stamped implausibly far ahead (a damaged file or a wrong clock).
    pub(super) fn from_events(events: Vec<Event>, now: i64) -> Self {
        const SKEW: i64 = 86_400;
        let mut journal = Self::default();
        for event in events.into_iter().filter(|e| {
            e.source == Source::Local
                && e.evidence()
                && e.started_at
                    .is_some_and(|at| at > 0 && at <= now.saturating_add(SKEW))
        }) {
            let room = journal.rooms.entry(event.room.clone()).or_default();
            if event.feedback.is_some() {
                match room.votes.entry(event.key()) {
                    Entry::Vacant(slot) => {
                        slot.insert(Arc::new(event));
                    }
                    Entry::Occupied(mut slot) if slot.get().started_at <= event.started_at => {
                        slot.insert(Arc::new(event));
                    }
                    Entry::Occupied(_) => {}
                }
            } else {
                room.plays.push(Arc::new(event));
            }
        }
        journal
    }

    pub(super) fn snapshot(&self, room: Option<&str>) -> Vec<Arc<Event>> {
        if let Some(room) = room {
            self.rooms
                .get(room)
                .into_iter()
                .flat_map(Room::events)
                .filter(|e| e.evidence())
                .cloned()
                .collect()
        } else {
            self.rooms
                .values()
                .flat_map(Room::events)
                .filter(|e| e.evidence())
                .cloned()
                .collect()
        }
    }

    pub(super) fn clear(&mut self, now: f64) {
        self.active.clear();
        self.rooms.clear();
        self.last_tick = Some(self.last_tick.map_or(now, |last| last.max(now)));
        // Even if no rows were understood in memory, erase the on-disk journal.
        self.revision += 1;
    }

    /// Credit an interval only when two looks identify the same playing item.
    pub(super) fn observe(&mut self, rooms: &[Observed], tick: Tick) {
        if !tick.mono.is_finite() || self.last_tick.is_some_and(|last| tick.mono <= last) {
            return;
        }
        self.last_tick = Some(tick.mono);
        self.observation += 1;
        let seen_at = self.observation;
        for seen in rooms.iter().filter(|r| r.playing) {
            let Some(recording) = &seen.recording else {
                continue;
            };
            if !self.rooms.contains_key(seen.id) {
                self.rooms.insert(seen.id.to_owned(), Room::default());
            }
            let room = self.rooms.get_mut(seen.id).expect("observed room exists");
            if room.seen_at == seen_at {
                continue;
            }
            room.seen_at = seen_at;
            if room.sample.is_none() {
                self.active.push(seen.id.to_owned());
            }
            let key = recording.key();
            if let Some(sample) = room
                .sample
                .as_mut()
                .filter(|s| s.continues(&key, seen, tick))
            {
                sample.advance(seen, tick);
                let enriched = enrich(&mut sample.recording, recording);
                if enriched {
                    sample.key = sample.recording.key();
                }
                let seconds = sample.seconds();
                if let Some(index) = sample.event {
                    if seconds == 0 {
                        // This room can only have one active play, the last row.
                        room.plays.pop();
                        sample.event = None;
                        self.revision += 1;
                    } else {
                        let event = &mut room.plays[index];
                        if event.observed != seconds || enriched {
                            let event = Arc::make_mut(event);
                            event.observed = seconds;
                            if enriched {
                                enrich(&mut event.recording, &sample.recording);
                            }
                            self.revision += 1;
                        }
                    }
                } else if seconds > 0 {
                    sample.event = Some(room.plays.len());
                    room.plays.push(Arc::new(Event {
                        room: seen.id.to_owned(),
                        started_at: Some(sample.start),
                        recording: sample.recording.clone(),
                        feedback: None,
                        observed: seconds,
                        source: Source::Local,
                    }));
                    self.revision += 1;
                }
            } else {
                room.sample = Some(Sample::new(recording, key, seen, tick));
            }
        }

        // Don't rescan rooms with only past listening on every tick.
        let rooms = &mut self.rooms;
        self.active.retain(|id| {
            let room = rooms.get_mut(id).expect("active room exists");
            if room.seen_at == seen_at {
                return true;
            }
            room.sample = None;
            if room.plays.is_empty() && room.votes.is_empty() {
                rooms.remove(id);
            }
            false
        });
    }

    /// One opinion per recording per room. Repeating it adds no evidence.
    pub(super) fn rate(
        &mut self,
        room: &str,
        recording: &Recording,
        feedback: Feedback,
        at: i64,
    ) -> Event {
        let journal = self.rooms.entry(room.to_owned()).or_default();
        let key = journal.vote_key(recording);
        let votes = &mut journal.votes;
        let mut removed_partial = false;
        key.with_partial_keys(|old| {
            if old != &key {
                removed_partial |= votes.remove(old).is_some();
            }
        });
        let previous = votes.get(&key);
        if let Some(previous) = previous.filter(|vote| vote.feedback == Some(feedback)) {
            self.revision += u64::from(removed_partial);
            return (**previous).clone();
        }
        let mut recording = recording.clone();
        if let Some(previous) = previous {
            enrich(&mut recording, &previous.recording);
        }
        // Wall-clock changes must not leave an earlier vote on the same song active.
        let event = Event {
            room: room.to_owned(),
            started_at: Some(at),
            recording,
            feedback: Some(feedback),
            observed: 0,
            source: Source::Local,
        };
        votes.insert(key, Arc::new(event.clone()));
        self.revision += 1;
        event
    }

    /// Clearing a vote never touches the plays or moves an active sample.
    pub(super) fn clear_votes(&mut self, room: &str, recording: &Recording) -> bool {
        let Some(journal) = self.rooms.get_mut(room) else {
            return false;
        };
        let key = journal.vote_key(recording);
        // The provider may have since filled in artist/album metadata. An older
        // partial vote on this recording must not survive the clear.
        let mut changed = false;
        key.with_partial_keys(|old| changed |= journal.votes.remove(old).is_some());
        if changed {
            self.revision += 1;
        }
        if journal.sample.is_none() && journal.plays.is_empty() && journal.votes.is_empty() {
            self.rooms.remove(room);
        }
        changed
    }
}

/// Journal filters in the device's own calendar.
#[derive(Default, Debug)]
pub(super) struct Filter {
    pub artist: Option<TextFilter>,
    pub album: Option<TextFilter>,
    pub genre: Option<TextFilter>,
    pub query: Option<TextFilter>,
    pub weekday: Option<Weekday>,
    pub date: Option<NaiveDate>,
    /// Minutes since local midnight; the end is exclusive and 1440 means end of day.
    pub from: Option<u32>,
    pub until: Option<u32>,
}

#[derive(Debug)]
pub(super) struct TextFilter {
    term: String,
    literal: bool,
}

impl From<&str> for TextFilter {
    fn from(text: &str) -> Self {
        let folded = key(text);
        if folded.is_empty() {
            Self {
                term: text.trim().to_lowercase(),
                literal: true,
            }
        } else {
            Self {
                term: folded,
                literal: false,
            }
        }
    }
}

impl TextFilter {
    fn includes(&self, value: &str) -> bool {
        self.normalize(value).contains(&self.term)
    }

    fn normalize(&self, value: &str) -> String {
        if self.literal {
            value.to_lowercase()
        } else {
            key(value)
        }
    }

    fn query(&self, fields: [&str; 4]) -> bool {
        if self.literal {
            return fields.iter().any(|field| self.includes(field));
        }
        let normalized = fields.map(|field| self.normalize(field));
        self.term
            .split(' ')
            .all(|word| normalized.iter().any(|field| field.contains(word)))
    }
}

pub(super) fn parse_weekday(text: &str) -> Option<Weekday> {
    let text = text.trim().to_ascii_lowercase();
    if let Ok(number) = text.parse::<u8>() {
        return match number {
            1..=7 => Weekday::try_from(number - 1).ok(),
            _ => None,
        };
    }
    text.parse().ok()
}

/// `HH:MM`, where 24:00 is the end of the day.
pub(super) fn parse_clock(text: &str) -> Option<u32> {
    let (hour, minute) = text.trim().split_once(':')?;
    let part = |text: &str| -> Option<u32> {
        if text.len() != 2 || !text.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        text.parse().ok()
    };
    let (hour, minute) = (part(hour)?, part(minute)?);
    (minute < 60 && (hour < 24 || (hour == 24 && minute == 0))).then_some(hour * 60 + minute)
}

impl Filter {
    fn clock_includes(&self, minute: u32) -> bool {
        let (from, until) = (self.from.unwrap_or(0), self.until.unwrap_or(1440));
        // 22:00 to 06:00 spans midnight; equal bounds are the whole day.
        if from < until {
            (from..until).contains(&minute)
        } else {
            minute >= from || minute < until
        }
    }

    pub(super) fn includes<Z: TimeZone>(&self, event: &Event, zone: &Z) -> bool {
        let timed = self.weekday.is_some()
            || self.date.is_some()
            || self.from.is_some()
            || self.until.is_some();
        match event.started_at {
            Some(at) => {
                if timed {
                    let Some(local) =
                        DateTime::from_timestamp(at, 0).map(|t| t.with_timezone(zone))
                    else {
                        return false;
                    };
                    if self.date.is_some_and(|d| local.date_naive() != d)
                        || self.weekday.is_some_and(|d| local.weekday() != d)
                        || !self.clock_includes(local.hour() * 60 + local.minute())
                    {
                        return false;
                    }
                }
            }
            None if timed => return false,
            None => {}
        }
        let recording = &event.recording;
        let album = recording.album.as_deref().unwrap_or_default();
        let genre = recording.genre.as_deref().unwrap_or_default();
        self.artist
            .as_ref()
            .is_none_or(|term| term.includes(&recording.artist))
            && self.album.as_ref().is_none_or(|term| term.includes(album))
            && self.genre.as_ref().is_none_or(|term| term.includes(genre))
            && self
                .query
                .as_ref()
                .is_none_or(|term| term.query([&recording.title, &recording.artist, album, genre]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;

    fn rec(title: &str, artist: &str) -> Recording {
        Recording::new(title, artist, Some("Record"), Some("Jazz")).unwrap()
    }

    fn room(id: &str, playing: bool, seek: Option<f64>) -> Observed<'_> {
        Observed {
            id,
            playing,
            recording: Some(rec("Song", "Player")),
            seek,
            duration: Some(200.0),
        }
    }

    fn tick(mono: f64) -> Tick {
        Tick {
            mono,
            wall: mono,
            unix: 1_800_000_000 + mono as i64,
        }
    }

    fn seconds(journal: &Journal) -> Vec<u64> {
        journal.snapshot(None).iter().map(|e| e.observed).collect()
    }

    #[test]
    fn no_credit_for_suspension_pauses_or_vanished_rooms() {
        let mut journal = Journal::default();
        journal.observe(
            &[room("one", true, None), room("two", false, None)],
            tick(0.0),
        );
        journal.observe(&[room("one", true, None)], tick(8.0));
        // Nobody looked for an hour: the gap isn't listening.
        journal.observe(&[room("one", true, None)], tick(3600.0));
        journal.observe(&[], tick(3602.0));
        journal.observe(&[room("one", true, None)], tick(3604.0));
        assert_eq!(seconds(&journal), [8]);
        assert_eq!(journal.snapshot(None)[0].started_at, Some(1_800_000_000));
    }

    #[test]
    fn a_pause_between_looks_is_not_listening_once_the_position_is_known_to_move() {
        let mut journal = Journal::default();
        journal.observe(&[room("one", true, Some(10.0))], tick(0.0));
        journal.observe(&[room("one", true, Some(14.0))], tick(4.0));
        // Paused for 20 s between looks: the position advanced 2 s in 22 s of wall time.
        journal.observe(&[room("one", true, Some(16.0))], tick(26.0));
        assert_eq!(seconds(&journal), [6]);
        // A user seeking far ahead can't create more credit than the clock allows.
        journal.observe(&[room("one", true, Some(150.0))], tick(30.0));
        assert_eq!(seconds(&journal), [10]);
    }

    #[test]
    fn a_provider_that_never_reports_movement_is_credited_by_wall_time() {
        let mut journal = Journal::default();
        for t in [0.0, 4.0, 8.0] {
            journal.observe(&[room("one", true, Some(0.0))], tick(t));
        }
        assert_eq!(seconds(&journal), [8]);
    }

    #[test]
    fn position_correction_retracts_guessed_time_and_ignores_out_of_order_ticks() {
        let mut journal = Journal::default();
        journal.observe(&[room("one", true, Some(20.0))], tick(0.0));
        journal.observe(&[room("one", true, Some(20.0))], tick(20.0));
        assert_eq!(seconds(&journal), [20]);
        journal.observe(&[room("one", true, Some(20.5))], tick(21.0));
        assert!(seconds(&journal).is_empty());
        // An older room snapshot cannot roll the next interval back or replace the sample.
        journal.observe(&[], tick(19.0));
        journal.observe(&[room("one", true, Some(22.5))], tick(23.0));
        assert_eq!(seconds(&journal), [2]);
    }

    #[test]
    fn a_sleeping_monotonic_clock_is_not_evidence_of_continuous_playback() {
        let mut journal = Journal::default();
        journal.observe(&[room("one", true, None)], tick(0.0));
        journal.observe(
            &[room("one", true, None)],
            Tick {
                wall: 3600.0,
                ..tick(1.0)
            },
        );
        assert!(seconds(&journal).is_empty());
        journal.observe(
            &[room("one", true, None)],
            Tick {
                wall: 3604.0,
                ..tick(5.0)
            },
        );
        assert_eq!(seconds(&journal), [4]);
    }

    #[test]
    fn late_metadata_stays_on_the_same_sample_without_merging_known_editions() {
        let mut journal = Journal::default();
        let no_metadata = Observed {
            recording: Recording::new("Song", "", None, None),
            ..room("one", true, None)
        };
        journal.observe(&[no_metadata], tick(0.0));
        journal.observe(&[room("one", true, None)], tick(6.0));
        let other = || Observed {
            recording: Recording::new("Song", "Player", Some("Live"), None),
            ..room("one", true, None)
        };
        journal.observe(&[other()], tick(7.0));
        journal.observe(&[other()], tick(9.0));
        let rows = journal.snapshot(Some("one"));
        assert_eq!(
            rows.iter()
                .map(|e| (e.observed, e.recording.album.as_deref()))
                .collect::<Vec<_>>(),
            [(6, Some("Record")), (2, Some("Live"))]
        );
    }

    #[test]
    fn wrapping_to_the_start_is_a_replay_and_a_new_event() {
        let mut journal = Journal::default();
        journal.observe(&[room("one", true, Some(190.0))], tick(0.0));
        journal.observe(&[room("one", true, Some(199.0))], tick(9.0));
        journal.observe(&[room("one", true, Some(1.0))], tick(12.0));
        journal.observe(&[room("one", true, Some(5.0))], tick(16.0));
        assert_eq!(seconds(&journal), [9, 4]);
    }

    #[test]
    fn short_track_repeat_starts_a_new_listen() {
        let look = |seek| Observed {
            duration: Some(5.0),
            ..room("one", true, Some(seek))
        };
        let mut journal = Journal::default();
        journal.observe(&[look(2.0)], tick(0.0));
        journal.observe(&[look(4.0)], tick(2.0));
        journal.observe(&[look(1.0)], tick(4.0));
        journal.observe(&[look(3.0)], tick(6.0));
        assert_eq!(seconds(&journal), [2, 2]);
    }

    #[test]
    fn another_song_or_room_never_inherits_a_sample() {
        let mut journal = Journal::default();
        journal.observe(&[room("one", true, None)], tick(0.0));
        let mut next = room("one", true, None);
        next.recording = Some(rec("Other", "Player"));
        journal.observe(&[next], tick(5.0));
        journal.observe(&[room("two", true, None)], tick(10.0));
        assert!(journal.snapshot(None).is_empty());
    }

    #[test]
    fn votes_are_deduplicated_and_clearing_keeps_plays_and_other_rooms() {
        let mut journal = Journal::default();
        journal.observe(&[room("one", true, None)], tick(0.0));
        journal.observe(&[room("one", true, None)], tick(10.0));
        let song = rec("Song", "Player");
        journal.rate("one", &song, Feedback::Like, 100);
        journal.rate("one", &song, Feedback::Like, 101);
        journal.rate("two", &song, Feedback::Skip, 102);
        journal.rate("one", &song, Feedback::Dislike, 103);
        let desk = journal.snapshot(Some("one"));
        assert_eq!(
            desk.iter()
                .filter_map(|event| event.feedback)
                .collect::<Vec<_>>(),
            [Feedback::Dislike]
        );
        // Playing continues while the vote is removed: the sample must still find its event.
        assert!(journal.clear_votes("one", &rec("SONG", "player")));
        assert!(!journal.clear_votes("one", &song));
        journal.observe(&[room("one", true, None)], tick(14.0));
        let desk = journal.snapshot(Some("one"));
        assert_eq!((desk[0].feedback, desk[0].observed), (None, 14));
        assert_eq!(
            journal.snapshot(Some("two"))[0].feedback,
            Some(Feedback::Skip)
        );
    }

    #[test]
    fn a_complete_vote_replaces_partial_feedback_but_clear_leaves_other_editions() {
        let mut journal = Journal::default();
        let unknown = Recording::new("Song", "Player", None, None).unwrap();
        let studio = rec("Song", "Player");
        let live = Recording::new("Song", "Player", Some("Live"), None).unwrap();
        journal.rate("one", &unknown, Feedback::Dislike, 100);
        journal.rate("one", &studio, Feedback::Like, 99);
        journal.rate("one", &live, Feedback::Skip, 98);
        assert!(journal.clear_votes("one", &studio));
        let rows = journal.snapshot(Some("one"));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].recording, live);
        assert_eq!(rows[0].feedback, Some(Feedback::Skip));
    }

    #[test]
    fn feedback_follows_a_unique_recording_when_provider_metadata_disappears() {
        let mut journal = Journal::default();
        let studio = rec("Song", "Player");
        let partial = Recording::new("Song", "Player", None, None).unwrap();
        journal.rate("one", &studio, Feedback::Dislike, 100);
        journal.rate("one", &partial, Feedback::Like, 101);
        let rows = journal.snapshot(Some("one"));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].recording, studio);
        assert_eq!(rows[0].feedback, Some(Feedback::Like));
        assert!(journal.clear_votes("one", &partial));
        assert!(journal.snapshot(Some("one")).is_empty());

        let live = Recording::new("Song", "Player", Some("Live"), None).unwrap();
        journal.rate("one", &studio, Feedback::Dislike, 103);
        journal.rate("one", &live, Feedback::Skip, 104);
        assert!(!journal.clear_votes("one", &partial));
        assert_eq!(journal.snapshot(Some("one")).len(), 2);
    }

    #[test]
    fn clearing_listens_rejects_a_late_poll_captured_before_the_clear() {
        let mut journal = Journal::default();
        journal.observe(&[room("one", true, None)], tick(0.0));
        journal.observe(&[room("one", true, None)], tick(4.0));
        journal.clear(8.0);
        journal.observe(&[room("one", true, None)], tick(7.0));
        journal.observe(&[room("one", true, None)], tick(9.0));
        assert!(seconds(&journal).is_empty());
        journal.observe(&[room("one", true, None)], tick(11.0));
        assert_eq!(seconds(&journal), [2]);
    }

    #[test]
    fn restart_keeps_votes_without_playback_and_drops_impossible_dates() {
        let now = 1_800_000_000;
        let vote = |at| Event {
            room: "one".into(),
            started_at: Some(at),
            recording: rec("Song", "Player"),
            feedback: Some(Feedback::Like),
            observed: 0,
            source: Source::Local,
        };
        let journal = Journal::from_events(
            vec![
                Event {
                    started_at: Some(now - 5),
                    feedback: Some(Feedback::Dislike),
                    ..vote(now)
                },
                vote(now),
                vote(now + 29 * 86_400),
                vote(0),
            ],
            now,
        );
        let rows = journal.snapshot(None);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].feedback, Some(Feedback::Like));
        assert_eq!(rows[0].observed, 0);
    }

    fn aggregator(room: &str, start: i64, observed: u64, genre: Option<&str>) -> Event {
        Event {
            room: room.into(),
            started_at: Some(start),
            recording: Recording::new("Song", "Player", Some("Record"), genre).unwrap(),
            feedback: None,
            observed,
            source: Source::Aggregator,
        }
    }

    fn local(room: &str, start: i64, observed: u64) -> Event {
        Event {
            source: Source::Local,
            recording: Recording::new("Song", "Player", Some("Record"), None).unwrap(),
            ..aggregator(room, start, observed, None)
        }
    }

    #[test]
    fn concurrent_observations_of_one_interval_are_one_listen_but_replays_stay() {
        let mut vote = local("one", 500, 0);
        vote.feedback = Some(Feedback::Like);
        let events = [local("one", 1000, 20), vote, local("one", 2000, 10)]
            .into_iter()
            .map(Arc::new)
            .collect();
        let snapshot = [
            // Same interval seen earlier and longer by the engine: one event, the larger count.
            aggregator("one", 998, 25, Some("Jazz")),
            // A separate replay far from either local sample.
            aggregator("one", 5000, 30, None),
            Event {
                started_at: None,
                source: Source::PastQueue,
                ..aggregator("one", 0, 0, Some("Pop"))
            },
        ];
        let merged = context(events, "one", &snapshot);
        assert_eq!(
            merged
                .iter()
                .map(|e| (e.started_at, e.observed, e.feedback.is_some()))
                .collect::<Vec<_>>(),
            [
                (Some(998), 25, false),
                (Some(500), 0, true),
                (Some(2000), 10, false),
                (Some(5000), 30, false)
            ]
        );
        // The undated queue row only enriches an existing timestamped observation.
        assert_eq!(merged[3].recording.genre.as_deref(), Some("Pop"));
        assert_eq!(merged[0].recording.genre.as_deref(), Some("Jazz"));
        assert!(context(Vec::new(), "two", &snapshot).is_empty());
    }

    #[test]
    fn an_overlapping_partial_snapshot_does_not_absorb_a_separately_dated_replay() {
        let snapshot = [
            aggregator("one", 998, 20, Some("Jazz")),
            aggregator("one", 1000, 30, None),
            aggregator("other", 998, 999, None),
        ];
        let mut partial = local("one", 1000, 10);
        partial.recording.album = None;
        let rows = context(vec![Arc::new(partial)], "one", &snapshot);
        assert_eq!(
            rows.iter()
                .map(|e| (e.started_at, e.observed))
                .collect::<Vec<_>>(),
            [(Some(1000), 30), (Some(998), 20)]
        );
        assert_eq!(rows[0].recording.album.as_deref(), Some("Record"));
    }

    #[test]
    fn an_undated_queue_row_alone_is_kept_once_and_scoped_to_its_room() {
        let queue = Event {
            started_at: None,
            source: Source::PastQueue,
            ..aggregator("one", 0, 0, None)
        };
        let merged = context(Vec::new(), "one", &[queue.clone(), queue]);
        assert_eq!(merged.len(), 1);
        assert!(!merged[0].evidence());
    }

    #[test]
    fn overnight_ranges_use_the_clock_and_weekday_of_the_observation() {
        let zone = FixedOffset::east_opt(2 * 3600).unwrap();
        // Monday 2027-01-18 23:30 and Tuesday 01:15 local, 06:00 local.
        let at = |h, m, d| {
            zone.with_ymd_and_hms(2027, 1, d, h, m, 0)
                .unwrap()
                .timestamp()
        };
        let events = [
            local("a", at(23, 30, 18), 1),
            local("a", at(1, 15, 19), 1),
            local("a", at(6, 0, 19), 1),
        ];
        let filter = Filter {
            from: Some(22 * 60),
            until: Some(6 * 60),
            ..Filter::default()
        };
        let hits: Vec<_> = events.iter().map(|e| filter.includes(e, &zone)).collect();
        assert_eq!(hits, [true, true, false]);
        let monday = Filter {
            weekday: parse_weekday("1"),
            ..Filter::default()
        };
        assert_eq!(
            events
                .iter()
                .map(|e| monday.includes(e, &zone))
                .collect::<Vec<_>>(),
            [true, false, false]
        );
        let day = Filter {
            date: NaiveDate::from_ymd_opt(2027, 1, 19),
            until: Some(1440),
            ..Filter::default()
        };
        assert_eq!(
            events
                .iter()
                .map(|e| day.includes(e, &zone))
                .collect::<Vec<_>>(),
            [false, true, true]
        );
        let all_day = Filter {
            from: Some(600),
            until: Some(600),
            ..Filter::default()
        };
        assert!(events.iter().all(|e| all_day.includes(e, &zone)));
    }

    #[test]
    fn undated_rows_never_satisfy_a_time_filter_and_text_filters_fold_case_and_accents() {
        let zone = FixedOffset::east_opt(0).unwrap();
        let mut row = local("a", 0, 0);
        row.started_at = None;
        row.recording =
            Recording::new("Wide Open", "Björk", Some("Post"), Some("Art Pop")).unwrap();
        assert!(!Filter {
            from: Some(0),
            until: Some(60),
            ..Filter::default()
        }
        .includes(&row, &zone));
        let text = Filter {
            artist: Some("BJORK".into()),
            genre: Some("art".into()),
            query: Some("open post".into()),
            ..Filter::default()
        };
        assert!(text.includes(&row, &zone));
        assert!(!Filter {
            album: Some("rec".into()),
            ..Filter::default()
        }
        .includes(&row, &zone));
    }

    #[test]
    fn clock_and_weekday_inputs_are_strict() {
        assert_eq!(parse_clock("24:00"), Some(1440));
        assert_eq!(parse_clock("06:05"), Some(365));
        for bad in [
            "24:01",
            "7",
            "12:60",
            "",
            "x:y",
            "1:00",
            "08:+1",
            "4294967295:00",
        ] {
            assert_eq!(parse_clock(bad), None, "{bad}");
        }
        assert_eq!(parse_weekday("7"), Some(Weekday::Sun));
        assert_eq!(parse_weekday("Tue"), Some(Weekday::Tue));
        assert_eq!(parse_weekday("0"), None);
        assert_eq!(parse_weekday("8"), None);
    }
}
