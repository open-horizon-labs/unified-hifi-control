//! Zone discovery and now-playing.
//!
//! Read-only. Zone discovery and basic now-playing read the aggregator; extended
//! now-playing reads the requested provider's native recording snapshot.
//!
//! Both report [`Outcome::Ok`](crate::mcp::envelope::Outcome::Ok) on success and
//! carry no `observed` block: for a read, the payload *is* the observation, and
//! duplicating it into `observed` would give a client two places to look that
//! could disagree.
//!
//! # `outcome: ok` on an empty zone list is a weaker claim than it looks
//!
//! With no adapter connected, `hifi_zones` returns `[]` and the envelope says
//! `ok`. A model may read that as "confirmed: this system has no zones" when the
//! truth is "nothing is connected yet". Today's bare `[]` is equally ambiguous,
//! so this is not a regression — but the envelope turns silence into an explicit
//! positive claim. `hifi_status` is the tool that answers "is anything
//! connected", and #398 has the per-zone capability data to qualify this
//! properly. Recorded rather than papered over with an invented field.

use crate::api::AppState;
use crate::mcp::envelope::{Envelope, Refusal, Scope};
use crate::mcp::routing::ZoneTarget;
use crate::mcp::types::{now_playing_from_zone, McpNowPlaying, McpZone};
use rust_mcp_sdk::{
    macros::{mcp_tool, JsonSchema},
    schema::{schema_utils::CallToolError, CallToolResult},
};
use serde::{Deserialize, Serialize};

/// List all available playback zones
#[mcp_tool(
    name = "hifi_zones",
    description = "List playback zones and their IDs, state, and volume.",
    read_only_hint = true
)]
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct HifiZonesTool {}

/// Get current playback state for a zone
#[mcp_tool(
    name = "hifi_now_playing",
    description = "Read track, playback state and volume. Use extended=true for details where advertised in music_actions.",
    read_only_hint = true
)]
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct HifiNowPlayingTool {
    /// Zone ID from hifi_zones.
    pub zone_id: String,
    /// True to request native track metadata (e.g. credits and genres) instead of the basic state. Default: false.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extended: Option<bool>,
}

/// The `hifi_zones` / `hifi://zones` resource payload, read straight from the
/// aggregator.
///
/// Shared by the tool and by [`crate::mcp::resources`] so the two can never
/// disagree — there is exactly one place that turns aggregator [`Zone`]s into
/// [`McpZone`]s. `tests/mcp_contract.rs::zones_resource_agrees_with_hifi_zones_tool`
/// asserts the two paths still produce the same JSON value.
///
/// [`Zone`]: crate::bus::Zone
pub async fn zones_payload(state: &AppState) -> Vec<McpZone> {
    // `visible_zones`, not `aggregator.get_zones()`: an assistant should be offered the same zones,
    // in the same order, as the web UI and the knobs. A zone the user hid is not offered here --
    // though `hifi_play` and friends still accept its ID, since hiding declutters lists rather than
    // withdrawing control (see `crate::zone_list`).
    crate::zone_list::visible_zones(state)
        .await
        .into_iter()
        .map(|z| McpZone {
            zone_id: z.zone_id,
            zone_name: z.zone_name,
            state: z.state.to_string(),
            volume: z.volume_control.as_ref().map(|v| v.value as f64),
            is_muted: z.volume_control.as_ref().map(|v| v.is_muted),
        })
        .collect()
}

/// The `hifi_now_playing` / `hifi://zones/{zone_id}` resource payload for one
/// zone, or `None` when the aggregator holds no such zone.
///
/// Used by [`crate::mcp::resources`] for the per-zone resource reader, so a
/// stale or never-existed zone id produces a proper "not found" there rather
/// than a panic or an empty success. `handle_now_playing` below reads the same
/// aggregator through the same [`now_playing_from_zone`] transform, so the two
/// cannot disagree about what a zone's state is — only about whether a missing
/// zone is reported as a resource-not-found or as an `hifi_now_playing` refusal,
/// which is deliberate: a resource URI and a tool's `zone_id` parameter warrant
/// different error shapes for the same underlying fact.
pub async fn now_playing_payload(state: &AppState, zone_id: &str) -> Option<McpNowPlaying> {
    state
        .aggregator
        .get_zone(zone_id)
        .await
        .map(now_playing_from_zone)
}

pub async fn handle_zones(state: &AppState) -> Result<CallToolResult, CallToolError> {
    let mcp_zones = zones_payload(state).await;

    // No scope: this tool spans every provider, so naming one would be a lie.
    Ok(Envelope::read("hifi_zones", "list_zones").json_result(&mcp_zones))
}

pub async fn handle_now_playing(
    state: &AppState,
    args: HifiNowPlayingTool,
) -> Result<CallToolResult, CallToolError> {
    let target = ZoneTarget::classify(&args.zone_id);
    let extended = args.extended == Some(true);
    if extended && target != ZoneTarget::Lms {
        return crate::music_actions::native(
            state,
            "hifi_now_playing",
            "get_now_playing",
            &args.zone_id,
            "now_playing",
            serde_json::json!({}),
        )
        .await;
    }
    let env =
        Envelope::read("hifi_now_playing", "get_now_playing").param("zone_id", &*args.zone_id);

    match state.aggregator.get_zone(&args.zone_id).await {
        Some(zone) => {
            let scope = Scope {
                provider: target.provider(),
                zone_id: Some(args.zone_id.clone()),
                zone_name: Some(zone.zone_name.clone()),
            };
            let env = env.scope(scope);
            if extended {
                let params = serde_json::json!({ "zone_id": args.zone_id });
                return match state
                    .adapter_registry
                    .library_content("lms", "now_playing", &params)
                    .await
                {
                    Ok(data) => Ok(env.json_result(&data)),
                    Err(error) => env.failed(error),
                };
            }
            Ok(env.json_result(&now_playing_from_zone(zone)))
        }
        // The id is echoed back so a client can tell a typo from an absent zone.
        // The envelope goes further and names the tool that lists valid ids,
        // which is the difference between a model correcting itself and retrying.
        None => {
            let detail = format!(
                "No zone with id {:?} is known to the aggregator. Call hifi_zones \
                 for the current list.",
                args.zone_id
            );
            env.scope(Scope {
                provider: target.provider(),
                zone_id: Some(args.zone_id.clone()),
                zone_name: None,
            })
            .refused(
                format!("Zone not found: {}", args.zone_id),
                Refusal::UnknownTarget {
                    parameter: "zone_id",
                    discover_with: "hifi_zones",
                    detail,
                },
            )
        }
    }
}
