//! Per-zone capability discovery (issue #398).
//!
//! One read-only tool so a client can ask what a zone supports **before** trying
//! it, instead of learning limits by failing. Every value comes from
//! [`crate::mcp::capabilities`], which derives `supported` from the routing layer
//! and cannot hand-write it.
//!
//! # Why a new tool rather than fields on `hifi_zones`
//!
//! `hifi_zones`'s human-readable text *is* its JSON payload, and
//! `tests/fixtures/mcp_tool_text.json` pins that text byte-for-byte because epic
//! #392 is additive-only. Adding a field to `McpZone` would change it. A new tool
//! adds one key to `tools/list` and leaves every existing key identical — the only
//! shape that satisfies the constraint. It is also the right shape on its own
//! merits: capability data is pre-flight, and every zone listing would otherwise
//! pay for it.
//!
//! # Why the payload has two sections
//!
//! Capability state is a function of *provider*, not of zone, so inlining ~18
//! identical entries per zone would bloat the answer and imply a per-zone
//! precision UHC does not have. `zones` names each zone's provider; `providers`
//! carries each provider's table. A single-zone query returns one of each, so the
//! join is trivial in the case a model uses most.

use crate::api::AppState;
use crate::mcp::capabilities::{
    provider_capabilities, CrossfadeSupport, McpCapabilityReport, McpCapabilityZone,
    McpProviderCapabilities, PlaybackSettings, SleepTimerSupport,
};
use crate::mcp::envelope::{Envelope, Scope};
use crate::mcp::routing::{unplaceable_zone_refusal, unplaceable_zone_text, ZoneTarget};
use crate::music_actions::domains::{extensions, MusicActions};
use futures::{stream, StreamExt};
use rust_mcp_sdk::{
    macros::{mcp_tool, JsonSchema},
    schema::{schema_utils::CallToolError, CallToolResult},
};
use serde::{Deserialize, Serialize};

/// Discover what each zone's provider can and cannot do
#[mcp_tool(
    name = "hifi_capabilities",
    description = "Provider baseline and per-zone music_actions, playback_settings, library_filters, library_sorts and has_volume_control.",
    read_only_hint = true
)]
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct HifiCapabilitiesTool {
    /// Zone ID; omit for all zones/providers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zone_id: Option<String>,
}

pub async fn handle_capabilities(
    state: &AppState,
    args: HifiCapabilitiesTool,
) -> Result<CallToolResult, CallToolError> {
    let env = Envelope::read("hifi_capabilities", "describe_capabilities")
        .param_opt("zone_id", args.zone_id.as_deref());

    match args.zone_id.as_deref() {
        Some(zone_id) => one_zone(state, env, zone_id).await,
        None => Ok(every_zone(state, env).await),
    }
}

/// The report for one zone id.
///
/// The prefix alone determines the provider, so a zone the aggregator does not
/// hold still gets a truthful capability answer — with `zone_name` absent, which
/// is how a client tells "offline" from "typo". A zone id UHC cannot place gets
/// the same refusal every other tool gives it, because the accepted-prefix
/// contract is one contract.
async fn one_zone(
    state: &AppState,
    env: Envelope,
    zone_id: &str,
) -> Result<CallToolResult, CallToolError> {
    let target = ZoneTarget::classify(zone_id);
    let env = env.scope(Scope::for_zone(state, zone_id, target.provider()).await);

    if target.prefix().is_none() {
        return env.refused(
            unplaceable_zone_text(zone_id, target),
            unplaceable_zone_refusal(target),
        );
    }

    let zone = state.aggregator.get_zone(zone_id).await;
    let has_volume_control = state.aggregator.has_volume_control(zone_id).await;
    let (mut music_actions, library_options) = if zone.is_some() {
        extensions(state, zone_id).await
    } else {
        Default::default()
    };
    let playback_settings = playback_settings(state, zone_id, &mut music_actions).await;
    let report = McpCapabilityReport {
        zones: vec![McpCapabilityZone {
            zone_id: zone_id.to_string(),
            zone_name: zone.as_ref().map(|z| z.zone_name.clone()),
            provider: target.provider(),
            has_volume_control,
            playback_settings,
            library_options,
            music_actions,
            linked_device: crate::mcp::capabilities::McpLinkedDevice::for_zone(state, zone_id)
                .await,
        }],
        providers: vec![provider_capabilities(target)],
    };
    Ok(env.json_result(&report))
}

/// Server-wide plugin discovery can be shared, but a different player or
/// sync group can have a different transition limit on the very same server.
async fn playback_settings(
    state: &AppState,
    zone: &str,
    actions: &mut MusicActions,
) -> Option<PlaybackSettings> {
    let controls = actions.get_mut("hifi_control")?;
    if !controls.contains(&"sleep_timer") {
        return None;
    }
    let max_seconds = if zone.starts_with("lms:") {
        let params = serde_json::json!({"zone_id":zone});
        let limit = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            state
                .adapter_registry
                .library_content("lms", "playback_settings_probe", &params),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .and_then(|data| data["max_seconds"].as_u64())
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0);
        if limit > 0 {
            controls.extend(["crossfade", "set_crossfade"]);
        }
        limit
    } else {
        30
    };
    Some(PlaybackSettings {
        sleep_timer: SleepTimerSupport {
            read: true,
            write: controls.contains(&"set_sleep_timer"),
            max_minutes: 720,
        },
        crossfade: CrossfadeSupport {
            read: controls.contains(&"crossfade"),
            write: controls.contains(&"set_crossfade"),
            max_seconds,
        },
    })
}

/// The report for everything.
///
/// `providers` lists all five whether or not a zone of that type is online, so a
/// client can plan for a zone type before it appears — and so the AGENTS.md matrix
/// is exactly this payload rather than a subset of it.
async fn every_zone(state: &AppState, env: Envelope) -> CallToolResult {
    // Same visibility policy as `hifi_zones`. This report is how a client discovers what it can do
    // with each zone, so listing a hidden zone here would put it back in front of the assistant
    // that `hifi_zones` just withheld it from.
    // Discover server plugins once; bound concurrent per-player probes and
    // preserve the visible zone order.
    let lms_actions = &tokio::sync::OnceCell::new();
    let zones = stream::iter(crate::zone_list::visible_zones(state).await)
        .map(|zone| async move {
            let target = ZoneTarget::classify(&zone.zone_id);
            let (mut music_actions, library_options) = if target == ZoneTarget::Lms {
                lms_actions
                    .get_or_init(|| extensions(state, &zone.zone_id))
                    .await
                    .clone()
            } else {
                extensions(state, &zone.zone_id).await
            };
            let playback_settings =
                playback_settings(state, &zone.zone_id, &mut music_actions).await;
            McpCapabilityZone {
                provider: target.provider(),
                playback_settings,
                library_options,
                has_volume_control: state.aggregator.has_volume_control(&zone.zone_id).await,
                linked_device: crate::mcp::capabilities::McpLinkedDevice::for_zone(
                    state,
                    &zone.zone_id,
                )
                .await,
                music_actions,
                zone_id: zone.zone_id,
                zone_name: Some(zone.zone_name),
            }
        })
        .buffered(8)
        .collect()
        .await;

    let providers: Vec<McpProviderCapabilities> = ZoneTarget::PROVIDERS
        .iter()
        .map(|target| provider_capabilities(*target))
        .collect();

    // No scope: this report spans every provider, so naming one would be a lie —
    // the same reasoning as `hifi_zones`.
    env.json_result(&McpCapabilityReport { zones, providers })
}
