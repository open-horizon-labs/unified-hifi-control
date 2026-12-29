//! Native playback for an already authorized, serialized session. Only the
//! Transport's current membership is authoritative: old Zones and Endpoints can
//! remain loaded after regrouping. Never fall back to display names or retry a write.
use super::{Graph, Handle, Method, Object, Reader, Schema, Session, Writer};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::{borrow::Cow, collections::HashSet};

mod devices;
mod dispatch;
mod lyrics;
mod play;
mod queue;
mod status;

pub use devices::{Output, OutputCommand};
pub(crate) use dispatch::{QueueDispatch, QueueOutcomeUnknown};
pub use play::{Media, PlayMode};
pub use queue::{Placement, QueueEdit, QueueGuard};
#[cfg(feature = "standalone")]
pub(crate) use status::matches_native;

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Zones,
    Zone {
        zone_id: String,
    },
    NowPlaying {
        zone_id: String,
    },
    Outputs,
    Output {
        output: Output,
    },
    Control {
        zone_id: String,
        command: Command,
    },
    PauseAll,
    ControlOutput {
        output: Output,
        command: OutputCommand,
    },
    MuteAll {
        muted: bool,
    },
    /// The first output supplies the zone whose queue survives.
    Link {
        outputs: Vec<Output>,
    },
    Unlink {
        outputs: Vec<Output>,
    },
    Transfer {
        from_zone_id: String,
        to_zone_id: String,
    },
    /// Offset zero is the current item. The revision covers the whole queue.
    Queue {
        zone_id: String,
        offset: u32,
        limit: u32,
    },
    /// Resolve the current movement and apply the mark in one serialized session.
    #[cfg(feature = "standalone")]
    CurrentFavorite {
        zone_id: String,
        profile_id: String,
        expected: Box<crate::bus::NowPlaying>,
        enabled: Option<bool>,
    },
    /// Private read for the embedded DJ. Not exposed by music actions.
    #[cfg(feature = "standalone")]
    PastQueue {
        zone_id: String,
    },
    EditQueue {
        zone_id: String,
        guard: QueueGuard,
        edit: QueueEdit,
    },
    Play {
        zone_id: String,
        profile_id: String,
        media: Media,
        mode: PlayMode,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Repeat {
    Disabled = 0,
    All = 1,
    One = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Play,
    Pause,
    PlayPause,
    Stop,
    Next,
    Previous,
    Seek { seconds: u32 },
    Shuffle(bool),
    Repeat(Repeat),
    AutoRadio(bool),
}

impl Action {
    pub(super) fn is_write(&self) -> bool {
        #[cfg(feature = "standalone")]
        if matches!(self, Self::PastQueue { .. }) {
            return false;
        }
        #[cfg(feature = "standalone")]
        if let Self::CurrentFavorite { enabled, .. } = self {
            return enabled.is_some();
        }
        !matches!(
            self,
            Self::Zones
                | Self::Zone { .. }
                | Self::NowPlaying { .. }
                | Self::Outputs
                | Self::Output { .. }
                | Self::Queue { .. }
        )
    }

    pub(super) async fn execute(&self, s: &mut Session) -> Result<Value> {
        // Consume pending membership/position changes before choosing a target.
        s.settle(25).await?;
        match self {
            Self::Zones => status::zones(s),
            Self::Zone { zone_id } => status::zone(s, zone(s, zone_id)?),
            Self::NowPlaying { zone_id } => lyrics::now_playing(s, zone_id).await,
            #[cfg(feature = "standalone")]
            Self::CurrentFavorite {
                zone_id,
                profile_id,
                expected,
                enabled,
            } => {
                let z = zone(s, zone_id)?;
                let current = lyrics::current(&s.graph, z)
                    .context("Roon didn’t identify the current track.")?;
                ensure!(
                    matches_native(expected, &status::now_playing(&s.graph, z)?),
                    "The track changed. Check what’s playing and try again."
                );
                super::personal::current_favorite(s, profile_id, current.track, *enabled).await
            }
            Self::Outputs => status::outputs(s),
            Self::Output { output } => status::output(&s.graph, output.get(s)?),
            Self::Control { zone_id, command } => control(s, zone_id, *command).await,
            Self::PauseAll => pause_all(s).await,
            Self::ControlOutput { output, command } => devices::control(s, output, command).await,
            Self::MuteAll { muted } => devices::mute_all(s, *muted).await,
            Self::Link { outputs } => devices::group(s, outputs, true).await,
            Self::Unlink { outputs } => devices::group(s, outputs, false).await,
            Self::Transfer {
                from_zone_id,
                to_zone_id,
            } => devices::transfer(s, from_zone_id, to_zone_id).await,
            Self::Queue {
                zone_id,
                offset,
                limit,
            } => queue::read(s, zone_id, *offset, *limit).await,
            #[cfg(feature = "standalone")]
            Self::PastQueue { zone_id } => queue::past(s, zone_id).await,
            Self::EditQueue {
                zone_id,
                guard,
                edit,
            } => queue::edit(s, zone_id, guard, edit).await,
            Self::Play {
                zone_id,
                profile_id,
                media,
                mode,
            } => play::start(s, zone_id, profile_id, *media, *mode).await,
        }
    }
}

fn object<'a>(g: &'a Graph, oid: u64, kind: &str) -> Result<&'a Object> {
    g.get(oid)
        .filter(|o| o.loaded && o.kind == kind)
        .with_context(|| format!("missing or unloaded {kind}"))
}

fn reference(value: &Value) -> Result<u64> {
    value
        .get("$ref")
        .and_then(Value::as_u64)
        .filter(|n| *n > 1)
        .context("expected a native object reference")
}

type Fields = Map<String, Value>;

pub(super) fn fields<'a>(g: &'a Graph, v: &'a Value) -> Result<&'a Fields> {
    if v.get("$ref").is_some() {
        return Ok(&g
            .get(reference(v)?)
            .filter(|o| o.loaded)
            .context("referenced object not loaded")?
            .fields);
    }
    v.as_object()
        .filter(|o| o.contains_key("$type") || o.contains_key("$items"))
        .context("expected a native object")
}

fn field<'a>(f: &'a Fields, name: &str) -> &'a Value {
    f.get(name).unwrap_or(&Value::Null)
}

// DataList (inline or referenced), ordinary array, or LengthPrefixed list.
// Partial lists must never be used to infer membership or a missing control.
pub(super) fn items<'a>(g: &'a Graph, v: &'a Value, codec: u8) -> Result<Cow<'a, [Value]>> {
    match v {
        Value::Null => Ok(Cow::Borrowed(&[])),
        Value::Array(a) => Ok(Cow::Borrowed(a)),
        Value::String(encoded) => {
            let bytes = hex::decode(encoded)?;
            let mut r = Reader::new(&bytes);
            let count = usize::try_from(r.int()?)?;
            ensure!(
                count <= r.remaining() && count <= 65_536,
                "invalid native list length"
            );
            let a = (0..count)
                .map(|_| g.read_value(&mut r, codec))
                .collect::<Result<Vec<_>>>()?;
            ensure!(r.remaining() == 0, "trailing native list data");
            Ok(Cow::Owned(a))
        }
        _ => {
            let list = fields(g, v)?;
            let a = field(list, "$items")
                .as_array()
                .context("missing native list")?;
            ensure!(
                field(list, "$count").as_u64() == Some(a.len() as u64),
                "partial native list"
            );
            Ok(Cow::Borrowed(a))
        }
    }
}

fn members<'a>(g: &'a Graph, v: &Value, kind: &str) -> Result<Vec<&'a Object>> {
    let list = items(g, v, 23)?;
    let mut seen = HashSet::with_capacity(list.len());
    list.iter()
        .map(|v| {
            let oid = reference(v)?;
            ensure!(seen.insert(oid), "duplicate {kind} reference");
            object(g, oid, kind)
        })
        .collect()
}

fn listed<'a>(s: &'a Session, name: &str, kind: &str) -> Result<Vec<&'a Object>> {
    let t = object(&s.graph, s.root("Transport")?, "Transport")?;
    ensure!(!t.field(name).is_null(), "Transport has no {name} list");
    members(&s.graph, t.field(name), kind)
}

fn zone<'a>(s: &'a Session, id: &str) -> Result<&'a Object> {
    let oid = s.zone(id)?;
    let id = id.strip_prefix("roon:").unwrap_or(id);
    let zones = listed(s, "Zones", "Zone")?;
    let mut matching = zones.into_iter().filter(|z| {
        z.field("ZoneId")
            .as_str()
            .is_some_and(|v| v.eq_ignore_ascii_case(id))
    });
    let z = matching.next().context("zone no longer listed")?;
    ensure!(
        z.oid == oid && matching.next().is_none(),
        "stale or ambiguous zone"
    );
    Ok(z)
}

fn flag(o: &Object, name: &str) -> bool {
    o.field(name).as_bool() == Some(true)
}

// Whole native pushes omit zero-valued members (including Playing and Disabled).
fn number(o: &Object, name: &str) -> i64 {
    o.field(name).as_i64().unwrap_or_default()
}

fn can_pause(z: &Object) -> bool {
    flag(z, "IsPauseAllowed") || (number(z, "Mode") == 1 && matches!(number(z, "State"), 0 | 1))
}

/// Never retry. A positive callback is only acceptance; a fire-and-forget
/// method has no such acknowledgement. Only observed state confirms either.
async fn observe(
    s: &mut Session,
    answered: bool,
    shown: impl Fn(&Session) -> bool,
) -> Result<Value> {
    for ms in [50, 150, 300, 500, 1000, 1000] {
        s.settle(ms).await?;
        if shown(s) {
            return Ok(json!({"status":"confirmed"}));
        }
    }
    Ok(json!({"status": if answered {"accepted"} else {"submitted"}}))
}

async fn control(s: &mut Session, id: &str, command: Command) -> Result<Value> {
    let z = zone(s, id)?;
    let oid = z.oid;
    let before = number(z, "State");
    let current = z.reference("NowPlaying");
    let position = z.field("SeekPosition").as_f64();
    let allowed = match command {
        Command::Next => flag(z, "IsNextAllowed"),
        Command::Previous => flag(z, "IsPreviousAllowed"),
        Command::Play => flag(z, "IsPlayAllowed"),
        Command::Pause => can_pause(z),
        Command::PlayPause if matches!(before, 0 | 1) => can_pause(z),
        Command::PlayPause => flag(z, "IsPlayAllowed"),
        _ => true,
    };
    ensure!(allowed, "zone does not allow that control");
    let mut w = Writer::new();
    let method = match command {
        Command::Play => Method::ZonePlay,
        Command::Pause => Method::ZonePause,
        Command::PlayPause => Method::ZonePlayPause,
        Command::Stop => Method::ZoneStop,
        Command::Next => Method::ZoneNext,
        Command::Previous => Method::ZonePrevious,
        Command::Seek { seconds } => {
            ensure!(flag(z, "IsSeekAllowed"), "zone does not allow seeking");
            let length = status::current_length(&s.graph, z)?;
            ensure!(
                length > 0.0 && f64::from(seconds) <= length,
                "seek outside current track"
            );
            w.int(i32::try_from(seconds)?);
            Method::ZoneSeek
        }
        Command::Shuffle(on) => {
            w.bool(on);
            Method::ZoneShuffle
        }
        Command::Repeat(mode) => {
            w.int(mode as i32);
            Method::ZoneLoop
        }
        Command::AutoRadio(on) => {
            w.bool(on);
            Method::ZoneRadio
        }
    };
    let answered = matches!(command, Command::Seek { .. });
    if answered {
        s.call(oid, method, w.finish()).await?;
    } else {
        s.send(oid, method, w.finish()).await?;
    }
    observe(s, answered, |s| {
        let Ok(z) = zone(s, id) else {
            return false;
        };
        if z.oid != oid {
            return false;
        }
        let state = number(z, "State");
        let changed = z
            .reference("NowPlaying")
            .is_some_and(|item| Some(item) != current);
        let seek = z.field("SeekPosition").as_f64();
        match command {
            Command::Play => matches!(state, 0 | 1),
            Command::Pause => state == 2,
            Command::PlayPause => state != before,
            Command::Stop => matches!(state, 2 | 3),
            Command::Next => changed,
            Command::Previous => changed || seek.zip(position).is_some_and(|(now, was)| now < was),
            Command::Seek { seconds } => {
                z.reference("NowPlaying") == current
                    && seek.is_some_and(|now| (now - f64::from(seconds)).abs() <= 3.0)
            }
            Command::Shuffle(on) => flag(z, "Shuffle") == on,
            Command::Repeat(mode) => number(z, "Loop") == mode as i64,
            Command::AutoRadio(on) => flag(z, "AutoSwim") == on,
        }
    })
    .await
}

async fn pause_all(s: &mut Session) -> Result<Value> {
    let playing: Vec<_> = listed(s, "Zones", "Zone")?
        .into_iter()
        .filter(|z| matches!(number(z, "State"), 0 | 1) && can_pause(z))
        .map(|z| z.oid)
        .collect();
    ensure!(!playing.is_empty(), "no active zones can be paused");
    let transport = s.root("Transport")?;
    s.send(transport, Method::PauseZones, vec![]).await?;
    observe(s, false, |s| {
        listed(s, "Zones", "Zone").is_ok_and(|zones| {
            playing.iter().all(|oid| {
                zones
                    .iter()
                    .any(|z| z.oid == *oid && matches!(number(z, "State"), 2 | 3))
            })
        })
    })
    .await
}
