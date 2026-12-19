//! HQPlayer is a second, explicitly selected control path. A DSP link must never
//! redirect the ordinary room controls, nor may a stale panel follow a new link.
use super::{payload, room_view, Request};
use crate::{
    aggregator::HqpSnapshotPresence,
    api::AppState,
    bus::Zone,
    mcp::tools::hqplayer,
    provider_control::dispatch_hqplayer_zone_action,
    standalone::{PhoneHqp, StandaloneEngine},
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};

const CHANGED: &str = "The HQPlayer pairing changed. Refresh the room and try again.";
const OFFLINE: &str = "The selected HQPlayer is not available.";

impl PhoneHqp {
    // Match Tokio's default reader limit, including on 32-bit hosts.
    pub(crate) const PAIRING_PERMITS: u32 = u32::MAX >> 3;

    async fn paired(&self, state: &AppState, room: &str) -> bool {
        if let Some(name) = room.strip_prefix("hqplayer:") {
            return name == self.name;
        }
        state
            .hqp_zone_links
            .get_instance_for_zone(room)
            .await
            .as_ref()
            == Some(&self.name)
    }

    async fn live_zone(&self, state: &AppState, target: &str) -> Result<Zone> {
        ensure!(
            target.strip_prefix("hqplayer:") == Some(&self.name),
            CHANGED
        );
        let snapshot = state
            .aggregator
            .get_hqplayer_snapshot(&self.name)
            .await
            .filter(|s| s.presence == HqpSnapshotPresence::Live)
            .context(OFFLINE)?;
        ensure!(snapshot.observation.zone.zone_id == target, CHANGED);
        Ok(snapshot.observation.zone)
    }
}

pub(super) async fn rooms(engine: &StandaloneEngine, zones: Vec<Zone>) -> Value {
    let Some(session) = &engine.hqp else {
        return Value::Array(zones.into_iter().map(room_view).collect());
    };
    let mut rows = Vec::with_capacity(zones.len());
    for zone in zones {
        let paired = session.paired(engine.state(), &zone.zone_id).await;
        let mut row = room_view(zone);
        if paired {
            row["hqpTarget"] = format!("hqplayer:{}", session.name).into();
        }
        rows.push(row);
    }
    Value::Array(rows)
}

async fn link(
    state: &AppState,
    session: &PhoneHqp,
    room: String,
    target: Option<String>,
    instance: Option<String>,
) -> Result<Value> {
    ensure!(
        !room.starts_with("hqplayer:"),
        "Select a source room to pair."
    );
    // Tokio queues later commands behind this edit while earlier commands drain.
    let _edit = session
        .pairing
        .acquire_many(PhoneHqp::PAIRING_PERMITS)
        .await
        .context(OFFLINE)?;
    ensure!(
        state.aggregator.get_zone(&room).await.is_some(),
        "The pinned room is no longer available."
    );
    let paired = session.paired(state, &room).await;
    ensure!(target.is_some() == paired, CHANGED);
    if let Some(current) = target {
        ensure!(
            current.strip_prefix("hqplayer:") == Some(&session.name),
            CHANGED
        );
    }
    match instance {
        Some(id) => {
            session.live_zone(state, &id).await?;
            state
                .hqp_zone_links
                .link_zone(room, session.name.clone())
                .await?;
        }
        None => ensure!(
            paired && state.hqp_zone_links.unlink_zone(&room).await,
            CHANGED
        ),
    }
    Ok(Value::Null)
}

pub(super) async fn run(engine: &StandaloneEngine, request: Request) -> Result<Value> {
    let state = engine.state();
    let session = engine.hqp.as_ref().context(OFFLINE)?;
    if let Request::HqpLink {
        room,
        target,
        instance,
    } = request
    {
        return link(state, session, room, target, instance).await;
    }
    let (room, target) = match &request {
        Request::HqpStatus { room, target }
        | Request::HqpProfiles { room, target }
        | Request::HqpLoad { room, target, .. }
        | Request::HqpSet { room, target, .. }
        | Request::HqpControl { room, target, .. } => (room, target),
        _ => unreachable!(),
    };
    let _command = session.pairing.acquire().await.context(OFFLINE)?;
    ensure!(
        state.aggregator.get_zone(room).await.is_some(),
        "The pinned room is no longer available."
    );
    ensure!(session.paired(state, room).await, CHANGED);
    let direct = session.live_zone(state, target).await?;
    match request {
        Request::HqpStatus { target, .. } => {
            let status = payload(
                hqplayer::handle_status(
                    state,
                    hqplayer::HifiHqplayerStatusTool {
                        zone_id: Some(target.clone()),
                    },
                )
                .await,
            )?;
            let direct = session.live_zone(state, &target).await?;
            let muted = direct.volume_control.as_ref().map(|v| v.is_muted);
            let mut response = json!({
                "muted": muted,
                "canPrevious": direct.is_previous_allowed,
                "canNext": direct.is_next_allowed,
            });
            response["status"] = status;
            response["room"] = room_view(direct);
            Ok(response)
        }
        Request::HqpProfiles { .. } => {
            // Display titles can differ from the native identifiers accepted by load.
            let profiles = crate::api::refresh_hqp_profiles_aggregate(state, &session.name).await?;
            Ok(Value::Array(
                profiles
                    .into_iter()
                    .map(|p| Value::String(p.value))
                    .collect(),
            ))
        }
        Request::HqpSet {
            target,
            setting,
            value,
            ..
        } => payload(
            hqplayer::handle_set_pipeline(
                state,
                hqplayer::HifiHqplayerSetPipelineTool {
                    zone_id: Some(target),
                    setting,
                    value,
                },
            )
            .await,
        ),
        Request::HqpLoad {
            target, profile, ..
        } => payload(
            hqplayer::handle_load_profile(
                state,
                hqplayer::HifiHqplayerLoadProfileTool {
                    zone_id: Some(target),
                    profile,
                },
            )
            .await,
        ),
        Request::HqpControl {
            action,
            value,
            track,
            ..
        } => {
            let action = match action.as_str() {
                "volume_up" | "volume_down" => {
                    ensure!(
                        value.is_some_and(|v| v > 0.0 && v <= f64::from(f32::MAX)),
                        "Enter a positive change in dB."
                    );
                    action.as_str()
                }
                "volume_set" => "volume",
                "seek" => {
                    super::playing::check_recording(&direct, track.as_ref())?;
                    "seek"
                }
                "play" | "pause" | "play_pause" | "stop" | "previous" | "next" | "mute" => {
                    ensure!(value.is_none(), "This control takes no value.");
                    action.as_str()
                }
                _ => bail!("Unknown HQPlayer control."),
            };
            dispatch_hqplayer_zone_action(
                &state.aggregator,
                state.reliable_commands.as_ref(),
                &direct,
                &session.name,
                action,
                value,
            )
            .await
            .map_err(|error| anyhow::anyhow!("{}", error.message()))?;
            Ok(Value::Null)
        }
        _ => unreachable!(),
    }
}
