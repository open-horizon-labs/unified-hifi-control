//! Shared HTTP/MCP music operations. Capability lists describe currently routable
//! commands, not every operation a provider protocol could support.
mod catalog;
mod lists;
mod personal;
mod references;
mod standard;
mod transport;

use crate::{
    adapters::roon::{
        native::{Handle, Request},
        supplemental::RoonSupplementalObservation,
    },
    api::AppState,
    bus::runtime::CommandDeadlines,
    mcp::{
        capabilities::provider_capabilities,
        envelope::{Envelope, Refusal, Scope},
        routing::ZoneTarget,
    },
};
use anyhow::{ensure, Context, Result};
use rust_mcp_sdk::{
    macros::{mcp_tool, JsonSchema},
    schema::{schema_utils::CallToolError, CallToolResult},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::time::{Duration, Instant};

#[mcp_tool(
    name = "hifi_music",
    description = "Extended music controls. Discover actions and arguments per zone.",
    read_only_hint = false,
    destructive_hint = true,
    open_world_hint = true
)]
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HifiMusicTool {
    /// From hifi_zones.
    pub zone_id: String,
    /// capabilities first.
    pub action: String,
    /// JSON object as text.
    pub args_json: Option<String>,
}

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

fn parse(input: Option<&str>, zone: &str) -> Result<Value> {
    let raw = input.unwrap_or("{}");
    ensure!(raw.len() <= 65536, "arguments exceed 64 KiB");
    let mut value: Value = serde_json::from_str(raw)?;
    ensure!(value.is_object(), "expected an object");
    references::resolve(&mut value, zone)?;
    Ok(value)
}

pub async fn handle_music(
    state: &AppState,
    args: HifiMusicTool,
) -> Result<CallToolResult, CallToolError> {
    let zone = &args.zone_id;
    let target = ZoneTarget::classify(zone);
    let action = args.action.as_str();
    let family = FAMILIES
        .iter()
        .find(|f| f.read.contains(&action) || f.write.contains(&action));
    let write = family.is_some_and(|f| f.write.contains(&action));
    let env = if write {
        Envelope::write("hifi_music", action)
    } else {
        Envelope::read("hifi_music", action)
    }
    .param("zone_id", zone.as_str())
    .param("action", action)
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
    let ready = if matches!(target, ZoneTarget::Roon) && state.reliable_commands.is_some() {
        match state.aggregator.roon_supplemental().await {
            Some(RoonSupplementalObservation::Ready { writes_enabled, .. }) => Some(writes_enabled),
            _ => None,
        }
    } else {
        None
    };
    let (mut read, mut writes) = standard::available(target);
    let native = family.is_some() && ready.is_some_and(|allowed| !write || allowed);
    if action == "capabilities" {
        let mut guide = vec![standard::HELP];
        if let Some(enabled) = ready {
            for f in FAMILIES {
                read.extend_from_slice(f.read);
                if enabled {
                    writes.extend_from_slice(f.write)
                }
                guide.push(f.help)
            }
        }
        read.sort_unstable();
        read.dedup();
        writes.sort_unstable();
        writes.dedup();
        return Ok(env.json_result(&json!({"standard_tools":provider_capabilities(target),"read":read,"write":writes,"guide":guide})));
    }
    if !native && (read.contains(&action) || writes.contains(&action)) {
        return standard::dispatch(state, &args).await;
    }
    let Some(family) = family else {
        return env.refused(
            "Unknown music action",
            Refusal::invalid_parameter(
                "action",
                &["capabilities"],
                "Discover actions for this zone",
            ),
        );
    };
    let Some((gateway, raw)) = state
        .reliable_commands
        .as_ref()
        .zip(zone.strip_prefix("roon:"))
        .filter(|_| ready.is_some_and(|allowed| !write || allowed))
    else {
        let detail = "Action unavailable for this zone or disabled by its owner";
        return env.refused(
            detail,
            Refusal::ProviderLimitation {
                operation: action.to_owned(),
                alternatives: vec!["hifi_music action=capabilities".into()],
                detail: detail.into(),
            },
        );
    };
    let request = match parse(args.args_json.as_deref(), zone)
        .and_then(|v| (family.build)(action, raw, &v))
    {
        Ok(req) if req.is_write() == write => req,
        Ok(_) => {
            return env.refused(
                "Action classification mismatch",
                Refusal::backend_error("Action classification mismatch"),
            )
        }
        Err(e) => {
            return env.refused(
                &e,
                Refusal::invalid_parameter("args_json", &[family.help], e.to_string()),
            )
        }
    };
    let now = Instant::now();
    let deadlines = CommandDeadlines {
        dispatch_by: now + Duration::from_secs(2),
        confirm_by: now + Duration::from_secs(20),
    };
    match gateway
        .request_roon_native(&state.aggregator, request, deadlines)
        .await
        .and_then(|mut response| {
            references::publish(&mut response.data, zone)?;
            Ok(response.data)
        }) {
        Ok(data) => Ok(env.json_result(&data)),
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
