//! Read only the aggregator's scoped snapshot; never query a provider on demand.
use crate::{
    api::AppState,
    mcp::{
        envelope::{Envelope, Refusal, Scope},
        feedback::FeedbackConfidence,
        observation_history::query::query,
        routing::ZoneTarget,
    },
};
use rust_mcp_sdk::{
    macros::{mcp_tool, JsonSchema},
    schema::{schema_utils::CallToolError, CallToolResult},
};
use serde::{Deserialize, Serialize};

#[mcp_tool(
    name = "hifi_listening_history",
    description = "Recent plays or ranked counts. Check coverage. Metadata matches exactly ignoring case. Apple feedback is separate owner context, not linked to plays.",
    read_only_hint = true,
    destructive_hint = false,
    open_world_hint = false
)]
#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HifiListeningHistoryTool {
    /// Zone ID; required for Apple Music.
    pub zone_id: Option<String>,
    /// Zone prefix without colon; roon alone includes unzoned imports.
    pub provider: Option<String>,
    /// Inclusive YYYY-MM-DD.
    pub start_date: Option<String>,
    /// Inclusive YYYY-MM-DD.
    pub end_date: Option<String>,
    /// HH:MM inclusive; overnight windows use start day.
    pub start_time: Option<String>,
    /// HH:MM exclusive; pair with start_time.
    pub end_time: Option<String>,
    /// mon through sun.
    pub weekdays: Option<Vec<String>>,
    /// IANA; default UTC.
    pub timezone: Option<String>,
    /// Genre name.
    pub genre: Option<String>,
    /// Album title.
    pub album: Option<String>,
    /// Artist name.
    pub artist: Option<String>,
    /// Title or recording_id.
    pub recording: Option<String>,
    /// zone, provider, day, weekday, hour, genre, album, artist, recording; omit for plays.
    pub group_by: Option<String>,
    /// 1-100; default 25.
    pub limit: Option<u32>,
}

fn invalid(
    env: Envelope,
    parameter: &'static str,
    detail: &str,
) -> Result<CallToolResult, CallToolError> {
    env.refused(
        detail,
        Refusal::invalid_parameter(
            parameter,
            &["see hifi_listening_history inputSchema"],
            detail,
        ),
    )
}

pub async fn handle_listening_history(
    state: &AppState,
    args: HifiListeningHistoryTool,
) -> Result<CallToolResult, CallToolError> {
    let zone_id = args.zone_id.as_deref();
    let provider = args.provider.as_deref();
    let mut env = Envelope::read("hifi_listening_history", "listening_history")
        .param_opt("zone_id", zone_id)
        .param_opt("provider", provider)
        .param_opt("group_by", args.group_by.as_deref());

    if let Some(name) = provider {
        let Some(target) = ZoneTarget::PROVIDERS.iter().find(|t| t.label() == name) else {
            return invalid(
                env,
                "provider",
                "Use a zone prefix from hifi_zones without the colon.",
            );
        };
        if zone_id.is_none() {
            if *target == ZoneTarget::AppleMusic {
                return invalid(
                    env,
                    "zone_id",
                    "Choose an explicit applemusic:<owner> zone.",
                );
            }
            env = env.scope(Scope::provider_only(target.provider()));
        }
    }
    if let Some(id) = zone_id {
        let target = ZoneTarget::classify(id);
        if target.prefix().is_none()
            || id
                .split_once(':')
                .is_none_or(|(_, raw)| raw.trim().is_empty())
            || (target == ZoneTarget::AppleMusic && !crate::bus::is_applemusic_zone_id(id))
        {
            return invalid(env, "zone_id", "Use a prefixed zone ID from hifi_zones.");
        }
        if provider.is_some_and(|name| name != target.label()) {
            return invalid(env, "provider", "Provider must match the zone prefix.");
        }
        let scope = Scope::for_zone(state, id, target.provider()).await;
        if scope.zone_name.is_none() {
            let detail = "Unknown zone; choose a zone from hifi_zones.";
            return env.scope(scope).refused(
                detail,
                Refusal::UnknownTarget {
                    parameter: "zone_id",
                    discover_with: "hifi_zones",
                    detail: detail.into(),
                },
            );
        }
        env = env.scope(scope);
    }

    // An explicit zone can be addressed even when hidden, just like hifi_now_playing.
    // Scope before computing coverage so private rooms cannot affect counts or dates.
    let settings = crate::api::load_app_settings();
    let snapshot = state
        .aggregator
        .listening_history(zone_id, provider, |id| {
            zone_id.is_some()
                || (crate::zone_list::adapter_enabled(id, &settings)
                    && !settings.hidden_zone_ids().iter().any(|hidden| hidden == id))
        })
        .await;
    let mut payload = match query(&snapshot, &args) {
        Ok(payload) => payload,
        Err((parameter, detail)) => return invalid(env, parameter, &detail),
    };

    // Feedback references need not identify a recording. Never attribute an
    // owner signal to a matching play, group, or filtered listening window.
    if let Some(owner) = zone_id.filter(|id| crate::bus::is_applemusic_zone_id(id)) {
        if args.group_by.is_none()
            && args.start_date.is_none()
            && args.end_date.is_none()
            && args.start_time.is_none()
            && args.end_time.is_none()
            && args.weekdays.is_none()
            && args.genre.is_none()
            && args.album.is_none()
            && args.artist.is_none()
            && args.recording.is_none()
        {
            let signals: Vec<_> = state
                .apple_feedback
                .recent(owner, args.limit.unwrap_or(25) as usize)
                .await
                .into_iter()
                .filter(|r| r.explicit && r.confidence == FeedbackConfidence::Explicit)
                .map(|r| {
                    serde_json::json!({
                        "signal": r.signal,
                        "rating": r.rating,
                        "recorded_at": r.recorded_at,
                    })
                })
                .collect();
            if !signals.is_empty() {
                payload["explicit_feedback"] = serde_json::Value::Array(signals);
            }
        }
    }
    Ok(env.json_result(&payload))
}
