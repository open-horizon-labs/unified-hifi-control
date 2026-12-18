//! The deterministic standalone DJ shared by every host (Linux, iPhone, Android).
//!
//! One `cue` request programs one room. Only one turn may program at a time: a newer cue
//! or `end` cancels the running turn and waits only for a write already handed to the
//! player, so nothing reaches the player after `end` replies. Every write is re-read
//! first, sent once and proven against the room (see `lineup`). The DJ never uses a
//! model: Roon rooms draw from the library, other players from listening-memory mixes.
use crate::standalone::StandaloneEngine;
use anyhow::{ensure, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use std::future::Future;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Mutex, MutexGuard, PoisonError,
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

mod director;
mod lineup;
mod model;
mod selection;
mod taste;
#[cfg(test)]
mod tests;
pub(crate) mod text;

use lineup::{Lineup, Player};
use model::{DiscoveryPage, Event, QueuePage, Room, Track};
use selection::Brief;
use taste::Taste;

/// How long a dispatched write may take to show up, and how often to look.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Timing {
    pub confirm: Duration,
    pub poll: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            confirm: Duration::from_secs(6),
            poll: Duration::from_millis(250),
        }
    }
}

#[derive(Clone, Debug)]
enum Source {
    /// Random rows from the whole Roon library, one per transition.
    Library,
    /// A literal request, searched again for every refill.
    Mix(String),
    /// Use the current taste profile, or let listening memory supply the seeds.
    TasteMix,
}

/// The programme for one room. Only a lease (the last observed lineup) authorizes refills.
#[derive(Clone, Debug)]
struct Set {
    room: String,
    source: Source,
    brief: Brief,
    taste: Taste,
    lease: Option<Lineup>,
    played: Vec<Track>,
}

/// An "after this track" request that would land behind someone else's next track.
#[derive(Clone, Debug)]
struct Pending {
    room: String,
    snapshot: Lineup,
    tracks: Vec<Track>,
    prompt: String,
}

#[derive(Default)]
struct State {
    revision: u64,
    /// Highest host sequence of a cue that took control.
    sequence: u64,
    token: CancellationToken,
    busy: bool,
    // One outstanding model request per engine. Passive observations don't supersede it.
    guard: u64,
    snapshot: Option<Lineup>,
    set: Option<Set>,
    pending: Option<Pending>,
}

pub(crate) struct Performance {
    state: Mutex<State>,
    /// True while a write is with the player.
    writing: watch::Sender<bool>,
    timing: Timing,
    seed: AtomicU64,
}

impl Default for Performance {
    fn default() -> Self {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0x9E37_79B9, |d| d.as_nanos() as u64);
        Self::with(Timing::default(), seed)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Action {
    Snapshot,
    Surprise,
    Similar,
    Reject,
    Preview,
    Play,
    Append,
    AfterCurrent,
    Accept,
    End,
    Observe,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Cue {
    #[serde(default)]
    op: Option<String>,
    #[serde(default)]
    room: Option<String>,
    action: Action,
    #[serde(default)]
    tracks: Option<Vec<Track>>,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    profile: Option<String>,
    /// Host issue order. A cue older than one that already took control is ignored.
    #[serde(default)]
    sequence: Option<u64>,
    /// Opaque, single-use handle to the lineup before asynchronous model work.
    guard: Option<u64>,
    required_artist: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Step {
    stage: String,
    detail: String,
}

#[derive(Debug)]
pub(crate) struct Interrupted;

impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("A newer request took over.")
    }
}

impl std::error::Error for Interrupted {}

fn interrupted(error: &anyhow::Error) -> bool {
    error.is::<Interrupted>()
}

/// Only a fully confirmed write can be presented as routine feedback. A partial
/// write can return tracks too; never infer success from them or parse `notice`.
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
enum Receipt {
    Playing,
    Queued,
    Finished,
}

#[derive(Default)]
struct Outcome {
    notice: String,
    tracks: Option<Vec<Track>>,
    receipt: Option<Receipt>,
}

impl Outcome {
    fn notice(text: impl Into<String>) -> Self {
        Self {
            notice: text.into(),
            ..Self::default()
        }
    }
}

/// One cue's authority: its revision, its cancellation and its trace.
pub(crate) struct Turn<'a> {
    perf: &'a Performance,
    revision: u64,
    token: CancellationToken,
    /// Preview turns read only; they can never be admitted to write or commit.
    writes: bool,
    expected: Option<Lineup>,
    trace: Mutex<Vec<Step>>,
    now: f64,
}

/// Holds the write gate open until the player returns from one dispatched write.
pub(crate) struct Admitted<'a>(&'a watch::Sender<bool>);

impl Drop for Admitted<'_> {
    fn drop(&mut self) {
        self.0.send_replace(false);
    }
}

impl Turn<'_> {
    pub fn record(&self, stage: impl Into<String>, detail: impl Into<String>) {
        if self.token.is_cancelled() {
            return;
        }
        self.trace
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Step {
                stage: stage.into(),
                detail: detail.into(),
            });
    }

    pub fn check(&self) -> Result<()> {
        if self.token.is_cancelled() {
            return Err(Interrupted.into());
        }
        Ok(())
    }

    /// Run a read until it finishes or the turn is cancelled. Never wrap a write.
    pub async fn guard<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
        tokio::select! {
            biased;
            () = self.token.cancelled() => Err(Interrupted.into()),
            result = work => result,
        }
    }

    pub async fn pause(&self, duration: Duration) -> Result<()> {
        self.guard(async {
            tokio::time::sleep(duration).await;
            Ok(())
        })
        .await
    }

    pub fn timing(&self) -> Timing {
        self.perf.timing
    }

    pub fn random(&self, len: usize) -> usize {
        (self.perf.random() % len.max(1) as u64) as usize
    }

    fn current(&self, state: &State) -> Result<()> {
        if !self.writes || state.revision != self.revision || self.token.is_cancelled() {
            return Err(Interrupted.into());
        }
        Ok(())
    }

    /// Admission and the revision check share one lock with every takeover, so a write
    /// either starts before `end` (which then waits for it) or never starts.
    pub fn admit(&self) -> Result<Admitted<'_>> {
        let state = self.perf.lock();
        self.current(&state)?;
        self.perf.writing.send_replace(true);
        drop(state);
        Ok(Admitted(&self.perf.writing))
    }

    fn commit<R>(&self, change: impl FnOnce(&mut State) -> R) -> Result<R> {
        let mut state = self.perf.lock();
        self.current(&state)?;
        Ok(change(&mut state))
    }

    fn steps(&self) -> Vec<Step> {
        self.trace
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

fn xorshift(mut x: u64) -> u64 {
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    x
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

struct Takeover<'a> {
    turn: Turn<'a>,
    previous: Option<Set>,
    pending: Option<Pending>,
    was_busy: bool,
}

impl Performance {
    fn with(timing: Timing, seed: u64) -> Self {
        Self {
            state: Mutex::new(State::default()),
            writing: watch::channel(false).0,
            timing,
            seed: AtomicU64::new(seed | 1),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn random(&self) -> u64 {
        let previous = self
            .seed
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |x| Some(xorshift(x)))
            .unwrap_or_else(|x| x);
        xorshift(previous)
    }

    fn turn(&self, revision: u64, token: CancellationToken, writes: bool, now: f64) -> Turn<'_> {
        Turn {
            perf: self,
            revision,
            token,
            writes,
            expected: None,
            trace: Mutex::new(Vec::new()),
            now,
        }
    }

    /// Cancel whatever is running and take control. None if a newer cue already has it.
    fn takeover(&self, cue: &Cue, now: f64) -> Option<Takeover<'_>> {
        let mut state = self.lock();
        if cue
            .guard
            .is_some_and(|id| state.guard != id || state.snapshot.is_none())
        {
            return None;
        }
        if let Some(sequence) = cue.sequence {
            if sequence < state.sequence {
                return None;
            }
            state.sequence = sequence;
        }
        state.revision += 1;
        state.token.cancel();
        state.token = CancellationToken::new();
        let was_busy = state.busy;
        state.busy = cue.action != Action::End;
        let previous = state.set.take();
        let pending = state.pending.take();
        let mut turn = self.turn(state.revision, state.token.clone(), true, now);
        state.guard += 1;
        turn.expected = state.snapshot.take().filter(|_| cue.guard.is_some());
        Some(Takeover {
            turn,
            previous,
            pending,
            was_busy,
        })
    }

    /// A passive transition check runs only when nothing else holds the room.
    fn observing(&self, room: &str, sequence: Option<u64>, now: f64) -> Option<(Turn<'_>, Set)> {
        let mut state = self.lock();
        if sequence.is_some_and(|s| s < state.sequence) || state.busy || state.pending.is_some() {
            return None;
        }
        let set = state
            .set
            .as_ref()
            .filter(|set| set.room == room && set.lease.is_some())?
            .clone();
        state.revision += 1;
        state.token.cancel();
        state.token = CancellationToken::new();
        state.busy = true;
        Some((
            self.turn(state.revision, state.token.clone(), true, now),
            set,
        ))
    }

    fn finish(&self, turn: &Turn<'_>, failed: bool) {
        let mut state = self.lock();
        if state.revision == turn.revision {
            // Revoke a failed lease before making the room available to an observer.
            if failed {
                if let Some(set) = &mut state.set {
                    set.lease = None;
                }
            }
            state.busy = false;
        }
    }

    /// Wait for a write that a cancelled turn already handed to the player.
    async fn idle(&self) {
        let mut writes = self.writing.subscribe();
        drop(writes.wait_for(|writing| !*writing).await);
    }

    pub(crate) async fn cue<P: Player>(&self, player: &P, request: Value) -> Result<Value> {
        let cue: Cue = serde_json::from_value(request)?;
        if let Some(op) = cue.op.as_deref() {
            ensure!(op == "cue", "Unknown DJ operation “{op}”.");
        }
        let room = cue.room.as_deref().unwrap_or_default().trim().to_owned();
        ensure!(
            !room.is_empty() || cue.action == Action::End,
            "Choose a room first."
        );
        let now = unix_now();
        match cue.action {
            Action::Snapshot => {
                // Reserve before awaiting the player so an older read can never
                // overwrite a newer snapshot, or restore one revoked by End.
                let guard = {
                    let mut state = self.lock();
                    state.guard += 1;
                    state.snapshot = None;
                    state.guard
                };
                let turn = self.turn(0, CancellationToken::new(), false, now);
                let snapshot = lineup::read(&turn, player, &room, None).await?;
                ensure!(
                    !snapshot.room.can_read_queue || snapshot.upcoming.is_some(),
                    "I couldn’t check the queue. Refresh the room and try again."
                );
                let mut state = self.lock();
                ensure!(state.guard == guard, Interrupted);
                state.snapshot = Some(snapshot);
                Ok(json!({"guard":guard}))
            }
            Action::Preview => {
                let turn = self.turn(0, CancellationToken::new(), false, now);
                let result = turn.preview(player, &room, &cue).await;
                Ok(self.reply(&room, &turn, result))
            }
            Action::Observe => {
                let Some((turn, set)) = self.observing(&room, cue.sequence, now) else {
                    let turn = self.turn(0, CancellationToken::new(), false, now);
                    return Ok(self.reply(&room, &turn, Ok(Outcome::default())));
                };
                let result = turn.observe(player, set, cue.profile).await;
                self.finish(&turn, result.is_err());
                Ok(self.reply(&room, &turn, result))
            }
            action => {
                let Some(claim) = self.takeover(&cue, now) else {
                    let turn = self.turn(0, CancellationToken::new(), false, now);
                    let mut reply = self.reply(&room, &turn, Ok(Outcome::default()));
                    reply["interrupted"] = true.into();
                    reply["stale"] = true.into();
                    return Ok(reply);
                };
                self.idle().await;
                let turn = &claim.turn;
                let result = match action {
                    Action::End => {
                        let ended =
                            claim.previous.is_some() || claim.pending.is_some() || claim.was_busy;
                        turn.record(
                            "Ended",
                            if ended {
                                "The DJ stopped."
                            } else {
                                "Nothing was running."
                            },
                        );
                        Ok(Outcome::notice(if ended {
                            "Ended the set. The queue stays as it is."
                        } else {
                            ""
                        }))
                    }
                    Action::Play | Action::Append | Action::AfterCurrent | Action::Accept => {
                        turn.direct(
                            player,
                            &room,
                            action,
                            cue.tracks.unwrap_or_default(),
                            claim.pending,
                        )
                        .await
                    }
                    _ => turn.programme(player, &room, cue, claim.previous).await,
                };
                self.finish(turn, result.is_err());
                Ok(self.reply(&room, turn, result))
            }
        }
    }

    fn reply(&self, room: &str, turn: &Turn<'_>, result: Result<Outcome>) -> Value {
        let stopped = turn.token.is_cancelled() || result.as_ref().err().is_some_and(interrupted);
        let outcome = match result {
            Ok(outcome) if !stopped => outcome,
            Ok(_) => Outcome::default(),
            Err(_) if stopped => Outcome::default(),
            Err(error) => {
                let message = error.to_string();
                turn.record("Stopped", message.clone());
                Outcome::notice(message)
            }
        };
        let state = self.lock();
        let lease = state
            .set
            .as_ref()
            .filter(|set| set.room == room)
            .and_then(|set| set.lease.as_ref());
        let mut body = json!({
            "room": room,
            "active": lease.is_some(),
            "notice": outcome.notice,
            "trace": turn.steps(),
            "revision": state.revision,
        });
        if let Some(next) = lease.and_then(Lineup::next) {
            body["next"] = json!(next);
        }
        if let Some(pending) = state.pending.as_ref().filter(|p| p.room == room) {
            body["confirmation"] = pending.prompt.clone().into();
        }
        drop(state);
        if let Some(receipt) = outcome.receipt {
            body["receipt"] = json!(receipt);
        }
        if let Some(tracks) = outcome.tracks {
            body["tracks"] = json!(tracks);
        }
        if stopped {
            body["interrupted"] = true.into();
        }
        body
    }
}

/// The real room: the same typed phone ops the iPhone uses, and listening memory.
struct EnginePlayer<'a>(&'a StandaloneEngine);

fn decode<T: DeserializeOwned>(value: Value) -> Result<T> {
    Ok(serde_json::from_value(value)?)
}

// Keep the full provider dispatch future out of each nested read, cancellation
// race and queue proof. Otherwise one debug search exhausts a Tokio worker stack.
impl Player for EnginePlayer<'_> {
    async fn rooms(&self) -> Result<Vec<Room>> {
        // The same projection as the `rooms` op, without making every confirmation
        // poll a listening-memory sample.
        let rooms = self.0.rooms().await.into_iter().map(super::room_view);
        decode(Value::Array(rooms.collect()))
    }

    async fn queue(&self, room: &str, offset: u64) -> Result<QueuePage> {
        let request = super::Request::Queue {
            room: room.into(),
            offset: u32::try_from(offset)?,
        };
        decode(Box::pin(super::dispatch(self.0, request)).await?)
    }

    async fn search(&self, room: &str, query: &str) -> Result<Vec<Track>> {
        let request = super::Request::Search {
            room: room.into(),
            query: query.into(),
        };
        decode(Box::pin(super::dispatch(self.0, request)).await?)
    }

    async fn discovery(&self, room: &str, offset: Option<u64>) -> Result<DiscoveryPage> {
        let request = super::Request::Discovery {
            room: room.into(),
            offset: offset.map(usize::try_from).transpose()?,
        };
        decode(Box::pin(super::dispatch(self.0, request)).await?)
    }

    async fn mix(&self, room: &str, query: &str) -> Result<Vec<Track>> {
        let mut request = json!({"op": "mix", "room": room});
        if !query.trim().is_empty() {
            request["query"] = query.into();
        }
        decode(Box::pin(super::memory::dispatch(self.0, request)).await?)
    }

    async fn events(&self, room: &str) -> Result<Vec<Event>> {
        decode(Value::Array(super::memory::events(self.0, room).await?))
    }

    async fn play(&self, room: &str, id: &str, enqueue: bool) -> Result<()> {
        let request = super::Request::Play {
            room: room.into(),
            id: id.into(),
            enqueue,
            expected: None,
        };
        Box::pin(super::dispatch(self.0, request)).await.map(drop)
    }
}

/// The iOS director reads its own lineup. Revalidate it on the Rust side of
/// the serial worker, where a command can have waited behind an earlier one.
#[derive(Deserialize)]
#[serde(transparent)]
pub struct ExpectedLineup(Box<Lineup>);

impl ExpectedLineup {
    pub(super) async fn check(self, engine: &StandaloneEngine, room: &str) -> Result<()> {
        let mut turn = engine
            .performance
            .turn(0, CancellationToken::new(), false, unix_now());
        turn.expected = Some(*self.0);
        turn.initial(&EnginePlayer(engine), room).await.map(drop)
    }
}

/// `{"op":"cue", ...}` for the host. Never call it from inside `super::dispatch`.
pub(crate) async fn dispatch(engine: &StandaloneEngine, request: Value) -> Result<Value> {
    engine.performance.cue(&EnginePlayer(engine), request).await
}
