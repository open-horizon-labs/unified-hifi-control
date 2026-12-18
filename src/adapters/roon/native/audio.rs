//! Native zone settings, signal path and MUSE. All targets come from this
//! connection's graph, never from a caller-supplied object number.
use super::{Graph, Handle, Method, Object, Reader, Session, Writer};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{json, Value};

mod dsp;
mod peq;
mod signal;

pub use dsp::DspSetting;
pub use peq::{BandChange, BandSetting};

const WAIT_MS: u64 = 3000;
const OBJECT: u8 = 23;

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    ZoneSettings {
        zone_id: String,
    },
    SetZone {
        zone_id: String,
        setting: ZoneSetting,
    },
    SignalPath {
        zone_id: String,
    },
    DeviceConfigs,
    Dsp {
        zone_id: String,
    },
    SetDsp {
        zone_id: String,
        item: Handle,
        setting: DspSetting,
    },
    Peq {
        zone_id: String,
        item: Handle,
    },
    PreviewPeq {
        zone_id: String,
        item: Handle,
        change: BandChange,
    },
    SetPeq {
        zone_id: String,
        item: Handle,
        change: BandChange,
        save: bool,
    },
}

impl Action {
    pub(super) fn is_write(&self) -> bool {
        matches!(
            self,
            Self::SetZone { .. } | Self::SetDsp { .. } | Self::SetPeq { .. }
        )
    }

    pub(super) async fn execute(&self, s: &mut Session) -> Result<Value> {
        match self {
            Self::ZoneSettings { zone_id } => Ok(settings(zone(s, zone_id)?)),
            Self::SetZone { zone_id, setting } => setting.apply(s, zone_id).await,
            Self::SignalPath { zone_id } => signal::read(s, zone(s, zone_id)?),
            Self::DeviceConfigs => dsp::devices(s).await,
            Self::Dsp { zone_id } => dsp::read(s, zone_id).await,
            Self::SetDsp {
                zone_id,
                item,
                setting,
            } => setting.apply(s, zone_id, *item).await,
            Self::Peq { zone_id, item } => peq::read(s, zone_id, *item).await,
            Self::PreviewPeq {
                zone_id,
                item,
                change,
            } => change.apply(s, zone_id, *item, None).await,
            Self::SetPeq {
                zone_id,
                item,
                change,
                save,
            } => change.apply(s, zone_id, *item, Some(*save)).await,
        }
    }
}

fn loaded(graph: &Graph, oid: u64) -> Option<&Object> {
    graph.get(oid).filter(|o| o.loaded)
}

fn follow<'a>(graph: &'a Graph, obj: &Object, key: &str) -> Option<&'a Object> {
    loaded(graph, obj.reference(key)?)
}

fn zone<'a>(s: &'a Session, id: &str) -> Result<&'a Object> {
    loaded(&s.graph, s.zone(id)?).context("Zone no longer loaded")
}

fn tenths(v: f64, min: f64, max: f64) -> bool {
    v >= min && v <= max && (v * 10.0 - (v * 10.0).round()).abs() < 1e-6
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Leveling {
    Off = 0,
    Track = 1,
    Album = 2,
    Auto = 3,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ZoneSetting {
    CrossfadeSeconds(u8),
    Leveling(Leveling),
    TargetLufs(f64),
    /// Zero cancels the timer without overwriting the last duration.
    SleepMinutes(u16),
}

fn expiry(value: &Value) -> Option<String> {
    // DateTime.ToBinary: only UTC (kind 01) can be placed without the Core's timezone.
    let binary = value.as_u64().or_else(|| value.as_str()?.parse().ok())?;
    if binary >> 62 != 1 {
        return None;
    }
    let ticks = (binary & ((1 << 62) - 1)) as i64;
    let ms = (ticks - 621_355_968_000_000_000) / 10_000;
    Some(DateTime::<Utc>::from_timestamp_millis(ms)?.to_rfc3339_opts(SecondsFormat::Millis, true))
}

fn settings(z: &Object) -> Value {
    let fade = z.field("CrossFade").as_i64().unwrap_or(0).max(0);
    let lev = z.field("VolumeLeveling").as_i64().unwrap_or(0);
    let mode = match lev {
        0 => Some("off"),
        1 => Some("track"),
        2 => Some("album"),
        3 => Some("auto"),
        _ => None,
    };
    let on = z.field("IsSleepTimerEnabled") == true;
    let ends = if on {
        expiry(z.field("SleepTimerExpiration"))
    } else {
        None
    };
    json!({"zone_id":z.field("ZoneId"), "crossfade":{"on":fade>0,"seconds":fade},
        "leveling":{"on":lev!=0,"mode":mode,"value":lev,"target":z.field("VolumeLevelingTargetLevel"),
            "adjustment":z.field("VolumeLevelingDefaultAdjustment")},
        "sleep":{"on":on,"minutes":z.field("SleepTimerDurationMinutes"),"ends":ends}})
}

impl ZoneSetting {
    fn request(self) -> Result<(Method, Vec<u8>)> {
        let mut w = Writer::new();
        let method = match self {
            Self::CrossfadeSeconds(seconds) => {
                ensure!(seconds <= 30, "Crossfade must be 0–30 seconds");
                w.int(seconds.into());
                Method::ZoneCrossfade
            }
            Self::Leveling(mode) => {
                w.int(mode as i32);
                Method::ZoneLeveling
            }
            Self::TargetLufs(target) => {
                ensure!(
                    (-40.0..=0.0).contains(&target),
                    "Leveling target must be −40–0 LUFS"
                );
                w.double(target);
                Method::ZoneLevelTarget
            }
            Self::SleepMinutes(minutes) => {
                ensure!(minutes <= 720, "Sleep timer must be 0–720 minutes");
                w.bool(minutes != 0).bool(minutes != 0);
                if minutes != 0 {
                    w.int(minutes.into());
                }
                Method::ZoneSleep
            }
        };
        Ok((method, w.finish()))
    }

    fn shown(self, z: &Object) -> bool {
        match self {
            Self::CrossfadeSeconds(v) => z.field("CrossFade").as_i64().unwrap_or(0) == i64::from(v),
            Self::Leveling(v) => z.field("VolumeLeveling").as_i64().unwrap_or(0) == v as i64,
            Self::TargetLufs(v) => z
                .field("VolumeLevelingTargetLevel")
                .as_f64()
                .is_some_and(|x| (x - v).abs() <= 0.5),
            Self::SleepMinutes(0) => z.field("IsSleepTimerEnabled") != true,
            Self::SleepMinutes(v) => {
                z.field("IsSleepTimerEnabled") == true && z.field("SleepTimerDurationMinutes") == v
            }
        }
    }

    async fn apply(self, s: &mut Session, id: &str) -> Result<Value> {
        let (method, args) = self.request()?;
        let z = zone(s, id)?;
        let oid = z.oid;
        // Re-arming for the same duration must not confirm from the old expiration.
        let previous = if matches!(self, Self::SleepMinutes(1..)) && self.shown(z) {
            Some(z.field("SleepTimerExpiration").clone())
        } else {
            None
        };
        if matches!(self, Self::SleepMinutes(_)) {
            s.call(oid, method, args).await?;
        } else {
            s.send(oid, method, args).await?;
        }
        s.wait_for(WAIT_MS, |g| {
            let z = loaded(g, oid)?;
            (z.kind == "Zone"
                && self.shown(z)
                && previous.as_ref() != Some(z.field("SleepTimerExpiration")))
            .then_some(())
        })
        .await
        .context("Zone change sent but not observed")?;
        let current = zone(s, id)?;
        ensure!(current.oid == oid, "Zone replaced during setting change");
        Ok(json!({"status":"confirmed", "settings":settings(current)}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zone_arguments_and_limits() {
        use ZoneSetting::*;
        assert_eq!(SleepMinutes(45).request().unwrap().1, [1, 1, 45]);
        assert_eq!(SleepMinutes(0).request().unwrap().1, [0, 0]);
        assert_eq!(SleepMinutes(720).request().unwrap().1, [1, 1, 0x85, 0x50]);
        assert_eq!(
            TargetLufs(-18.0).request().unwrap().1,
            (-18f64).to_le_bytes()
        );
        assert_eq!(Leveling(super::Leveling::Auto).request().unwrap().1, [3]);
        assert_eq!(CrossfadeSeconds(30).request().unwrap().1, [30]);
        for invalid in [
            SleepMinutes(721),
            CrossfadeSeconds(31),
            TargetLufs(f64::NAN),
            TargetLufs(-40.1),
            TargetLufs(0.1),
        ] {
            assert!(invalid.request().is_err());
        }
    }

    #[test]
    fn sleep_expiration_requires_utc() {
        assert_eq!(
            expiry(&json!(5250969802705036672u64)).as_deref(),
            Some("2026-10-23T18:53:47.764Z")
        );
        assert_eq!(expiry(&json!(621355968000000000u64)), None);
        assert_eq!(expiry(&json!(u64::MAX)), None);
    }
}
