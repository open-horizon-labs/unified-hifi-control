//! Settings and MCP share the same session checks. Neither accepts an address,
//! and a connection action never saves settings or changes the write grant.
use super::AppState;
use crate::adapters::roon::native::{
    playback::{Action, Command as PlaybackCommand, Output, OutputCommand},
    Request,
};
use crate::app::api::{RoonConnectionCommand, RoonDirectStatus};
use crate::bus::{runtime::CommandDeadlines, Command};
use anyhow::{bail, ensure, Context, Result};
use tokio::time::{Duration, Instant};

pub(crate) async fn status(state: &AppState) -> Option<RoonDirectStatus> {
    let gateway = state.reliable_commands.as_ref()?;
    gateway
        .roon_connection
        .status(state.aggregator.roon_supplemental().await)
}

pub(crate) async fn change(
    state: &AppState,
    command: RoonConnectionCommand,
) -> Result<RoonDirectStatus> {
    let _update = state
        .coordinator
        .settings_update
        .try_acquire()
        .context("Settings are changing. Check Roon status again.")?;
    let gateway = state
        .reliable_commands
        .as_ref()
        .context("Direct Roon is unavailable.")?;
    gateway
        .roon_connection
        .change(&command.action, &command.session_id)
        .await?;
    status(state).await.context("Direct Roon is unavailable.")
}

/// Validate consent against the current paired account, never a temporary
/// session or a client-supplied server. The reader checks membership again.
pub(super) async fn has_profile(state: &AppState, profile: &str) -> bool {
    use crate::adapters::roon::{native::personal, supplemental::RoonSupplementalObservation};
    let Some(gateway) = state.reliable_commands.as_ref() else {
        return false;
    };
    let Some(RoonSupplementalObservation::Ready {
        epoch,
        temporary: false,
        ..
    }) = state.aggregator.roon_supplemental().await
    else {
        return false;
    };
    let now = Instant::now();
    let Ok(reply) = gateway
        .request_roon_at_epoch(
            &state.aggregator,
            Request::Personal(personal::Action::Profiles),
            CommandDeadlines {
                dispatch_by: now + Duration::from_secs(2),
                confirm_by: now + Duration::from_secs(10),
            },
            Some(epoch),
        )
        .await
    else {
        return false;
    };
    reply.data["profiles"]
        .as_array()
        .is_some_and(|profiles| profiles.iter().any(|p| p["id"].as_str() == Some(profile)))
}

pub(super) async fn allow(state: &AppState, enabled: bool) {
    if let Some(gateway) = &state.reliable_commands {
        gateway.roon_connection.allow(enabled).await;
    }
}

/// Only an explicitly selected pending registration can own normal transport.
/// Pin it before looking up the current output; never replay across approval.
pub(super) async fn temporary_control(
    state: &AppState,
    epoch: u64,
    zone: &str,
    command: Command,
) -> Result<()> {
    let gateway = state
        .reliable_commands
        .as_ref()
        .context("Roon is offline.")?;
    let zone_id = if zone.starts_with("roon:") {
        zone.to_owned()
    } else {
        format!("roon:{zone}")
    };
    let control = |command| Action::Control {
        zone_id: zone_id.clone(),
        command,
    };
    let action = match command {
        Command::Play => control(PlaybackCommand::Play),
        Command::Pause => control(PlaybackCommand::Pause),
        Command::PlayPause => control(PlaybackCommand::PlayPause),
        Command::Stop => control(PlaybackCommand::Stop),
        Command::Next => control(PlaybackCommand::Next),
        Command::Previous => control(PlaybackCommand::Previous),
        Command::Seek { position } => {
            ensure!(
                (0.0..=f64::from(i32::MAX)).contains(&position) && position.fract() == 0.0,
                "Direct Roon needs a whole number of seconds."
            );
            control(PlaybackCommand::Seek {
                seconds: position as u32,
            })
        }
        Command::VolumeAbsolute { .. } | Command::VolumeRelative { .. } | Command::Mute { .. } => {
            let (requested, command) = match command {
                Command::VolumeAbsolute { value, output_id } => {
                    (output_id, OutputCommand::Volume(value.into()))
                }
                Command::VolumeRelative { delta, output_id } => {
                    (output_id, OutputCommand::VolumeBy(delta.into()))
                }
                Command::Mute { muted, output_id } => (output_id, OutputCommand::Mute(muted)),
                _ => bail!("Unsupported volume command"),
            };
            let current = state
                .aggregator
                .get_zone(&zone_id)
                .await
                .and_then(|z| z.volume_control?.output_id)
                .context("No Roon output for this room.")?;
            let output_id = current
                .strip_prefix("roon:")
                .context("The Roon output changed.")?;
            ensure!(
                requested
                    .as_deref()
                    .is_none_or(|id| id == current || id == output_id),
                "The Roon output changed."
            );
            Action::ControlOutput {
                output: Output {
                    zone_id,
                    output_id: output_id.into(),
                },
                command,
            }
        }
        _ => bail!("This action needs the official Roon extension."),
    };
    let now = Instant::now();
    let reply = gateway
        .request_roon_at_epoch(
            &state.aggregator,
            Request::Playback(action),
            CommandDeadlines {
                dispatch_by: now + Duration::from_secs(2),
                confirm_by: now + Duration::from_secs(10),
            },
            Some(epoch),
        )
        .await?;
    ensure!(
        reply.data["status"] == "confirmed",
        "Roon did not confirm the change."
    );
    Ok(())
}
