use super::payload;
use crate::api::AppState;
use crate::bus::{VolumeControl, Zone};
use crate::mcp::{routing::ZoneTarget, tools::transport};
use anyhow::{Context, Result};
use serde_json::Value;

pub(super) async fn adjust(state: &AppState, zone: &Zone, steps: i32) -> Result<Value> {
    let Some((action, value)) = adjustment(
        ZoneTarget::classify(&zone.zone_id),
        zone.volume_control.as_ref(),
        steps,
    )?
    else {
        return Ok(Value::Null);
    };
    let direct_epoch = if action == "volume_set" {
        state.aggregator.phone_direct_epoch().await
    } else {
        None
    };
    if let Some(epoch) = direct_epoch {
        use crate::adapters::roon::native::{
            playback::{Action, Output, OutputCommand},
            Request,
        };
        use crate::bus::runtime::CommandDeadlines;
        use tokio::time::{Duration, Instant};
        let output_id = zone
            .volume_control
            .as_ref()
            .and_then(|v| v.output_id.as_deref())
            .and_then(|id| id.strip_prefix("roon:"))
            .context("The Roon output changed.")?;
        let now = Instant::now();
        let reply = state
            .reliable_commands
            .as_ref()
            .context("Roon is offline.")?
            .request_roon_at_epoch(
                &state.aggregator,
                Request::Playback(Action::ControlOutput {
                    output: Output {
                        zone_id: zone.zone_id.clone(),
                        output_id: output_id.into(),
                    },
                    command: OutputCommand::Volume(value),
                }),
                CommandDeadlines {
                    dispatch_by: now + Duration::from_secs(2),
                    confirm_by: now + Duration::from_secs(10),
                },
                Some(epoch),
            )
            .await?;
        anyhow::ensure!(
            reply.data["status"] == "confirmed",
            "Roon did not confirm the new volume."
        );
        return Ok(Value::Null);
    }
    payload(
        transport::handle_control(
            state,
            transport::HifiControlTool {
                zone_id: zone.zone_id.clone(),
                action: action.into(),
                value: Some(value),
                seconds: None,
                mode: None,
                enabled: None,
            },
        )
        .await,
    )?;
    Ok(Value::Null)
}

fn adjustment(
    provider: ZoneTarget,
    volume: Option<&VolumeControl>,
    steps: i32,
) -> Result<Option<(&'static str, f64)>> {
    let volume = volume
        .filter(|v| {
            v.value.is_finite()
                && v.min.is_finite()
                && v.max.is_finite()
                && v.min < v.max
                && v.step.is_finite()
                && v.step > 0.0
        })
        .context("The player has not reported a usable volume level and range.")?;
    let current = f64::from(volume.value);
    let target = (current + f64::from(steps) * f64::from(volume.step))
        .clamp(f64::from(volume.min), f64::from(volume.max));
    // A new ceiling can be lower than the observed level. Never reverse the gesture.
    if (steps >= 0 && target <= current) || (steps <= 0 && target >= current) {
        return Ok(None);
    }

    // Only a native Roon output has the per-command relative limit. An amplifier
    // linked to a Roon room owns the level and must apply the tap as a delta,
    // rather than overwriting intervening changes with a stale absolute level.
    let native_roon = provider == ZoneTarget::Roon
        && volume
            .output_id
            .as_deref()
            .is_some_and(|id| id.starts_with("roon:"));
    Ok(Some(if native_roon {
        ("volume_set", target)
    } else if steps > 0 {
        ("volume_up", target - current)
    } else {
        ("volume_down", current - target)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::VolumeScale;

    fn amplifier() -> VolumeControl {
        VolumeControl {
            value: -29.0,
            min: -80.0,
            max: -5.0,
            step: 0.5,
            scale: VolumeScale::Decibel,
            is_muted: false,
            output_id: None,
        }
    }

    #[test]
    fn signed_taps_become_one_unsigned_native_magnitude_before_transport_rounding() {
        assert_eq!(
            adjustment(ZoneTarget::HqPlayer, Some(&amplifier()), -3).unwrap(),
            Some(("volume_down", 1.5))
        );
        let volume = VolumeControl {
            step: 2.5,
            scale: VolumeScale::Percentage,
            value: 40.0,
            min: 0.0,
            max: 100.0,
            ..amplifier()
        };
        assert_eq!(
            adjustment(ZoneTarget::Lms, Some(&volume), 2).unwrap(),
            Some(("volume_up", 5.0))
        );
    }

    #[test]
    fn a_roon_rooms_linked_amplifier_uses_its_own_relative_gain() {
        let mut volume = VolumeControl {
            output_id: Some("denon:0006781E0AB8:main".into()),
            ..amplifier()
        };
        let plan = |v: &VolumeControl, steps| adjustment(ZoneTarget::Roon, Some(v), steps).unwrap();
        assert_eq!(plan(&volume, 33), Some(("volume_up", 16.5)));
        assert_eq!(plan(&volume, -3), Some(("volume_down", 1.5)));
        volume.value = -5.5;
        assert_eq!(plan(&volume, 33), Some(("volume_up", 0.5)));
    }

    #[test]
    fn large_bursts_stop_at_native_limits_without_overflow_or_an_extra_write() {
        let mut volume = VolumeControl {
            output_id: Some("roon:output".into()),
            ..amplifier()
        };
        let plan = |v: &VolumeControl, steps| adjustment(ZoneTarget::Roon, Some(v), steps).unwrap();
        assert_eq!(plan(&volume, 33), Some(("volume_set", -12.5)));
        assert_eq!(plan(&volume, i32::MAX), Some(("volume_set", -5.0)));
        assert_eq!(plan(&volume, i32::MIN), Some(("volume_set", -80.0)));
        assert_eq!(plan(&volume, 0), None);
        volume.value = volume.min;
        assert_eq!(plan(&volume, -1), None);
        volume.value = volume.max;
        assert_eq!(plan(&volume, 1), None);
        // Lowering a ceiling need not change the current observation. Never reverse a tap.
        volume.max -= 1.0;
        assert_eq!(plan(&volume, 1), None);
    }

    #[test]
    fn no_blind_command_without_a_finite_level_step_and_range() {
        assert!(adjustment(ZoneTarget::Roon, None, 1).is_err());
        for volume in [
            VolumeControl {
                value: f32::NAN,
                ..amplifier()
            },
            VolumeControl {
                step: f32::INFINITY,
                ..amplifier()
            },
            VolumeControl {
                step: 0.0,
                ..amplifier()
            },
            VolumeControl {
                max: -80.0,
                ..amplifier()
            },
            VolumeControl {
                min: f32::NEG_INFINITY,
                ..amplifier()
            },
        ] {
            assert!(adjustment(ZoneTarget::Roon, Some(&volume), 1).is_err());
        }
    }
}
