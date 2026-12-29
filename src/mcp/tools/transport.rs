//! Transport control: play, pause, skip, volume.
//!
//! # Two lookup tables live here, and neither is visible in `tools/list`
//!
//! 1. The MCP action -> backend action map. `playpause` becomes `play_pause`,
//!    and `prev` is accepted as a synonym for `previous`. Getting either wrong
//!    breaks the tool while leaving every snapshot green, so
//!    `tests/mcp_contract.rs::lms_round_trip_pins_the_action_map_and_the_volume_sign`
//!    asserts the command the backend actually receives.
//! 2. Volume handling: `volume_set` requires a value, `volume_up`/`volume_down`
//!    default the delta to 5, and `volume_down` negates it. The sign is the kind
//!    of thing a careless edit inverts silently.
//!
//! # #398: the action set is closed, and nothing is defaulted to Roon
//!
//! Three things changed here, and all three are behavior changes:
//!
//! - **The action match no longer ends in `other => other`.** It forwarded any
//!   string to an adapter, so a typo surfaced as whatever that backend said — or,
//!   with the device offline, as a device-lookup failure that never mentioned the
//!   action at all. An action outside
//!   [`CONTROL_ACTIONS`](crate::mcp::routing::CONTROL_ACTIONS) is now refused with
//!   that list, before the zone is even classified: the action check is free and
//!   independent of the zone, so it names the fault a client can fix first.
//! - **Volume reaches OpenHome and UPnP.** Both adapters implement
//!   `vol_abs`/`vol_rel` and `POST /{openhome,upnp}/control` has exposed them all
//!   along; only this path declined. The refusal that stood here —
//!   `"Volume control not supported for this zone type"` — was a false claim about
//!   two providers, and #395's envelope already flagged it `not_implemented`
//!   tracked by #398. It is now simply implemented.
//! - **An unplaceable zone id is refused instead of routed to Roon**, for both
//!   transport and volume, instead of being sent to Roon. An `hqplayer:` zone was
//!   refused this way too, tracked by #328 — #328 itself now wires it instead,
//!   through [`handle_hqplayer_control`], its own dispatch below, using the managed
//!   HQPlayer instance runtime so missing configuration is reported as a backend
//!   error rather than as an unsupported capability.
//!
//! `operation` still reports the *normalized* action, so `prev` surfaces as
//! `previous` and `playpause` as `play_pause`; `params.value` still reports the
//! *resolved* delta, so `volume_down` with no value surfaces as `-5.0`. On the two
//! providers #398 wired it also reports the **integer** that was sent, because
//! their `control` takes one — see [`set_volume`].
//!
//! Volume still uses a *different* routing rule from transport — see
//! [`crate::mcp::routing`]. The asymmetry has moved rather than gone: it used to
//! be OpenHome/UPnP, and now it is only that the library rule is narrower than
//! both.
//!
//! # Where a refusal's classification comes from
//!
//! Not from here. [`crate::mcp::capabilities`] owns whether a gap is the
//! provider's limit or UHC's, and this module asks it — so `hifi_control`'s
//! refusal and `hifi_capabilities`' report cannot describe the same gap two
//! different ways.

use crate::adapters::AdapterCommand;
use crate::api::{
    dispatch_lms_runtime_command, dispatch_openhome_runtime_command, dispatch_roon_runtime_command,
    dispatch_upnp_runtime_command, lms_runtime_command_from_action,
    renderer_runtime_command_from_action, AppState,
};
use crate::bus::Command;
use crate::knobs::routes::{dispatch_hqplayer_action, HqpDispatchError};
use crate::mcp::capabilities::{support, Capability};
use crate::mcp::envelope::{Envelope, Observed, Provider, Refusal, Scope};
use crate::mcp::routing::{
    unplaceable_zone_refusal, unplaceable_zone_text, TransportRoute, VolumeRoute, ZoneTarget,
    CONTROL_ACTIONS, TRANSPORT_ACTIONS,
};
use rust_mcp_sdk::{
    macros::{mcp_tool, JsonSchema},
    schema::{schema_utils::CallToolError, CallToolResult},
};
use serde::{Deserialize, Serialize};
use serde_json::json;

/// Control playback across the shared adapters, including direct HQPlayer zones.
#[mcp_tool(
    name = "hifi_control",
    description = "Read status or control playback. Linked zones adjust device volume."
)]
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct HifiControlTool {
    /// Zone ID from hifi_zones.
    pub zone_id: String,
    /// play, pause, playpause (play_pause), next, previous (prev), repeat_off, repeat_context, repeat_track, shuffle_on, shuffle_off, volume_set, volume_up, volume_down, seek. Roon/LMS: status, stop, set_repeat, set_shuffle. Roon: set_auto_radio. Direct Roon/LMS: sleep_timer, set_sleep_timer, crossfade, set_crossfade. HQPlayer: stop, mute.
    pub action: String,
    /// Seek: finite, non-negative seconds (legacy form; omit when using seconds). Volume_set: required; provider scale (0-100 or HQPlayer dB); linked devices use dB. Up/down default: 5, or linked-device step.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    /// Seek: whole seconds from track start instead of value. set_crossfade: whole seconds up to playback_settings.crossfade.max_seconds; 0 disables.
    #[json_schema(minimum = 0, maximum = 4294967295)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seconds: Option<u32>,
    /// Required for set_sleep_timer: 1–720 whole minutes to start or restart, 0 to cancel.
    #[json_schema(minimum = 0, maximum = 720)]
    #[serde(
        default,
        deserialize_with = "sleep_minutes",
        skip_serializing_if = "Option::is_none"
    )]
    pub minutes: Option<u16>,
    /// Required for set_repeat: off, all (repeat queue), or one (repeat current track).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Required for set_shuffle and set_auto_radio: true to turn on, false to turn off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

// Name the field in the SDK's parse error so the refusal points at minutes.
fn sleep_minutes<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u16>, D::Error> {
    Option::<u16>::deserialize(d)
        .map_err(|_| serde::de::Error::custom("minutes must be a whole number from 0 to 720"))
}

/// Default step for `volume_up` / `volume_down` when no value is supplied.
const DEFAULT_VOLUME_DELTA: f64 = 5.0;

pub async fn handle_control(
    state: &AppState,
    args: HifiControlTool,
) -> Result<CallToolResult, CallToolError> {
    // A direct HQPlayer zone is resolved through `HqpInstanceManager`, not the
    // shared adapter path the other providers use, and it accepts a wider
    // action vocabulary (stop/seek/mute, #328) than `CONTROL_ACTIONS` — so it is
    // its own dispatch, branched before the closed-set check below rather than
    // folded into it. `ZoneTarget::classify` is pure and does no I/O, so checking
    // it first costs nothing on the other providers' path.
    // A zone linked to an amplifier (#774, alpha) has its volume owned by the device, whichever
    // provider the zone belongs to — HQPlayer included — so this is checked first.
    if let Some(result) = crate::mcp::tools::devices::linked_zone_volume(state, &args).await {
        return result;
    }
    let target = ZoneTarget::classify(&args.zone_id);
    if matches!(
        args.action.as_str(),
        "sleep_timer" | "set_sleep_timer" | "crossfade" | "set_crossfade"
    ) {
        return playback_setting(state, target, &args).await;
    }
    if args.action == "seek" && args.seconds.is_some() && args.value.is_some() {
        return Envelope::write("hifi_control", "seek")
            .param("zone_id", args.zone_id.as_str())
            .param("action", "seek")
            .scope(Scope::for_zone(state, &args.zone_id, target.provider()).await)
            .refused(
                "Supply either seconds or value, not both.",
                Refusal::invalid_parameter(
                    "seconds",
                    &["one position"],
                    "Omit value when using seconds.",
                ),
            );
    }

    if (matches!(target, ZoneTarget::Roon | ZoneTarget::Lms)
        && matches!(
            args.action.as_str(),
            "status"
                | "set_repeat"
                | "repeat_off"
                | "repeat_track"
                | "repeat_context"
                | "set_shuffle"
                | "shuffle_on"
                | "shuffle_off"
        ))
        || (target == ZoneTarget::Lms && args.action == "seek")
        || (target == ZoneTarget::Roon && args.action == "set_auto_radio")
    {
        return handle_modes(state, target, &args).await;
    }

    if target == ZoneTarget::HqPlayer {
        return handle_hqplayer_control(state, args).await;
    }

    if !CONTROL_ACTIONS.contains(&args.action.as_str())
        && args.action != "play_pause"
        && !(matches!(target, ZoneTarget::Lms | ZoneTarget::Roon) && args.action == "stop")
    {
        return unknown_action(state, &args.zone_id, &args.action, CONTROL_ACTIONS).await;
    }

    // Map MCP actions to backend actions. Volume actions divert to the volume
    // path, which routes differently from transport.
    let backend_action = match args.action.as_str() {
        "play" => "play",
        "pause" => "pause",
        "stop" => "stop",
        "playpause" | "play_pause" => "play_pause",
        "next" => "next",
        "previous" | "prev" => "previous",
        "volume_set" => {
            if let Some(v) = args.value {
                return set_volume(state, &args.zone_id, v, false).await;
            }
            // `value` is optional in the schema because volume_up/down default
            // it; volume_set cannot, so this is a per-action requirement the
            // input schema cannot express. The envelope names the parameter and
            // its range, which the prose already did — now machine-readably.
            return Envelope::write("hifi_control", "volume_absolute")
                .param("zone_id", &*args.zone_id)
                .param("action", "volume_set")
                .scope(
                    Scope::for_zone(
                        state,
                        &args.zone_id,
                        ZoneTarget::classify(&args.zone_id).provider(),
                    )
                    .await,
                )
                .refused(
                    "volume_set requires a value (0-100, or dB for HQPlayer)",
                    Refusal::invalid_parameter(
                        "value",
                        &["0-100", "HQPlayer dB"],
                        "action='volume_set' sets an absolute level and has no default. \
                         Use volume_up or volume_down for a relative change.",
                    ),
                );
        }
        "volume_up" => {
            let delta = args.value.unwrap_or(DEFAULT_VOLUME_DELTA);
            return set_volume(state, &args.zone_id, delta, true).await;
        }
        "volume_down" => {
            let delta = args.value.unwrap_or(DEFAULT_VOLUME_DELTA);
            // Negated: the same relative call, opposite direction.
            return set_volume(state, &args.zone_id, -delta, true).await;
        }
        "repeat_off" | "repeat_context" | "repeat_track" | "shuffle_on" | "shuffle_off" => {
            args.action.as_str()
        }
        // Validated after the capability gate below, so a provider that cannot
        // seek is refused by name whatever `value` says.
        "seek" => "seek",
        // Refuse rather than forward if the standard action list gains an entry
        // without a matching dispatch arm.
        _ => return unknown_action(state, &args.zone_id, &args.action, CONTROL_ACTIONS).await,
    };

    let seek_value = if backend_action == "seek" {
        args.seconds.map(f64::from).or(args.value)
    } else {
        None
    };
    // `operation` is the normalized backend action, so `prev` reports as
    // `previous` and `playpause` as `play_pause`.
    let env = Envelope::write("hifi_control", backend_action)
        .param("zone_id", &*args.zone_id)
        .param("action", &*args.action);

    if let Some(capability) = mode_capability(backend_action) {
        if !matches!(
            support(target, capability),
            crate::mcp::capabilities::Support::Supported
        ) {
            return refuse_zone(state, env, &args.zone_id, target, capability).await;
        }
    }

    let mut seek_position = None;
    if backend_action == "seek" {
        match parse_seek_position(seek_value) {
            Ok(position) => seek_position = Some(position),
            Err(detail) => {
                return env
                    .scope(Scope::for_zone(state, &args.zone_id, target.provider()).await)
                    .refused(
                        "seek requires a value: a finite, non-negative position in seconds",
                        Refusal::invalid_parameter("value", &["seconds >= 0"], detail),
                    );
            }
        }
    }
    let env = match (args.seconds, seek_position) {
        (Some(seconds), Some(_)) => env.param("seconds", seconds),
        (None, Some(position)) => env.param("value", position),
        (_, None) => env,
    };

    let route = target.for_transport();
    if let TransportRoute::Refused(refused) = route {
        let capability = if backend_action == "next" || backend_action == "previous" {
            Capability::TransportSkip
        } else {
            Capability::Transport
        };
        return refuse_zone(state, env, &args.zone_id, refused, capability).await;
    }

    let result = match route {
        TransportRoute::Lms => match lms_runtime_command_from_action(backend_action, None) {
            Ok(command) => dispatch_lms_runtime_command(state, &args.zone_id, command).await,
            Err(error) => Err(error),
        },
        TransportRoute::OpenHome => {
            match renderer_runtime_command_from_action(backend_action, None) {
                Ok(command) => {
                    dispatch_openhome_runtime_command(state, &args.zone_id, command).await
                }
                Err(error) => Err(error),
            }
        }
        TransportRoute::Upnp => match renderer_runtime_command_from_action(backend_action, None) {
            Ok(command) => dispatch_upnp_runtime_command(state, &args.zone_id, command).await,
            Err(error) => Err(error),
        },
        TransportRoute::Roon => {
            let command = match seek_position {
                Some(position) => Ok(Command::Seek { position }),
                None => renderer_runtime_command_from_action(backend_action, None),
            };
            match command {
                Ok(command) => dispatch_roon_runtime_command(state, &args.zone_id, command).await,
                Err(error) => Err(error),
            }
        }
        TransportRoute::AppleMusic | TransportRoute::Spotify | TransportRoute::MusicAssistant => {
            dispatch_adapter_command(
                state,
                target.label(),
                &args.zone_id,
                transport_command(backend_action),
            )
            .await
        }
        // Handled above; kept exhaustive rather than caught by a wildcard so a
        // new route variant fails to compile instead of falling through.
        TransportRoute::Refused(_) => unreachable_refused(),
        // `handle_control` returns through `handle_hqplayer_control` for every
        // `ZoneTarget::HqPlayer` zone id before this match is ever reached.
        TransportRoute::HqPlayer => unreachable_refused(),
    };

    // One aggregator snapshot serves both `scope.zone_name` and `observed`, so
    // the two cannot describe different moments. It is taken after the command,
    // which is what makes it a read-back rather than a guess — `set_volume` does
    // the same for the same reason, at the cost of a second read there because
    // its refusal path needs a scope before any command runs.
    let observed = Observed::from_aggregator(state, &args.zone_id).await;
    let scope = Scope {
        // Identification, not route. Since #398 the two agree for every id that
        // reaches an adapter, because nothing unplaceable does any more.
        provider: target.provider(),
        zone_id: Some(args.zone_id.clone()),
        zone_name: observed.as_ref().map(|o| o.zone.zone_name.clone()),
    };
    let env = env.scope(scope);

    match result {
        Ok(()) => {
            // Report the observed state back, so the model does not have to
            // follow every command with hifi_now_playing.
            match observed {
                Some(observed) => {
                    // The text renders the payload struct, so its key order is
                    // declaration order; `observed.zone` goes through `to_value`
                    // and is alphabetical. Equal as JSON, different bytes — see
                    // the envelope module docs.
                    let json = serde_json::to_string_pretty(&observed.zone)
                        .unwrap_or_else(|_| "{}".to_string());
                    let text = format!(
                        "Action '{}' executed.\n\nCurrent state:\n{}",
                        args.action, json
                    );
                    Ok(env.observed(Some(observed)).text_result(text))
                }
                None => Ok(env.text_result(format!("Action '{}' executed.", args.action))),
            }
        }
        Err(e) => env.failed(format!("Control error: {}", e)),
    }
}

/// These settings belong to the player, never a bridge-side scheduler. Roon
/// needs the direct session even when its extension owns ordinary transport.
async fn playback_setting(
    state: &AppState,
    target: ZoneTarget,
    args: &HifiControlTool,
) -> Result<CallToolResult, CallToolError> {
    let action = args.action.as_str();
    let zone = args.zone_id.as_str();
    let envelope = || async {
        let env = if action.starts_with("set_") {
            Envelope::write("hifi_control", action)
        } else {
            Envelope::read("hifi_control", action)
        };
        env.param("zone_id", zone)
            .param("action", action)
            .scope(Scope::for_zone(state, zone, target.provider()).await)
    };
    let invalid = |key, detail: &str| Refusal::invalid_parameter(key, &[], detail);
    let mut params = match action {
        "set_sleep_timer" => {
            let Some(minutes @ 0..=720) = args.minutes else {
                let detail =
                    "Pass 1–720 whole minutes to start or restart the timer, or 0 to cancel.";
                return envelope().await.refused(detail, invalid("minutes", detail));
            };
            json!({"minutes":minutes})
        }
        "set_crossfade" => {
            let Some(seconds) = args
                .seconds
                .filter(|s| target != ZoneTarget::Roon || *s <= 30)
            else {
                let detail = "Pass whole seconds up to the room's max_seconds (30 on Roon), or 0 to disable.";
                return envelope().await.refused(detail, invalid("seconds", detail));
            };
            json!({"seconds":seconds})
        }
        _ => json!({}),
    };
    if target == ZoneTarget::Roon {
        return crate::music_actions::native(state, "hifi_control", action, zone, action, params)
            .await;
    }
    let env = envelope()
        .await
        .param_opt("seconds", params["seconds"].as_u64())
        .param_opt("minutes", params["minutes"].as_u64());
    let unavailable = |detail: &str| Refusal::ProviderLimitation {
        operation: action.into(),
        alternatives: vec!["hifi_capabilities".into()],
        detail: detail.into(),
    };
    if target != ZoneTarget::Lms {
        let detail = "Playback settings require a direct Roon or LMS zone.";
        return env.refused(detail, unavailable(detail));
    }
    if state.aggregator.get_zone(zone).await.is_none() {
        let detail = "Unknown LMS zone; call hifi_zones.";
        return env.refused(
            detail,
            Refusal::UnknownTarget {
                parameter: "zone_id",
                discover_with: "hifi_zones",
                detail: detail.into(),
            },
        );
    }
    params["zone_id"] = json!(zone);
    match state
        .adapter_registry
        .library_content("lms", action, &params)
        .await
    {
        Ok(data) => Ok(env.json_result(&data)),
        Err(e) => match e.downcast_ref::<crate::adapters::lms::CrossfadeLimit>() {
            Some(limit) if limit.0 == 0 => {
                let detail = "Crossfade is unavailable on this player or sync group.";
                env.refused(detail, unavailable(detail))
            }
            Some(_) => env.refused(&e, invalid("seconds", &e.to_string())),
            None => env.failed(format!("Control error: {e}")),
        },
    }
}

/// Roon's extension and LMS both support one-setting writes with readback.
/// Only a temporary Roon session has no registered extension to do this.
async fn handle_modes(
    state: &AppState,
    target: ZoneTarget,
    args: &HifiControlTool,
) -> Result<CallToolResult, CallToolError> {
    let action = args.action.as_str();
    let zone = args.zone_id.as_str();
    let scope = Scope::for_zone(state, zone, target.provider()).await;
    let known_zone = scope.zone_name.is_some();
    let mut env = if action == "status" {
        Envelope::read("hifi_control", "zone_status")
    } else {
        Envelope::write("hifi_control", action)
    }
    .scope(scope)
    .param("zone_id", zone)
    .param("action", action);
    if !known_zone && target == ZoneTarget::Lms {
        let detail = "Unknown LMS zone; call hifi_zones.";
        return env.refused(
            detail,
            Refusal::UnknownTarget {
                parameter: "zone_id",
                discover_with: "hifi_zones",
                detail: detail.into(),
            },
        );
    }

    let mut params = json!({});
    let operation = match action {
        "status" => "zone_status",
        "seek" => {
            let position = match parse_seek_position(args.seconds.map(f64::from).or(args.value)) {
                Ok(position) => position,
                Err(detail) => {
                    return env.refused(
                        "seek requires a finite, non-negative position in seconds",
                        Refusal::invalid_parameter("value", &["seconds >= 0"], detail),
                    );
                }
            };
            env = match args.seconds {
                Some(seconds) => env.param("seconds", seconds),
                None => env.param("value", position),
            };
            params["seconds"] = json!(position);
            "seek"
        }
        "set_repeat" | "repeat_off" | "repeat_context" | "repeat_track" => {
            let mode = match action {
                "repeat_off" => "off",
                "repeat_context" => "all",
                "repeat_track" => "one",
                _ => match args.mode.as_deref() {
                    Some(mode @ ("off" | "all" | "one")) => mode,
                    _ => {
                        return env.refused(
                            "Repeat mode must be off, all (queue), or one (track).",
                            Refusal::invalid_parameter(
                                "mode",
                                &["off", "all", "one"],
                                "Pass a repeat mode.",
                            ),
                        );
                    }
                },
            };
            env = env.param("mode", mode);
            params["mode"] = json!(mode);
            "set_repeat"
        }
        "set_shuffle" | "shuffle_on" | "shuffle_off" | "set_auto_radio" => {
            let enabled = match action {
                "shuffle_on" => true,
                "shuffle_off" => false,
                _ => match args.enabled {
                    Some(enabled) => enabled,
                    None => {
                        return env.refused(
                            format!("{action} requires enabled (true or false)."),
                            Refusal::invalid_parameter(
                                "enabled",
                                &["true", "false"],
                                "Pass a boolean.",
                            ),
                        );
                    }
                },
            };
            env = env.param("enabled", enabled);
            params["enabled"] = json!(enabled);
            if action == "set_auto_radio" {
                action
            } else {
                "set_shuffle"
            }
        }
        _ => return unknown_action(state, zone, action, CONTROL_ACTIONS).await,
    };
    let (provider, operation) = if target == ZoneTarget::Roon {
        if let Some(epoch) = state.aggregator.temporary_roon_epoch().await {
            return crate::music_actions::native_at_epoch(
                state,
                "hifi_control",
                if action == "status" {
                    operation
                } else {
                    action
                },
                zone,
                operation,
                params,
                Some(epoch),
            )
            .await;
        }
        if operation == "zone_status" {
            ("roon", operation)
        } else {
            params["action"] = json!(operation);
            ("roon", "zone_setting")
        }
    } else {
        ("lms", operation)
    };
    params["zone_id"] = json!(zone);
    match state
        .adapter_registry
        .library_content(provider, operation, &params)
        .await
    {
        Ok(data) => Ok(env.json_result(&data)),
        Err(error) => env.failed(format!("Control error: {error}")),
    }
}

/// The action vocabulary a direct HQPlayer zone accepts through `hifi_control`.
///
/// A superset of [`CONTROL_ACTIONS`]. `stop` and `mute` are additions #328
/// wires for HQPlayer specifically: `HqpAdapter` has a working call for each
/// (`stop`, `volume_mute` — `src/adapters/hqplayer.rs`). `seek` is in both lists
/// since #740: the shared path gates it on `Capability::Seek`, so providers that
/// cannot seek refuse it by name, while HQPlayer keeps this dispatch.
const HQPLAYER_CONTROL_ACTIONS: &[&str] = &[
    "play",
    "pause",
    "playpause",
    "play_pause",
    "next",
    "previous",
    "prev",
    "stop",
    "seek",
    "mute",
    "volume_set",
    "volume_up",
    "volume_down",
];

/// `hifi_control` for a direct HQPlayer zone (`hqplayer:<instance_name>`).
///
/// Its own dispatch rather than a branch inside the shared match above, for two
/// reasons #328 could not fold into it:
///
/// - The zone id names an `HqpInstanceManager` instance, not one of the shared
///   providers' single shared adapter — resolution is a name lookup, not a
///   route.
/// - The action vocabulary is wider ([`HQPLAYER_CONTROL_ACTIONS`]), and volume
///   is decimal-dB clamped to the zone's own observed range rather than an
///   integer clamped to 0-100.
///
/// All direct HQPlayer surfaces use the same dispatcher. It validates against
/// aggregator-owned state, executes the native command, then performs a coherent
/// readback into the aggregator before reporting success.
pub(crate) async fn handle_hqplayer_control(
    state: &AppState,
    args: HifiControlTool,
) -> Result<CallToolResult, CallToolError> {
    if !HQPLAYER_CONTROL_ACTIONS.contains(&args.action.as_str()) {
        return unknown_action(state, &args.zone_id, &args.action, HQPLAYER_CONTROL_ACTIONS).await;
    }

    let env = Envelope::write("hifi_control", hqplayer_operation(&args.action))
        .param("zone_id", &*args.zone_id)
        .param("action", &*args.action)
        .scope(Scope::for_zone(state, &args.zone_id, Provider::HqPlayer).await);

    let instance_name = args
        .zone_id
        .strip_prefix("hqplayer:")
        .unwrap_or(&args.zone_id);
    let dispatch_action = match args.action.as_str() {
        "volume_set" => "volume",
        other => other,
    };
    let resolved_value = match args.action.as_str() {
        "volume_up" | "volume_down" => Some(args.value.unwrap_or(DEFAULT_VOLUME_DELTA)),
        "seek" => args.seconds.map(f64::from).or(args.value),
        _ => args.value,
    };
    let env = match (args.action.as_str(), args.seconds, resolved_value) {
        ("seek", Some(seconds), _) => env.param("seconds", seconds),
        (_, _, Some(value)) => env.param("value", value),
        _ => env,
    };

    match dispatch_hqplayer_action(
        state,
        &args.zone_id,
        instance_name,
        dispatch_action,
        resolved_value,
    )
    .await
    {
        Ok(()) => {
            // The HQPlayer dispatcher returns only after its correlated native
            // readback has committed. Return that aggregator-owned zone in the
            // same shape as every other provider, instead of merely claiming in
            // prose that a verified projection exists.
            let observed = Observed::from_aggregator(state, &args.zone_id).await;
            Ok(env.observed(observed).text_result(format!(
                "Action '{}' executed and verified state was published.",
                args.action
            )))
        }
        Err(HqpDispatchError::NotFound(message)) => env.failed(message),
        Err(HqpDispatchError::BadRequest { message, .. }) => env.refused(
            message,
            Refusal::invalid_parameter(
                "value",
                &["a value valid for the selected HQPlayer action"],
                "The action was rejected against the zone state published by the aggregator.",
            ),
        ),
        Err(HqpDispatchError::Backend(message)) => env.failed(message),
    }
}

/// The envelope's `operation` for a direct HQPlayer action — the normalized name
/// of what was asked for, same convention as `handle_control`'s `backend_action`.
fn hqplayer_operation(action: &str) -> &'static str {
    match action {
        "play" => "play",
        "pause" => "pause",
        "stop" => "stop",
        "next" => "next",
        "previous" | "prev" => "previous",
        "playpause" | "play_pause" => "play_pause",
        "seek" => "seek",
        "mute" => "mute",
        "volume_set" => "volume_absolute",
        "volume_up" | "volume_down" => "volume_relative",
        // Unreachable: every `HQPLAYER_CONTROL_ACTIONS` entry has an arm above.
        _ => "unknown_action",
    }
}

/// Refuse an action outside the accepted set.
///
/// `operation` is the literal `"unknown_action"` rather than the string the client
/// sent. Before #398, `other => other` put the unrecognised action straight into
/// `operation`, which made that field an open set and let an envelope report a verb
/// UHC does not have as though it were one.
///
/// `accepted` is a parameter rather than always [`CONTROL_ACTIONS`] because a
/// direct HQPlayer zone accepts a wider vocabulary (`stop`/`seek`/`mute`, #328) —
/// see [`HQPLAYER_CONTROL_ACTIONS`] — and the refusal should name the set that
/// actually applies to this zone, not the other four providers' set.
async fn unknown_action(
    state: &AppState,
    zone_id: &str,
    action: &str,
    accepted: &'static [&'static str],
) -> Result<CallToolResult, CallToolError> {
    Envelope::write("hifi_control", "unknown_action")
        .param("zone_id", zone_id)
        .param("action", action)
        .scope(Scope::for_zone(state, zone_id, ZoneTarget::classify(zone_id).provider()).await)
        .refused(
            format!(
                "Unknown action '{action}'. Valid actions: {}.",
                accepted.join(", ")
            ),
            Refusal::invalid_parameter(
                "action",
                accepted,
                "hifi_control's action set is closed. Until #398 an unrecognised action was \
                 forwarded to the backend, which then answered about whatever it thought you \
                 meant; now it is refused here, with the whole set.",
            ),
        )
}

/// Volume, absolute or relative, for the four zone-controlling adapters #398
/// wired here. A direct HQPlayer zone's volume goes through
/// [`handle_hqplayer_control`] instead — decimal-dB and clamped to the zone's
/// observed range, neither of which this integer-rounding path does.
async fn set_volume(
    state: &AppState,
    zone_id: &str,
    value: f64,
    relative: bool,
) -> Result<CallToolResult, CallToolError> {
    let target = ZoneTarget::classify(zone_id);
    let route = target.for_volume();
    let operation = if relative {
        "volume_relative"
    } else {
        "volume_absolute"
    };

    // OpenHome and UPnP `control` take an integer, so the value UHC sends them is
    // rounded — and `params.value` reports what was **sent**, not what was asked
    // for. That is what #395's `params` contract means ("the parameters as the
    // server resolved them"), and it is the only place a client can see that its
    // fractional value was changed.
    //
    // `round`, not the `as i32` truncation this path shipped with for one commit:
    // truncation turns `volume_up value=0.5` into a silent no-op, which is
    // precisely the class of quiet lie this issue exists to remove. Rounding
    // still loses a delta below 0.5 in absolute terms — stated rather than hidden,
    // because `params.value` will report the `0` that was sent.
    let integer_volume = value.round() as i32;
    let env = Envelope::write("hifi_control", operation).param("zone_id", zone_id);
    let env = match route {
        VolumeRoute::OpenHome | VolumeRoute::Upnp => env.param("value", integer_volume),
        // Nothing is sent on a refusal, so the client's resolved request is the
        // honest value to report.
        VolumeRoute::AppleMusic
        | VolumeRoute::Spotify
        | VolumeRoute::MusicAssistant
        | VolumeRoute::Lms
        | VolumeRoute::Roon
        | VolumeRoute::HqPlayer
        | VolumeRoute::Refused(_) => env.param("value", value),
    };

    if let VolumeRoute::Refused(refused) = route {
        return refuse_zone(state, env, zone_id, refused, Capability::Volume).await;
    }

    let result = match route {
        VolumeRoute::Lms => {
            let command = if relative {
                Command::VolumeRelative {
                    delta: value as f32,
                    output_id: None,
                }
            } else {
                Command::VolumeAbsolute {
                    value: value as f32,
                    output_id: None,
                }
            };
            dispatch_lms_runtime_command(state, zone_id, command).await
        }
        VolumeRoute::Roon => {
            let command = if relative {
                Command::VolumeRelative {
                    delta: value as f32,
                    output_id: None,
                }
            } else {
                Command::VolumeAbsolute {
                    value: value as f32,
                    output_id: None,
                }
            };
            dispatch_roon_runtime_command(state, zone_id, command).await
        }
        // #398. Both adapters clamp to 0-100 themselves — `vol_abs` clamps the
        // level, `vol_rel` clamps the sum — and both take an integer, which is
        // what the HTTP path has always passed them (`POST /openhome/control`
        // deserializes `value` as an integer). So this reaches the adapter
        // identically to how the web UI does.
        VolumeRoute::OpenHome => {
            let command = if relative {
                Command::VolumeRelative {
                    delta: integer_volume as f32,
                    output_id: None,
                }
            } else {
                Command::VolumeAbsolute {
                    value: integer_volume as f32,
                    output_id: None,
                }
            };
            dispatch_openhome_runtime_command(state, zone_id, command).await
        }
        VolumeRoute::Upnp => {
            let command = if relative {
                Command::VolumeRelative {
                    delta: integer_volume as f32,
                    output_id: None,
                }
            } else {
                Command::VolumeAbsolute {
                    value: integer_volume as f32,
                    output_id: None,
                }
            };
            dispatch_upnp_runtime_command(state, zone_id, command).await
        }
        VolumeRoute::AppleMusic | VolumeRoute::Spotify | VolumeRoute::MusicAssistant => {
            dispatch_adapter_command(
                state,
                target.label(),
                zone_id,
                if relative {
                    AdapterCommand::VolumeRelative(integer_volume)
                } else {
                    AdapterCommand::VolumeAbsolute(integer_volume)
                },
            )
            .await
        }
        VolumeRoute::Refused(_) => unreachable_refused(),
        // `handle_control` returns through `handle_hqplayer_control` for every
        // `ZoneTarget::HqPlayer` zone id before this function is ever called.
        VolumeRoute::HqPlayer => unreachable_refused(),
    };

    let env = env.scope(Scope::for_zone(state, zone_id, target.provider()).await);

    match result {
        Ok(()) => {
            // Volume is a write with a read-back, same as transport: `accepted`,
            // never `ok`. The frozen text says only "adjusted"/"set", which is
            // exactly the ambiguity #221 reported; `observed.zone.volume` is the
            // level the aggregator now holds.
            let observed = Observed::from_aggregator(state, zone_id).await;
            Ok(env.observed(observed).text_result(format!(
                "Volume {}",
                if relative { "adjusted" } else { "set" }
            )))
        }
        Err(e) => env.failed(format!("Volume error: {}", e)),
    }
}

fn transport_command(action: &str) -> AdapterCommand {
    match action {
        "play" => AdapterCommand::Play,
        "pause" => AdapterCommand::Pause,
        "play_pause" => AdapterCommand::PlayPause,
        "stop" => AdapterCommand::Stop,
        "next" => AdapterCommand::Next,
        "previous" => AdapterCommand::Previous,
        "repeat_off" => AdapterCommand::SetRepeat(crate::bus::RepeatMode::Off),
        "repeat_context" => AdapterCommand::SetRepeat(crate::bus::RepeatMode::All),
        "repeat_track" => AdapterCommand::SetRepeat(crate::bus::RepeatMode::One),
        "shuffle_on" => AdapterCommand::SetShuffle(true),
        "shuffle_off" => AdapterCommand::SetShuffle(false),
        _ => unreachable!("validated transport action: {action}"),
    }
}

fn mode_capability(action: &str) -> Option<Capability> {
    match action {
        "repeat_off" | "repeat_context" | "repeat_track" => Some(Capability::RepeatMode),
        "shuffle_on" | "shuffle_off" => Some(Capability::ShuffleMode),
        "seek" => Some(Capability::Seek),
        _ => None,
    }
}

/// The position a `seek` asks for: required, finite and non-negative, the same
/// rule `control_roon` applies on `/control`.
fn parse_seek_position(value: Option<f64>) -> Result<f64, &'static str> {
    match value {
        None => Err("action='seek' needs `value`: the absolute position in seconds."),
        Some(v) if v.is_finite() && v >= 0.0 => Ok(v),
        Some(_) => Err("`value` must be a finite, non-negative number of seconds."),
    }
}

#[cfg(test)]
mod seek_tests {
    use super::parse_seek_position;

    #[test]
    fn seek_position_must_be_finite_and_non_negative() {
        assert_eq!(parse_seek_position(Some(0.0)), Ok(0.0));
        assert_eq!(parse_seek_position(Some(42.5)), Ok(42.5));
        assert!(parse_seek_position(None).is_err());
        assert!(parse_seek_position(Some(-1.0)).is_err());
        assert!(parse_seek_position(Some(f64::NAN)).is_err());
        assert!(parse_seek_position(Some(f64::INFINITY)).is_err());
    }
}

async fn dispatch_adapter_command(
    state: &AppState,
    prefix: &str,
    zone_id: &str,
    command: AdapterCommand,
) -> anyhow::Result<()> {
    let response = state
        .adapter_registry
        .command(prefix, zone_id, command)
        .await?;
    if response.success {
        Ok(())
    } else {
        anyhow::bail!(response
            .error
            .unwrap_or_else(|| format!("{prefix} adapter rejected command")))
    }
}

/// Refuse a zone id that has no path for this capability.
///
/// Two cases, and the difference is the whole point of #398:
///
/// - **A recognised provider with nothing wired** (`hqplayer:`) is `unsupported`
///   with the classification [`crate::mcp::capabilities`] gives it, so the refusal
///   and the capability report agree by construction.
/// - **An id UHC cannot place** is `invalid`: no provider was identified, so no
///   claim about a provider can be made, and the client's zone id is what needs
///   fixing.
async fn refuse_zone(
    state: &AppState,
    env: Envelope,
    zone_id: &str,
    target: ZoneTarget,
    capability: Capability,
) -> Result<CallToolResult, CallToolError> {
    let env = env.scope(Scope::for_zone(state, zone_id, target.provider()).await);

    match target.prefix() {
        // A real provider. Ask the capability model, never restate it here.
        Some(_) => {
            let state_of = support(target, capability);
            let alternatives = TRANSPORT_ACTIONS
                .iter()
                .map(|a| format!("hifi_control action={a}"))
                .collect();
            match state_of.refusal(capability, alternatives) {
                Some(refusal) => {
                    let detail = state_of.evidence().unwrap_or_default();
                    env.refused(
                        format!(
                            "{} zones are not controllable from MCP yet: {detail} \
                             hifi_capabilities reports what each provider supports.",
                            target.label()
                        ),
                        refusal,
                    )
                }
                // Unreachable: a route only refuses where the capability model
                // records a gap, and
                // `every_supported_capability_reaches_that_providers_own_adapter`
                // proves the converse. Reported as a backend error rather than
                // invented as a provider limit.
                None => env.failed(format!(
                    "No control path for {zone_id}, though {} reports this capability as \
                     supported. This is a UHC routing bug.",
                    target.label()
                )),
            }
        }
        // Not placeable at all.
        None => env.refused(
            unplaceable_zone_text(zone_id, target),
            unplaceable_zone_refusal(target),
        ),
    }
}

/// The `Refused` arms are handled before the dispatch match, and the compiler
/// cannot see that. Returning an error rather than panicking keeps `src/lib.rs`'s
/// crate-wide `deny(clippy::panic)` intact and, if the invariant ever breaks,
/// produces a diagnosable message instead of a crashed request.
fn unreachable_refused() -> anyhow::Result<()> {
    anyhow::bail!(
        "internal routing error: a refused zone reached command dispatch. This is a UHC bug; \
         hifi_capabilities reports the intended routing."
    )
}
