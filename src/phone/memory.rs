//! Listening memory and the catalog mix built from it.
//!
//! The journal is this device's own evidence: elapsed play it observed and the listener's
//! feedback. It is private, atomic and survives restarts, only when the host opts in
//! (`Memory::persistent`); otherwise it lives for the session. Provider context (the
//! engine's live play record and a provider's past queue) is read fresh and merged for
//! display and ranking, never copied into the file. Local evidence has no history cap,
//! and no external search or model service receives the journal.
use super::{history, support, Capability, Support, ZoneTarget};
use crate::{
    adapters::roon::supplemental::RoonSupplementalObservation,
    api::AppState,
    bus::{PlaybackState, Zone},
    mcp::refs::{RefTable, DEFAULT_CAPACITY},
    standalone::StandaloneEngine,
};
use anyhow::{anyhow, bail, ensure, Context as _, Result};
use chrono::{Local, NaiveDate};
use journal::{
    merged, parse_clock, parse_weekday, Event, Feedback, Filter, Journal, Observed, Recording,
    Source, TextFilter, Tick,
};
use program::Program;
use serde_json::Value;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

mod journal;
mod program;
mod store;

/// Observation ticks are frequent. Unsaved changes wait this long before a background write;
/// votes, clearing and shutdown write at once.
const SAVE_INTERVAL: Duration = Duration::from_secs(30);
/// A provider's past queue gains an item whenever a song ends; refresh at least this often.
const QUEUE_TTL: Duration = Duration::from_secs(60);

struct State {
    journal: Journal,
    /// The provider's session history before this clear is no longer part of the journal.
    cleared_at: Option<i64>,
    /// Newest revision known to be on disk.
    saved: u64,
    background_pending: bool,
    attempted: Instant,
}

#[derive(Default)]
struct Queues {
    generation: u64,
    rooms: HashMap<String, Queue>,
}

struct Queue {
    epoch: u64,
    current: Option<journal::RecordingKey>,
    requested: Instant,
    rows: Arc<[Event]>,
}

struct Inner {
    state: Mutex<State>,
    store: Option<store::Store>,
    writing: Mutex<()>,
    epoch: Instant,
    queues: Mutex<Queues>,
}

impl Inner {
    fn new(store: Option<store::Store>) -> Self {
        let events = store.as_ref().map(store::Store::load).unwrap_or_default();
        Self {
            state: Mutex::new(State {
                journal: Journal::from_events(events, unix_now()),
                cleared_at: None,
                saved: 0,
                background_pending: false,
                attempted: Instant::now(),
            }),
            store,
            writing: Mutex::default(),
            epoch: Instant::now(),
            queues: Mutex::default(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn queues(&self) -> MutexGuard<'_, Queues> {
        self.queues.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn schedule_background(&self) -> bool {
        if self.store.is_none() {
            return false;
        }
        let mut state = self.state();
        if state.background_pending
            || state.journal.revision == state.saved
            || state.attempted.elapsed() < SAVE_INTERVAL
        {
            return false;
        }
        state.background_pending = true;
        true
    }

    /// Serialize and sync on the blocking worker. Acquire the write lane before taking
    /// a snapshot so a backlogged flush never retains or writes stale listening data.
    fn save(&self, background: bool) -> std::io::Result<()> {
        let Some(store) = &self.store else {
            return Ok(());
        };
        let _writer = self.writing.lock().unwrap_or_else(|e| e.into_inner());
        let (revision, snapshot, explicitly_cleared) = {
            let mut state = self.state();
            let revision = state.journal.revision;
            if revision == state.saved {
                if background {
                    state.background_pending = false;
                }
                return Ok(());
            }
            state.attempted = Instant::now();
            (
                revision,
                state.journal.snapshot(None),
                state.cleared_at.is_some(),
            )
        };
        if explicitly_cleared {
            store.allow_replacement_after_clear();
        }
        let result = store.write(revision, snapshot.iter().map(Arc::as_ref));
        let mut state = self.state();
        if background {
            state.background_pending = false;
        }
        if result.is_ok() {
            state.saved = revision;
        }
        result.map(|_| ())
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Err(error) = self.save(false) {
            tracing::warn!(%error, "Could not save the listening journal on shutdown");
        }
    }
}

fn wall_now() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

fn unix_seconds(wall: Duration) -> i64 {
    i64::try_from(wall.as_secs()).unwrap_or(i64::MAX)
}

fn unix_now() -> i64 {
    unix_seconds(wall_now())
}

/// Held by the standalone engine. Cheap to clone; every clone is the same journal.
#[derive(Clone)]
pub(crate) struct Memory {
    inner: Arc<Inner>,
}

impl Default for Memory {
    /// Session-only: nothing is ever written to disk.
    fn default() -> Self {
        Self {
            inner: Arc::new(Inner::new(None)),
        }
    }
}

impl Memory {
    /// Persist in the host's config directory, like every other private state file.
    pub(crate) fn persistent() -> Self {
        Self::open(crate::config::get_config_file_path(store::FILE))
    }

    pub(crate) fn open(path: PathBuf) -> Self {
        Self {
            inner: Arc::new(Inner::new(Some(store::Store::new(path)))),
        }
    }

    fn with_journal<T>(&self, read: impl FnOnce(&mut Journal) -> T) -> T {
        read(&mut self.inner.state().journal)
    }

    /// Write anything unsaved. Dropping the last handle does this too; call it earlier to
    /// report a failure.
    pub(crate) async fn flush(&self) -> Result<()> {
        if self.inner.store.is_none() {
            return Ok(());
        }
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || inner.save(false))
            .await
            .context("The listening journal writer stopped.")?
            .map_err(|error| anyhow!("Couldn’t save listening history. {error}"))
    }

    fn observe_zones(&self, zones: &[Zone], tick: Tick) {
        let rooms: Vec<Observed<'_>> = zones
            .iter()
            .filter(|zone| zone.state == PlaybackState::Playing)
            .map(|zone| Observed {
                id: zone.zone_id.as_str(),
                playing: true,
                recording: recording_of(zone),
                seek: zone.now_playing.as_ref().and_then(|s| s.seek_position),
                duration: zone.now_playing.as_ref().and_then(|s| s.duration),
            })
            .collect();
        self.with_journal(|journal| journal.observe(&rooms, tick));
        self.inner
            .queues()
            .rooms
            .retain(|room, _| zones.iter().any(|zone| &zone.zone_id == room));
        // Never snapshot, serialize or write history on the observation path.
        if self.inner.schedule_background() {
            let inner = self.inner.clone();
            tokio::task::spawn_blocking(move || {
                if let Err(error) = inner.save(true) {
                    tracing::warn!(%error, "Could not save the listening journal");
                }
            });
        }
    }

    fn tick(&self) -> Tick {
        let wall = wall_now();
        Tick {
            mono: self.inner.epoch.elapsed().as_secs_f64(),
            wall: wall.as_secs_f64(),
            unix: unix_seconds(wall),
        }
    }

    fn clear(&self) {
        let mut state = self.inner.state();
        let tick = self.tick();
        state.journal.clear(tick.mono);
        state.cleared_at = state.cleared_at.max(Some(tick.unix));
        let mut queues = self.inner.queues();
        queues.rooms.clear();
        queues.generation += 1;
    }

    fn merged(
        &self,
        room: Option<&str>,
        mut snapshots: HashMap<String, Vec<Event>>,
    ) -> Vec<Arc<Event>> {
        let (local, cleared_at) = {
            let state = self.inner.state();
            (state.journal.snapshot(room), state.cleared_at)
        };
        if let Some(cutoff) = cleared_at {
            // The shared projection keeps its own record. Keep provider catalog context
            // but do not re-display or rank elapsed play from before the user's clear.
            // A second-resolution start in the same second may predate the clear.
            for rows in snapshots.values_mut() {
                rows.retain(|e| e.started_at.is_none_or(|at| at > cutoff));
            }
        }
        merged(room, local, snapshots)
    }
}

fn recording_of(zone: &Zone) -> Option<Recording> {
    let song = zone.now_playing.as_ref()?;
    Recording::new(
        &song.title,
        &song.artist,
        Some(&song.album),
        song.metadata.as_ref().and_then(|m| m.genre.as_deref()),
    )
}

/// The engine's own event-driven play record, grouped by room. Always fresh, so there is
/// nothing to keep in step with it.
fn aggregator_events(state: &AppState, room: Option<&str>) -> HashMap<String, Vec<Event>> {
    let now = unix_now();
    let snapshot = state.aggregator.listening_history(room, None, |_| true);
    let mut rooms: HashMap<String, Vec<Event>> = HashMap::new();
    for play in &snapshot.plays {
        let Some(zone) = play.zone_id.as_deref() else {
            continue;
        };
        let started = i64::try_from(play.started_at).unwrap_or(i64::MAX);
        if !(1..=now).contains(&started) {
            continue;
        }
        let genre = (!play.genres.is_empty()).then(|| play.genres.join(", "));
        let Some(recording) = Recording::new(
            &play.title,
            play.artist.as_deref().unwrap_or_default(),
            play.album.as_deref(),
            genre.as_deref(),
        ) else {
            continue;
        };
        rooms.entry(zone.to_owned()).or_default().push(Event {
            room: zone.to_owned(),
            started_at: Some(started),
            recording,
            feedback: None,
            observed: play.observed_seconds.unwrap_or(0),
            source: Source::Aggregator,
        });
    }
    rooms
}

async fn ready_epoch(engine: &StandaloneEngine) -> Option<u64> {
    match engine.state().aggregator.roon_supplemental().await {
        Some(RoonSupplementalObservation::Ready { epoch, .. }) => Some(epoch),
        _ => None,
    }
}

/// Cache only room-scoped catalog context, bound to the committed native session.
async fn past_queue(engine: &StandaloneEngine, room: &str) -> Option<Arc<[Event]>> {
    room.strip_prefix("roon:")?;
    let epoch = ready_epoch(engine).await?;
    let current = recording_of(&zone(engine, room).await.ok()?).map(|r| r.key());
    let inner = &engine.memory.inner;
    let requested = Instant::now();
    let generation = {
        let queues = inner.queues();
        if let Some(queue) = queues.rooms.get(room).filter(|q| {
            q.epoch == epoch && q.current == current && q.requested.elapsed() < QUEUE_TTL
        }) {
            return Some(queue.rows.clone());
        }
        queues.generation
    };

    let Value::Array(rows) = history::read(engine.state(), room).await.ok()? else {
        return None;
    };
    if recording_of(&zone(engine, room).await.ok()?).map(|r| r.key()) != current
        || ready_epoch(engine).await != Some(epoch)
    {
        return None;
    }
    let rows: Arc<[Event]> = rows
        .into_iter()
        .filter(|row| row["source"] == "pastQueue" && row["roomID"].as_str() == Some(room))
        .filter_map(|row| {
            Some(Event {
                room: room.to_owned(),
                started_at: None,
                recording: Recording::new(
                    row["title"].as_str()?,
                    row["artist"].as_str().unwrap_or_default(),
                    row["album"].as_str(),
                    row["genre"].as_str(),
                )?,
                feedback: None,
                observed: 0,
                source: Source::PastQueue,
            })
        })
        .collect::<Vec<_>>()
        .into();
    let mut queues = inner.queues();
    if queues.generation != generation {
        return None;
    }
    if let Some(newer) = queues.rooms.get(room).filter(|q| q.requested > requested) {
        return (newer.epoch == epoch && newer.current == current).then(|| newer.rows.clone());
    }
    queues.rooms.insert(
        room.to_owned(),
        Queue {
            epoch,
            current,
            requested,
            rows: rows.clone(),
        },
    );
    Some(rows)
}

async fn zone(engine: &StandaloneEngine, room: &str) -> Result<Zone> {
    engine
        .state()
        .aggregator
        .get_zone(room)
        .await
        .ok_or_else(|| anyhow!("The pinned room is no longer available."))
}

/// Observe elapsed play in every visible room, given the room read the caller already made.
/// Pass the complete list: a room missing from it ends its listening sample. Cheap; writes
/// happen in the background, so call it from within the runtime.
pub(crate) fn observe(engine: &StandaloneEngine, zones: &[Zone]) {
    engine.memory.observe_zones(zones, engine.memory.tick());
}

/// The room's merged record for the director: this device's journal, the engine's play
/// record and the provider's past queue, as journal event objects. `startedAt` is null
/// for a past-queue item, which proves nothing was heard.
pub(crate) async fn events(engine: &StandaloneEngine, room: &str) -> Result<Vec<Value>> {
    let queue = past_queue(engine, room).await;
    zone(engine, room).await?;
    let mut snapshots = aggregator_events(engine.state(), Some(room));
    if let Some(queue) = queue {
        snapshots
            .entry(room.to_owned())
            .or_default()
            .extend(queue.iter().cloned());
    }
    Ok(event_rows(engine.memory.merged(Some(room), snapshots)))
}

pub(crate) async fn dispatch(engine: &StandaloneEngine, request: Value) -> Result<Value> {
    match request["op"].as_str() {
        Some("journal") => journal_rows(engine, &request),
        Some("feedback") => feedback(engine, &request).await,
        Some("clearJournal") => {
            engine.memory.clear();
            engine.memory.flush().await?;
            Ok(Value::Null)
        }
        Some("mix") => mix(engine, &request).await,
        _ => bail!("Unknown listening memory request."),
    }
}

fn optional<'a>(request: &'a Value, name: &str) -> Result<Option<&'a str>> {
    match &request[name] {
        Value::Null => Ok(None),
        Value::String(text) => Ok(Some(text.trim()).filter(|t| !t.is_empty())),
        _ => bail!("Check the {name} filter."),
    }
}

fn filter(request: &Value) -> Result<Filter> {
    let text = |name| optional(request, name).map(|v| v.map(TextFilter::from));
    let clock = |name| -> Result<Option<u32>> {
        optional(request, name)?
            .map(|v| parse_clock(v).ok_or_else(|| anyhow!("Enter {name} as HH:MM.")))
            .transpose()
    };
    let weekday = match &request["weekday"] {
        Value::Number(n) => Some(n.to_string()),
        _ => optional(request, "weekday")?.map(str::to_owned),
    };
    let from = clock("from")?;
    ensure!(
        from != Some(1440),
        "Use 24:00 only as the end of a time range."
    );
    Ok(Filter {
        artist: text("artist")?,
        album: text("album")?,
        genre: text("genre")?,
        query: text("query")?,
        weekday: weekday
            .map(|w| {
                parse_weekday(&w)
                    .ok_or_else(|| anyhow!("Choose a weekday from 1 (Monday) to 7 (Sunday)."))
            })
            .transpose()?,
        date: optional(request, "date")?
            .map(|d| {
                let format_error = || anyhow!("Enter the date as YYYY-MM-DD.");
                ensure!(
                    d.len() == 10
                        && d.bytes().enumerate().all(|(i, c)| {
                            if i == 4 || i == 7 {
                                c == b'-'
                            } else {
                                c.is_ascii_digit()
                            }
                        }),
                    format_error()
                );
                NaiveDate::parse_from_str(d, "%Y-%m-%d").map_err(|_| format_error())
            })
            .transpose()?,
        from,
        until: clock("to")?,
    })
}

/// Listening only, newest first, in the device's local time. Past-queue items are catalog
/// rows rather than listens and are left out.
fn journal_rows(engine: &StandaloneEngine, request: &Value) -> Result<Value> {
    let filter = filter(request)?;
    let room = optional(request, "room")?;
    let snapshots = aggregator_events(engine.state(), room);
    let mut rows = engine.memory.merged(room, snapshots);
    rows.retain(|event| event.evidence() && filter.includes(event, &Local));
    Ok(Value::Array(event_rows(rows)))
}

fn event_rows(mut rows: Vec<Arc<Event>>) -> Vec<Value> {
    rows.sort_unstable_by(|a, b| {
        b.started_at
            .cmp(&a.started_at)
            .then_with(|| b.feedback.is_some().cmp(&a.feedback.is_some()))
            .then_with(|| a.room.cmp(&b.room))
            .then_with(|| a.recording.title.cmp(&b.recording.title))
            .then_with(|| a.recording.artist.cmp(&b.recording.artist))
            .then_with(|| a.recording.album.cmp(&b.recording.album))
            .then_with(|| b.observed.cmp(&a.observed))
            .then_with(|| a.recording.genre.cmp(&b.recording.genre))
            .then_with(|| a.source.name().cmp(b.source.name()))
            .then_with(|| {
                a.feedback
                    .map(Feedback::name)
                    .cmp(&b.feedback.map(Feedback::name))
            })
    });
    rows.iter().map(|event| event.to_json()).collect()
}

async fn feedback(engine: &StandaloneEngine, request: &Value) -> Result<Value> {
    let room = optional(request, "room")?.ok_or_else(|| anyhow!("Choose a room."))?;
    let given = &request["track"];
    ensure!(given.is_object(), "Choose a song.");
    let field = |name: &str| match &given[name] {
        Value::Null => Ok(None),
        Value::String(value) => Ok(Some(value.as_str())),
        _ => bail!("Check the song’s {name}."),
    };
    let requested = Recording::new(
        field("title")?.unwrap_or_default(),
        field("artist")?.unwrap_or_default(),
        field("album")?,
        None,
    )
    .ok_or_else(|| anyhow!("Choose a song."))?;
    // The room may have moved on since the listener looked. Never vote on another song.
    let selected = zone(engine, room).await?;
    let current = (selected.state != PlaybackState::Stopped)
        .then(|| recording_of(&selected))
        .flatten()
        .ok_or_else(|| anyhow!("Nothing is playing in this room."))?;
    ensure!(
        requested.key().is_current(&current.key()),
        "That song is no longer playing."
    );
    let vote = request["feedback"].as_str().unwrap_or_default();
    let event = if vote == "clear" {
        engine
            .memory
            .with_journal(|journal| journal.clear_votes(room, &current));
        Event {
            room: room.to_owned(),
            started_at: Some(unix_now()),
            recording: current,
            feedback: None,
            observed: 0,
            source: Source::Local,
        }
    } else {
        let vote =
            Feedback::parse(vote).ok_or_else(|| anyhow!("Choose like, dislike, skip or clear."))?;
        engine
            .memory
            .with_journal(|journal| journal.rate(room, &current, vote, unix_now()))
    };
    engine.memory.flush().await?;
    Ok(event.to_json())
}

async fn mix(engine: &StandaloneEngine, request: &Value) -> Result<Value> {
    let room = optional(request, "room")?.ok_or_else(|| anyhow!("Choose a room."))?;
    let selected = zone(engine, room).await?;
    ensure!(
        matches!(
            support(ZoneTarget::classify(room), Capability::Search),
            Support::Supported
        ),
        "Choose a room that supports music search."
    );
    let current = (selected.state != PlaybackState::Stopped)
        .then(|| recording_of(&selected))
        .flatten();
    let state = engine.state();
    let program = {
        let evidence = engine
            .memory
            .merged(Some(room), aggregator_events(state, Some(room)));
        Program::new(current.as_ref(), evidence.iter().map(Arc::as_ref))
    };
    let terms = program.mix_terms(optional(request, "query")?.unwrap_or_default())?;
    let mut searches = Vec::new();
    let mut failure = None;
    let mut succeeded = false;
    let mut fresh = 0;
    // One failing term never sinks a mix the other terms can still fill.
    for term in terms {
        match super::search(state, room, term).await {
            Ok(Value::Array(rows)) => {
                succeeded = true;
                fresh += rows.len();
                if !rows.is_empty() {
                    searches.push(rows);
                }
                // An uncapped mix may evict its own refs. Prune in registry-sized
                // batches to avoid holding an unbounded catalog snapshot.
                if fresh >= DEFAULT_CAPACITY {
                    retain_live(&state.mcp_refs, room, &mut searches).await;
                    fresh = 0;
                }
            }
            Ok(_) => {}
            Err(error) => failure = failure.or(Some(error)),
        }
    }
    if !succeeded {
        if let Some(error) = failure {
            return Err(error);
        }
    }
    zone(engine, room).await?;
    retain_live(&state.mcp_refs, room, &mut searches).await;
    let candidates = program.candidates(searches);
    ensure!(
        !candidates.is_empty(),
        "No new tracks for this mix. Try another artist."
    );
    Ok(Value::Array(program.sequence(candidates)))
}

/// Only current playable references may participate in deduplication and ranking.
async fn retain_live(refs: &RefTable, room: &str, searches: &mut Vec<Vec<Value>>) {
    for rows in searches.iter_mut() {
        let mut live = 0;
        for index in 0..rows.len() {
            let row = &rows[index];
            let token = row["id"]
                .as_str()
                .and_then(|id| id.strip_prefix(room))
                .and_then(|id| id.strip_prefix('|'));
            if let Some(token) = token {
                if program::playable(row) && refs.resolve(token).await.is_some() {
                    rows.swap(live, index);
                    live += 1;
                }
            }
        }
        rows.truncate(live);
    }
    searches.retain(|rows| !rows.is_empty());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        bus::{BusEvent, NowPlaying, TrackMetadata},
        standalone::StandaloneConfig,
    };
    use serde_json::json;
    use tokio::time::{sleep, timeout};

    fn zone(state: PlaybackState, title: &str, seek: f64) -> Zone {
        Zone {
            zone_id: "lms:desk".into(),
            zone_name: "Desk".into(),
            state,
            volume_control: None,
            now_playing: Some(NowPlaying {
                title: title.into(),
                artist: "Player".into(),
                album: "Record".into(),
                image_key: None,
                seek_position: Some(seek),
                duration: Some(200.0),
                metadata: Some(TrackMetadata {
                    format: None,
                    sample_rate: None,
                    bit_depth: None,
                    bitrate: None,
                    genre: Some("Jazz".into()),
                    composer: None,
                    track_number: None,
                    disc_number: None,
                }),
                repeat_mode: None,
                shuffle: None,
            }),
            source: "lms".into(),
            is_controllable: true,
            is_seekable: true,
            last_updated: 0,
            is_play_allowed: true,
            is_pause_allowed: true,
            is_next_allowed: true,
            is_previous_allowed: true,
        }
    }

    async fn engine_with(memory: Memory, zone: Zone) -> StandaloneEngine {
        let mut engine = StandaloneEngine::start(StandaloneConfig::default())
            .await
            .unwrap();
        engine.memory = memory;
        let id = zone.zone_id.clone();
        engine
            .state()
            .bus
            .publish(BusEvent::ZoneDiscovered { zone });
        timeout(Duration::from_secs(2), async {
            while engine.state().aggregator.get_zone(&id).await.is_none() {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the aggregator projected the zone");
        engine
    }

    fn tick(mono: f64) -> Tick {
        Tick {
            mono,
            wall: mono,
            unix: unix_now() + mono as i64,
        }
    }

    #[tokio::test]
    async fn votes_and_listening_survive_a_restart_and_clear_everywhere() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.json");
        let playing = zone(PlaybackState::Playing, "Song", 10.0);
        let engine = engine_with(Memory::open(path.clone()), playing.clone()).await;
        let memory = engine.memory.clone();
        memory.observe_zones(&[playing.clone()], tick(0.0));
        memory.observe_zones(&[zone(PlaybackState::Playing, "Song", 40.0)], tick(30.0));

        // A vote for a song that is no longer playing must not land on the current one.
        let stale = dispatch(
            &engine,
            json!({"op":"feedback","room":"lms:desk","feedback":"like",
            "track":{"title":"Other","artist":"Player","album":"Record"}}),
        )
        .await;
        assert!(stale.unwrap_err().to_string().contains("no longer playing"));
        let liked = dispatch(
            &engine,
            json!({"op":"feedback","room":"lms:desk","feedback":"like",
            "track":{"title":"song","artist":"PLAYER","album":"Record"}}),
        )
        .await
        .unwrap();
        assert_eq!(liked["feedback"], "like");
        assert!(path.exists(), "a vote is saved at once");
        drop(engine);
        drop(memory);

        let again = engine_with(Memory::open(path.clone()), playing).await;
        let rows = dispatch(
            &again,
            json!({"op":"journal","room":"lms:desk","genre":"jazz","from":"00:00","to":"24:00"}),
        )
        .await
        .unwrap();
        let rows = rows.as_array().unwrap();
        // The engine's own record of this session is merged, not duplicated, with the journal.
        let plays: Vec<_> = rows.iter().filter(|r| r["feedback"].is_null()).collect();
        let votes: Vec<_> = rows.iter().filter(|r| r["feedback"] == "like").collect();
        assert_eq!((plays.len(), votes.len()), (1, 1), "{rows:?}");
        assert_eq!(plays[0]["observedSeconds"], 30);
        assert_eq!(votes[0]["observedSeconds"], 0);
        assert!(rows.iter().all(|r| r["startedAt"].is_i64()));

        let events = events(&again, "lms:desk").await.unwrap();
        assert!(events.iter().any(|e| e["source"] == "local"));

        // Clear undoes one vote; the journal itself can then be erased from the device.
        let cleared = dispatch(
            &again,
            json!({"op":"feedback","room":"lms:desk","feedback":"clear",
            "track":{"title":"Song","artist":"Player","album":"Record"}}),
        )
        .await
        .unwrap();
        assert!(cleared["feedback"].is_null());
        let rows = dispatch(&again, json!({"op":"journal","room":"lms:desk"}))
            .await
            .unwrap();
        assert!(rows
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["feedback"].is_null()));
        dispatch(&again, json!({"op":"clearJournal"}))
            .await
            .unwrap();
        let reread = store::Store::new(path).load();
        assert!(reread.is_empty());
        let rows = dispatch(&again, json!({"op":"journal"})).await.unwrap();
        assert_eq!(rows, json!([]));
    }

    #[test]
    fn a_clear_hides_preexisting_player_observations_but_not_new_listens() {
        let memory = Memory::default();
        memory.clear();
        let at = memory.inner.state().cleared_at.unwrap();
        let room = "lms:desk";
        let event = |title, started_at, source| Event {
            room: room.into(),
            started_at,
            recording: Recording::new(title, "Player", None, None).unwrap(),
            feedback: None,
            observed: if source == Source::PastQueue { 0 } else { 60 },
            source,
        };
        let snapshots = HashMap::from([(
            room.to_owned(),
            vec![
                event("Played before clear", Some(at - 1), Source::Aggregator),
                event("Playing at clear", Some(at), Source::Aggregator),
                event("Played after clear", Some(at + 1), Source::Aggregator),
                event("Queued but not played", None, Source::PastQueue),
            ],
        )]);
        let rows = event_rows(memory.merged(Some(room), snapshots));
        let titles: Vec<_> = rows
            .iter()
            .map(|row| row["title"].as_str().unwrap())
            .collect();
        assert_eq!(titles, ["Played after clear", "Queued but not played"]);
    }

    #[test]
    fn same_second_rows_are_ordered_by_visible_evidence_not_input_order() {
        let row = |observed| {
            Arc::new(Event {
                room: "lms:desk".into(),
                started_at: Some(1_800_000_000),
                recording: Recording::new("Song", "Player", Some("Record"), None).unwrap(),
                feedback: None,
                observed,
                source: Source::Local,
            })
        };
        let expected = event_rows(vec![row(20), row(10)]);
        assert_eq!(expected[0]["observedSeconds"], 20);
        assert_eq!(event_rows(vec![row(10), row(20)]), expected);
    }

    #[tokio::test]
    async fn explicitly_clearing_an_unreadable_journal_erases_it_and_allows_new_votes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(store::FILE);
        let unreadable = br#"{"version":99,"events":[{"title":"private"}]}"#;
        std::fs::write(&path, unreadable).unwrap();
        let engine = engine_with(
            Memory::open(path.clone()),
            zone(PlaybackState::Playing, "Song", 10.0),
        )
        .await;
        let vote = json!({"op":"feedback","room":"lms:desk","feedback":"like",
            "track":{"title":"Song","artist":"Player","album":"Record"}});
        assert!(dispatch(&engine, vote.clone()).await.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), unreadable);
        dispatch(&engine, json!({"op":"clearJournal"}))
            .await
            .unwrap();
        assert!(store::Store::new(path.clone()).load().is_empty());
        assert_eq!(dispatch(&engine, vote).await.unwrap()["feedback"], "like");
        assert_eq!(store::Store::new(path).load()[0].recording.title, "Song");
    }

    #[tokio::test]
    async fn invalid_filters_and_feedback_for_vanished_rooms_are_refused() {
        let playing = zone(PlaybackState::Playing, "Song", 10.0);
        let engine = engine_with(Memory::default(), playing).await;
        for bad in [
            json!({"op":"journal","date":"2027-13-40"}),
            json!({"op":"journal","date":"2027-2-04"}),
            json!({"op":"journal","from":"25:00"}),
            json!({"op":"journal","from":"24:00"}),
            json!({"op":"journal","weekday":"someday"}),
            json!({"op":"journal","artist":3}),
            json!({"op":"nonsense"}),
        ] {
            assert!(dispatch(&engine, bad).await.is_err());
        }
        let none = dispatch(
            &engine,
            json!({"op":"journal","room":"lms:desk","artist":"nobody"}),
        )
        .await
        .unwrap();
        assert_eq!(none, json!([]));
        // A vote for a vanished room is refused rather than stored.
        let gone = dispatch(
            &engine,
            json!({"op":"feedback","room":"lms:elsewhere","feedback":"skip",
            "track":{"title":"Song","artist":"Player"}}),
        )
        .await;
        assert!(gone.is_err());
    }

    #[tokio::test]
    async fn failed_replacement_can_be_retried_without_losing_the_unsaved_vote() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(store::FILE);
        let memory = Memory::open(path.clone());
        let track = Recording::new("Saved", "Player", None, None).unwrap();
        memory.with_journal(|journal| journal.rate("lms:desk", &track, Feedback::Like, unix_now()));
        std::fs::create_dir(&path).unwrap();
        assert!(memory.flush().await.is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        std::fs::remove_dir(&path).unwrap();
        memory.flush().await.unwrap();
        assert_eq!(
            store::Store::new(path).load()[0].feedback,
            Some(Feedback::Like)
        );
    }

    #[tokio::test]
    async fn mix_uses_the_live_ref_of_a_song_even_if_an_earlier_search_evicted_its_ref() {
        use crate::mcp::refs::RefTarget;
        let refs = RefTable::with_capacity_and_ttl(1, Duration::from_secs(60));
        let target = RefTarget::MusicAssistant {
            uri: "library://track/1".into(),
            title: "Song".into(),
        };
        let older = refs.mint(target.clone()).await;
        let newer = refs.mint(target).await;
        let row = |room, token| {
            json!({
                "id": format!("{room}|{token}"), "title": "Song", "artist": "Player", "kind": "track"
            })
        };
        let live = row("ma:desk", newer.clone());
        let mut searches = vec![
            vec![row("ma:desk", older)],
            vec![row("ma:elsewhere", newer), live.clone()],
        ];
        retain_live(&refs, "ma:desk", &mut searches).await;
        assert_eq!(Program::new(None, &[]).candidates(searches), [live]);
    }

    #[tokio::test]
    async fn mix_needs_a_searchable_room_and_never_invents_a_seed() {
        let stopped = Zone {
            now_playing: None,
            ..zone(PlaybackState::Stopped, "x", 0.0)
        };
        let engine = engine_with(Memory::default(), stopped).await;
        let error = dispatch(&engine, json!({"op":"mix","room":"lms:desk"}))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("artist or a song"), "{error}");
        let error = dispatch(
            &engine,
            json!({"op":"mix","room":"lms:desk","query":"lms:42; https://x"}),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("Enter an artist"), "{error}");
    }
}
