//! Shared HTTP/MCP music operations. Capability lists describe currently routable
//! commands, not every operation a provider protocol could support.
mod catalog;
pub mod discovery;
pub mod domains;
mod lists;
mod lms_favorites;
mod lyrion;
mod personal;
pub mod playlist;
mod references;
mod transport;

use crate::{
    adapters::roon::{
        native::{playback::QueueOutcomeUnknown, Handle, Request},
        supplemental::RoonSupplementalObservation,
    },
    api::AppState,
    bus::runtime::CommandDeadlines,
    mcp::{
        envelope::{Envelope, Refusal, Scope},
        routing::ZoneTarget,
    },
};
use anyhow::{Context, Result};
use rust_mcp_sdk::schema::{schema_utils::CallToolError, CallToolResult};
use serde_json::Value;
use tokio::time::{Duration, Instant};

fn text(args: &Value, key: &str) -> Result<String> {
    Ok(args[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .with_context(|| format!("expected nonempty {key}"))?
        .to_owned())
}
fn flag(args: &Value, key: &str) -> Result<bool> {
    args[key]
        .as_bool()
        .with_context(|| format!("expected boolean {key}"))
}
fn number(args: &Value, key: &str, default: u32) -> Result<u32> {
    match args.get(key) {
        None => Ok(default),
        Some(v) => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .with_context(|| format!("invalid {key}")),
    }
}
fn handle(args: &Value, key: &str) -> Result<Handle> {
    Handle::from_item(&args[key]).with_context(|| format!("expected {key} from a recent result"))
}

type Builder = fn(&str, &str, &Value) -> Result<Request>;
struct Family {
    read: &'static [&'static str],
    write: &'static [&'static str],
    help: &'static str,
    build: Builder,
}
macro_rules! family {
    ($m:ident) => {
        Family {
            read: $m::READ,
            write: $m::WRITE,
            help: $m::HELP,
            build: $m::build,
        }
    };
}
const FAMILIES: &[Family] = &[
    family!(personal),
    family!(catalog),
    family!(transport),
    family!(lists),
];

struct DirectAccess {
    epoch: u64,
    temporary: bool,
    writes: bool,
}

async fn ready(state: &AppState, zone: &str) -> Option<DirectAccess> {
    if !zone.starts_with("roon:") || state.reliable_commands.is_none() {
        return None;
    }
    match state.aggregator.roon_supplemental().await {
        Some(RoonSupplementalObservation::Ready {
            epoch,
            temporary,
            writes_enabled,
            ..
        }) => Some(DirectAccess {
            epoch,
            temporary,
            writes: writes_enabled,
        }),
        _ => None,
    }
}

/// Whether `token` is a Roon catalog or streaming ref minted for `zone`.
pub(crate) fn is_catalog_ref(token: &str, zone: &str) -> bool {
    references::is_sealed(token, zone)
}

pub(crate) async fn native(
    state: &AppState,
    tool: &'static str,
    operation: &str,
    zone: &str,
    action: &str,
    args: Value,
) -> Result<CallToolResult, CallToolError> {
    native_at_epoch(state, tool, operation, zone, action, args, None).await
}

pub(crate) async fn native_at_epoch(
    state: &AppState,
    tool: &'static str,
    operation: &str,
    zone: &str,
    action: &str,
    mut args: Value,
    epoch: Option<u64>,
) -> Result<CallToolResult, CallToolError> {
    let target = ZoneTarget::classify(zone);
    let family = FAMILIES
        .iter()
        .find(|f| f.read.contains(&action) || f.write.contains(&action));
    let write = family.is_some_and(|f| f.write.contains(&action));
    let env = if write {
        Envelope::write(tool, operation)
    } else {
        Envelope::read(tool, operation)
    }
    .param("zone_id", zone)
    .param_opt("minutes", args.get("minutes").and_then(Value::as_u64))
    .param_opt("seconds", args.get("seconds").and_then(Value::as_u64))
    .param_opt(
        "action",
        crate::mcp::tools::declared_params(tool)
            .contains(&"action")
            .then_some(match (tool, operation) {
                ("hifi_queue", op) => op.strip_prefix("queue_").unwrap_or(op),
                ("hifi_control", "zone_status") => "status",
                ("hifi_control", "play_pause") => "playpause",
                _ => operation,
            }),
    )
    .scope(Scope::for_zone(state, zone, target.provider()).await);
    if state.aggregator.get_zone(zone).await.is_none() {
        let detail = "Unknown zone; call hifi_zones";
        return env.refused(
            detail,
            Refusal::UnknownTarget {
                parameter: "zone_id",
                discover_with: "hifi_zones",
                detail: detail.into(),
            },
        );
    }
    let Some(family) = family else {
        return env.refused(
            "Unknown music action",
            Refusal::invalid_parameter("action", &[], "Discover actions for this zone"),
        );
    };
    let Some(((gateway, raw), access)) = state
        .reliable_commands
        .as_ref()
        .zip(zone.strip_prefix("roon:"))
        .zip(ready(state, zone).await)
        .filter(|(_, access)| {
            !write || access.writes || (access.temporary && domains::temporary_write(tool, action))
        })
    else {
        let detail = "Action unavailable for this zone or disabled by its owner";
        return env.refused(
            detail,
            Refusal::ProviderLimitation {
                operation: action.to_owned(),
                alternatives: vec!["hifi_capabilities".into()],
                detail: detail.into(),
            },
        );
    };
    if let Some(fields) = args.as_object_mut() {
        fields.retain(|_, v| !v.is_null());
    }
    let request = match references::resolve(&mut args, zone)
        .and_then(|()| (family.build)(action, raw, &args))
    {
        Ok(req) if req.is_write() == write => req,
        Ok(_) => {
            return env.refused(
                "Action classification mismatch",
                Refusal::backend_error("Action classification mismatch"),
            )
        }
        // The tool checked its other fields already, so only a ref can fail here.
        Err(e) if tool == "hifi_play_ref" => {
            return env.refused(
                &e,
                Refusal::UnknownTarget {
                    parameter: "ref",
                    discover_with: "hifi_search",
                    detail: format!("{e}. Search again and use the new ref; never edit a ref."),
                },
            )
        }
        Err(e) => {
            return env.refused(
                &e,
                Refusal::invalid_parameter(
                    if crate::mcp::tools::declared_params(tool).contains(&"action") {
                        "action"
                    } else {
                        "zone_id"
                    },
                    &[family.help],
                    e.to_string(),
                ),
            )
        }
    };
    let now = Instant::now();
    let deadlines = CommandDeadlines {
        dispatch_by: now + Duration::from_secs(2),
        confirm_by: now + Duration::from_secs(20),
    };
    match gateway
        .request_roon_at_epoch(
            &state.aggregator,
            request,
            deadlines,
            Some(epoch.unwrap_or(access.epoch)),
        )
        .await
        .and_then(|mut response| {
            // Expose only the requested setting, with the same shape on
            // read and confirmed write.
            let data = &mut response.data;
            match action {
                "sleep_timer" | "crossfade" => {
                    let key = if action == "sleep_timer" {
                        "sleep"
                    } else {
                        "crossfade"
                    };
                    Ok(serde_json::json!({(key): data[key]}))
                }
                "set_sleep_timer" | "set_crossfade" => {
                    let key = if action == "set_sleep_timer" {
                        "sleep"
                    } else {
                        "crossfade"
                    };
                    Ok(serde_json::json!({"status":data["status"], (key): data["settings"][key]}))
                }
                _ => {
                    references::publish(data, zone)?;
                    Ok(response.data)
                }
            }
        }) {
        Ok(data) => Ok(env.json_result(&data)),
        Err(e) if e.is::<QueueOutcomeUnknown>() => env.refused(
            &e,
            Refusal::OutcomeUnknown {
                detail: e.to_string(),
            },
        ),
        Err(e) => env.refused(&e, Refusal::backend_error(e.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unambiguous_actions() {
        let mut seen = std::collections::HashSet::new();
        for f in FAMILIES {
            for action in f.read.iter().chain(f.write) {
                assert!(seen.insert(action), "ambiguous action {action}");
            }
        }
    }
}
