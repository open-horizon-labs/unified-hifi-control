mod playback;

/// Zero means at least one player cannot confirm crossfade support.
#[derive(Debug, thiserror::Error)]
#[error("LMS sync group crossfade limit: {0} seconds")]
pub(crate) struct CrossfadeLimit(pub u64);

use super::{lms_i64, lms_player_id, LmsAdapter, LmsDurableTarget, LmsPlayAction};
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};

impl LmsAdapter {
    pub(super) async fn modes_content(&self, operation: &str, params: &Value) -> Result<Value> {
        let zone_id = required_text(params, "zone_id")?;
        let player_id = lms_player_id(zone_id, "zone_id")?;
        let player_id = player_id.as_str();
        match operation {
            "sleep_timer" => self.sleep_timer(player_id, None).await,
            "set_sleep_timer" => {
                let minutes = params["minutes"]
                    .as_u64()
                    .filter(|m| *m <= 720)
                    .context("LMS sleep timer requires 0 to 720 whole minutes")?;
                self.sleep_timer(player_id, Some(minutes)).await
            }
            "playback_settings_probe" => {
                let status = self.mode_status(player_id).await?;
                let max = self.crossfade_limit(player_id, &status).await?;
                Ok(json!({"max_seconds":max}))
            }
            "crossfade" => self.crossfade(player_id, None).await,
            "set_crossfade" => {
                let seconds = params["seconds"]
                    .as_u64()
                    .context("LMS crossfade requires non-negative whole seconds")?;
                self.crossfade(player_id, Some(seconds)).await
            }
            "zone_status" => {
                let status = self.mode_status(player_id).await?;
                let current_index = cursor(&status);
                Ok(json!({
                    "zone_id": zone_id,
                    "display_name": status["player_name"],
                    "state": match status["mode"].as_str() {
                        Some("play") => "playing",
                        Some("pause") => "paused",
                        Some("stop") => "stopped",
                        _ => "unknown",
                    },
                    "is_seek_allowed": seek_duration(&status).is_some(),
                    "settings": settings(&status),
                    "playlist_cur_index": current_index,
                    "queue_items_remaining": match queue_length(&status) {
                        Some(0) => Some(0),
                        Some(count) => current_index.map(|index| count.saturating_sub(index)),
                        None => None,
                    },
                    "now_playing": current_index.map(|_| json!({
                        "seek_position": seconds(&status["time"]),
                        "duration_seconds": seconds(&status["duration"]),
                    })),
                }))
            }
            "seek" => {
                let position = params["seconds"]
                    .as_f64()
                    .filter(|value| value.is_finite() && *value >= 0.0)
                    .context("seek requires a finite, non-negative position in seconds")?;
                self.seek_native(player_id, position).await
            }
            "set_repeat" => {
                let code = match required_text(params, "mode")? {
                    "off" => 0,
                    "one" => 1,
                    "all" => 2,
                    _ => bail!("repeat mode must be off, one or all"),
                };
                self.set_mode(player_id, "repeat", "playlist repeat", code)
                    .await
            }
            "set_shuffle" => {
                let enabled = params["enabled"]
                    .as_bool()
                    .context("shuffle requires enabled (boolean)")?;
                self.set_mode(player_id, "shuffle", "playlist shuffle", i64::from(enabled))
                    .await
            }
            "play_next_query" => {
                let query = required_text(params, "query")?;
                let before = self.mode_status(player_id).await?;
                let message = self
                    .search_and_play(query, player_id, LmsPlayAction::Insert)
                    .await?;
                self.confirm_insert(player_id, &before).await?;
                Ok(json!({"message": message}))
            }
            "play_next_ref" => {
                // Only a trusted, resolved durable target reaches this internal operation.
                // Positional plugin search results cannot be deserialized into this type.
                let target = LmsDurableTarget::deserialize(&params["target"])
                    .context("invalid LMS play-next target")?;
                let title = required_text(params, "title")?;
                // Favorite playback already confirms the exact inserted item and cursor.
                let before = if matches!(&target, LmsDurableTarget::Favorite { .. }) {
                    None
                } else {
                    Some(self.mode_status(player_id).await?)
                };
                self.play_target(
                    &target.to_play_target(),
                    player_id,
                    LmsPlayAction::Insert,
                    Some(title),
                )
                .await?;
                if let Some(before) = &before {
                    self.confirm_insert(player_id, before).await?;
                }
                Ok(json!({"message": format!("Playing next {title}")}))
            }
            _ => bail!("unknown LMS modes operation: {operation}"),
        }
    }

    async fn mode_status(&self, player_id: &str) -> Result<Value> {
        // Scalars include the cursor, generation and sync membership without reading any rows.
        let status = self
            .rpc
            .execute(Some(player_id), vec![json!("status"), json!(0), json!(0)])
            .await?;
        ensure!(
            queue_length(&status).is_some(),
            "LMS status did not report the queue length"
        );
        Ok(status)
    }

    async fn seek_native(&self, player_id: &str, position: f64) -> Result<Value> {
        let before = self.mode_status(player_id).await?;
        let duration =
            seek_duration(&before).context("the current LMS track does not allow seeking")?;
        ensure!(
            position <= duration,
            "seek outside current track ({duration} seconds)"
        );
        // LMS treats a leading '-' or '+' as a relative seek, including signed zero.
        self.rpc
            .execute(Some(player_id), vec![json!("time"), json!(position.abs())])
            .await?;
        let after = self.mode_status(player_id).await?;
        let affected = confirmed_affected_zones(player_id, &before, &after)?;
        let actual = seconds(&after["time"])
            .context("LMS did not report the current playback position after seeking")?;
        // The playback clock can advance before the readback arrives. Also make sure
        // a subsequent track at the same position cannot confirm the earlier seek.
        ensure!(
            cursor(&before) == cursor(&after)
                && seconds(&before["playlist_timestamp"]) == seconds(&after["playlist_timestamp"])
                && (actual - position).abs() <= 1.0,
            "LMS did not confirm seek to {position} seconds (read back {actual} seconds)"
        );
        Ok(json!({
            "status": "confirmed",
            "seek_position": actual,
            "affected_zone_ids": affected,
        }))
    }

    async fn set_mode(
        &self,
        player_id: &str,
        command: &str,
        field: &str,
        code: i64,
    ) -> Result<Value> {
        let before = self.mode_status(player_id).await?;
        self.rpc
            .execute(
                Some(player_id),
                vec![json!("playlist"), json!(command), json!(code)],
            )
            .await?;
        let after = self.mode_status(player_id).await?;
        let affected = confirmed_affected_zones(player_id, &before, &after)?;
        let observed = lms_i64(after.get(field))
            .with_context(|| format!("LMS did not report {command} after the write"))?;
        let confirmed = observed == code;
        // RandomPlay and shuffle inhibition can mask the stored preference. A
        // successful write followed by off is only acceptance, not confirmation.
        ensure!(
            confirmed || (command == "shuffle" && code == 1 && observed == 0),
            "LMS did not confirm {command}: requested {code}, read back {observed}"
        );
        let mut result = json!({
            "status": if confirmed {"confirmed"} else {"accepted"},
            "settings": settings(&after),
            "affected_zone_ids": affected,
            "playlist_cur_index": cursor(&after),
        });
        if !confirmed {
            result["detail"] = json!("LMS accepted the write but still reports shuffle off.");
        }
        Ok(result)
    }

    async fn confirm_insert(&self, player_id: &str, before: &Value) -> Result<()> {
        let after = self.mode_status(player_id).await?;
        ensure!(
            queue_length(&after) > queue_length(before)
                && (queue_length(before) == Some(0) || cursor(&after) == cursor(before)),
            "LMS did not confirm play-next: the queue did not grow with its current item preserved"
        );
        Ok(())
    }
}

fn required_text<'a>(params: &'a Value, field: &str) -> Result<&'a str> {
    params[field]
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| anyhow!("LMS operation requires {field}"))
}

fn seconds(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|value| value.is_finite() && *value >= 0.0)
}

fn queue_length(status: &Value) -> Option<u64> {
    u64::try_from(lms_i64(status.get("playlist_tracks"))?).ok()
}

fn cursor(status: &Value) -> Option<u64> {
    u64::try_from(lms_i64(status.get("playlist_cur_index"))?).ok()
}

fn seek_duration(status: &Value) -> Option<f64> {
    if lms_i64(status.get("can_seek")) != Some(1) || cursor(status).is_none() {
        return None;
    }
    seconds(&status["duration"]).filter(|duration| *duration > 0.0)
}

fn settings(status: &Value) -> Value {
    let shuffle = lms_i64(status.get("playlist shuffle"));
    json!({
        "loop": match lms_i64(status.get("playlist repeat")) {
            Some(0) => Some("disabled"),
            Some(1) => Some("loop_one"),
            Some(2) => Some("loop"),
            _ => None,
        },
        "shuffle": shuffle.filter(|value| (0..=2).contains(value)).map(|value| value != 0),
        "shuffle_mode": match shuffle {
            Some(0) => Some("off"),
            Some(1) => Some("song"),
            Some(2) => Some("album"),
            _ => None,
        },
    })
}

fn confirmed_affected_zones(player_id: &str, before: &Value, after: &Value) -> Result<Vec<String>> {
    let ids = group_members(player_id, after);
    ensure!(
        ids == group_members(player_id, before),
        "LMS sync membership changed during the command; the affected zones could not be confirmed"
    );
    Ok(ids.into_iter().map(|id| format!("lms:{id}")).collect())
}

fn group_members<'a>(player_id: &'a str, status: &'a Value) -> Vec<&'a str> {
    // On a slave's status, sync_slaves includes the slave itself. Addressing
    // that slave still writes the master's mode preference for the whole group.
    let mut ids = vec![player_id];
    for id in status["sync_master"]
        .as_str()
        .into_iter()
        .chain(
            status["sync_slaves"]
                .as_str()
                .into_iter()
                .flat_map(|ids| ids.split(',')),
        )
        .map(str::trim)
        .filter(|id| !id.is_empty() && *id != "-")
    {
        ids.push(id);
    }
    ids.sort_unstable();
    ids.dedup();
    ids
}
