use super::{confirmed_affected_zones, group_members, seconds, LmsAdapter};
use anyhow::{ensure, Context, Result};
use chrono::{TimeDelta, Utc};
use serde_json::{json, Value};
use std::time::Instant;

impl LmsAdapter {
    pub(super) async fn sleep_timer(&self, player: &str, minutes: Option<u64>) -> Result<Value> {
        // Unlike playlist settings, LMS schedules the timer on the addressed client.
        // At expiry, Commands.pm::_sleepPowerOff issues stop and power 0,
        // which can also affect synced players.
        let before = if minutes.is_some() {
            Some(self.mode_status(player).await?)
        } else {
            None
        };
        let start = Instant::now();
        if let Some(minutes) = minutes {
            self.rpc
                .execute(Some(player), vec![json!("sleep"), json!(minutes * 60)])
                .await?;
        }
        // status.sleep is the original duration, not the remaining time. sleep ?
        // returns fractional seconds and, importantly, an explicit zero when off.
        let read = self
            .rpc
            .execute(Some(player), vec![json!("sleep"), json!("?")])
            .await?;
        let remaining = seconds(&read["_sleep"]).context("LMS did not report sleep time")?;
        if let Some(minutes) = minutes {
            let requested = (minutes * 60) as f64;
            ensure!(
                (requested == 0.0) == (remaining == 0.0)
                    && remaining <= requested
                    && requested - remaining <= start.elapsed().as_secs_f64() + 1.0,
                "LMS did not confirm sleep timer: requested {requested}s, read back {remaining}s"
            );
        }
        let ends = if remaining > 0.0 {
            let delta = TimeDelta::try_milliseconds((remaining * 1000.0).round() as i64)
                .context("Invalid LMS sleep time")?;
            Some(
                Utc::now()
                    .checked_add_signed(delta)
                    .context("Invalid LMS sleep deadline")?,
            )
        } else {
            None
        };
        let mut result = json!({"sleep": {
            "on": remaining > 0.0, "minutes": (remaining / 60.0).ceil() as u64, "ends": ends
        }});
        if let Some(before) = before {
            let after = self.mode_status(player).await?;
            result["affected_zone_ids"] = json!(confirm_group(player, &before, &after)?);
            result["status"] = json!("confirmed");
        }
        Ok(result)
    }

    pub(super) async fn crossfade_limit(&self, player: &str, status: &Value) -> Result<u64> {
        // LMS 9.1 Slim/Player/{Client,SoftSqueeze,Squeezebox2}.pm:
        // maxTransitionDuration is 0 except on Squeezebox2 and its derivatives
        // (10). Squeezebox.pm caps each decoder independently. The mere presence
        // of playerprefs does not mean a player can perform a transition.
        for id in group_members(player, status) {
            let info = self
                .rpc
                .execute(
                    None,
                    vec![json!("player"), json!("model"), json!(id), json!("?")],
                )
                .await?;
            match info["_model"].as_str() {
                Some(
                    "squeezebox2" | "squeezebox3" | "receiver" | "boom" | "transporter"
                    | "squeezeplay" | "squeezelite" | "baby" | "fab4" | "controller" | "jive",
                ) => (),
                _ => return Ok(0),
            }
        }
        Ok(10)
    }

    async fn transition_pref(&self, player: &str, key: &str) -> Result<u64> {
        let read = self
            .rpc
            .execute(
                Some(player),
                vec![json!("playerpref"), json!(key), json!("?")],
            )
            .await?;
        let value = &read["_p2"];
        value
            .as_u64()
            .or_else(|| value.as_str()?.parse().ok())
            .with_context(|| format!("LMS did not report {key}"))
    }

    async fn write_transition_pref(&self, player: &str, key: &str, value: u64) -> Result<()> {
        self.rpc
            .execute(
                Some(player),
                vec![json!("playerpref"), json!(key), json!(value)],
            )
            .await?;
        Ok(())
    }

    pub(super) async fn crossfade(&self, player: &str, requested: Option<u64>) -> Result<Value> {
        // Squeezebox.pm reads preferences from the sync master, not each slave.
        let before = self.mode_status(player).await?;
        let master = sync_master(player, &before);
        let limit = self.crossfade_limit(player, &before).await?;
        if limit == 0 || requested.is_some_and(|seconds| seconds > limit) {
            return Err(super::CrossfadeLimit(limit).into());
        }
        if let Some(duration) = requested {
            let enabled = self.transition_pref(master, "transitionType").await? == 1;
            if duration > 0 {
                self.write_transition_pref(master, "transitionDuration", duration)
                    .await?;
                if !enabled {
                    // Do not enable a stale duration or retarget a changed group.
                    ensure!(
                        self.transition_pref(master, "transitionDuration").await? == duration,
                        "LMS did not confirm crossfade duration"
                    );
                    let current = self.mode_status(player).await?;
                    confirm_group(player, &before, &current)?;
                    self.write_transition_pref(master, "transitionType", 1)
                        .await?;
                }
            } else if enabled {
                // Preserve unrelated fade-in/out modes and the stored duration.
                self.write_transition_pref(master, "transitionType", 0)
                    .await?;
            }
        }
        let enabled = self.transition_pref(master, "transitionType").await? == 1;
        let duration = if enabled {
            let duration = self.transition_pref(master, "transitionDuration").await?;
            ensure!(
                (1..=limit).contains(&duration),
                "LMS crossfade duration {duration} outside 1..={limit} seconds"
            );
            duration
        } else {
            0
        };
        let after = self.mode_status(player).await?;
        let affected = confirm_group(player, &before, &after)?;
        let mut result = json!({"crossfade":{"on":enabled,"seconds":duration}});
        if let Some(requested) = requested {
            ensure!(
                requested == duration,
                "LMS did not confirm crossfade: requested {requested}s, read back {duration}s"
            );
            result["status"] = json!("confirmed");
            result["affected_zone_ids"] = json!(affected);
        }
        Ok(result)
    }
}

fn sync_master<'a>(player: &'a str, status: &'a Value) -> &'a str {
    status["sync_master"]
        .as_str()
        .filter(|id| !id.is_empty() && *id != "-")
        .unwrap_or(player)
}

fn confirm_group(player: &str, before: &Value, after: &Value) -> Result<Vec<String>> {
    ensure!(
        sync_master(player, before) == sync_master(player, after),
        "LMS sync master changed during playback settings command"
    );
    confirmed_affected_zones(player, before, after)
}
