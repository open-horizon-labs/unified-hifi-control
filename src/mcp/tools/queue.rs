//! Provider queue reads and explicitly-scoped mutations.

use crate::api::AppState;
use crate::mcp::capabilities::{support, Capability, Support};
use crate::mcp::envelope::{Envelope, Refusal, Scope};
use crate::mcp::routing::{LibraryRoute, ZoneTarget};
use crate::mcp::types::text_result;
use rust_mcp_sdk::{
    macros::{mcp_tool, JsonSchema},
    schema::{schema_utils::CallToolError, CallToolResult},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::spotify::refusal_for_spotify_error;

#[derive(Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub enum QueueItemId {
    Integer(u64),
    Decimal(String),
}

impl QueueItemId {
    // The SDK's derived enum schema describes tagged variants, not untagged scalars.
    pub fn json_schema() -> Map<String, Value> {
        Map::from_iter([(
            "anyOf".into(),
            json!([{"type": "integer", "minimum": 0}, {"type": "string", "pattern": "^[0-9]+$"}]),
        )])
    }
}

#[mcp_tool(
    name = "hifi_queue",
    description = "Read or edit a queue. Native Roon and LMS edits need fresh guards. For occupied LMS targets, confirm replacement before sending the target's guards."
)]
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct HifiQueueTool {
    /// Zone ID.
    pub zone_id: String,
    /// read (default), jump, reorder, remove, clear (guarded: upcoming only), transfer (move); LMS also copy, swap.
    #[serde(default = "default_action")]
    pub action: String,
    /// Music Assistant jump/reorder/remove: queue item ID.
    #[serde(default)]
    pub item_id: Option<String>,
    /// Music Assistant reorder: zero-based destination.
    #[serde(default)]
    pub position: Option<i64>,
    /// Another zone on the same provider: Roon, LMS or Music Assistant.
    #[serde(default)]
    pub target_zone_id: Option<String>,
    /// Paged read: offset from the current item. Default: 0.
    #[json_schema(minimum = 0)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<u32>,
    /// Paged read: maximum items to return (1–100). Default: 50.
    #[json_schema(minimum = 1, maximum = 100)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// Fresh read's guard. LMS room actions: read target_zone_id, not source.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_ref: Option<String>,
    /// Revision paired with queue_ref.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_revision: Option<String>,
    /// Guarded jump: ID of the current or an upcoming item. Integer or exact decimal string.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_item_id: Option<QueueItemId>,
    /// Guarded remove/reorder: queue_item_id values of upcoming items.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_item_ids: Option<Vec<QueueItemId>>,
    /// Guarded reorder: next, end, before, or after. Before and after require anchor_item_id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placement: Option<String>,
    /// Guarded reorder before/after: anchor queue_item_id. Integer or exact decimal string.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchor_item_id: Option<QueueItemId>,
}

fn default_action() -> String {
    "read".to_string()
}

pub async fn handle_queue(
    state: &AppState,
    args: HifiQueueTool,
) -> Result<CallToolResult, CallToolError> {
    let target = ZoneTarget::classify(&args.zone_id);
    let operation = match args.action.as_str() {
        "read" => "queue_read",
        "jump" => "queue_jump",
        "reorder" => "queue_reorder",
        "remove" => "queue_remove",
        "clear" => "queue_clear",
        "transfer" => "queue_transfer",
        "copy" => "queue_copy",
        "swap" => "queue_swap",
        _ => {
            return Envelope::write("hifi_queue", "queue").refused(
                "Unknown queue action.",
                crate::mcp::envelope::Refusal::invalid_parameter(
                    "action",
                    &[
                        "read", "jump", "reorder", "remove", "clear", "transfer", "copy", "swap",
                    ],
                    "Choose a documented queue action.",
                ),
            )
        }
    };
    let envelope = || async {
        let env = if operation == "queue_read" {
            Envelope::read("hifi_queue", operation)
        } else {
            Envelope::write("hifi_queue", operation)
        };
        env.param("zone_id", args.zone_id.as_str())
            .param("action", args.action.as_str())
            .param_opt("target_zone_id", args.target_zone_id.as_deref())
            .scope(Scope::for_zone(state, &args.zone_id, target.provider()).await)
    };

    let paging = args.offset.is_some() || args.limit.is_some();
    let selection = args.queue_item_id.is_some()
        || args.queue_item_ids.is_some()
        || args.placement.is_some()
        || args.anchor_item_id.is_some();
    if matches!(operation, "queue_transfer" | "queue_copy" | "queue_swap") {
        let env = envelope().await;
        if paging || selection || args.item_id.is_some() || args.position.is_some() {
            return env.refused(
                "A room action cannot select individual tracks.",
                Refusal::invalid_parameter(
                    "action",
                    &["transfer", "copy", "swap"],
                    "Omit paging and item fields.",
                ),
            );
        }
        return transfer_queue(state, env, target, operation, &args).await;
    }
    let guarded = selection || args.queue_ref.is_some() || args.queue_revision.is_some();
    if (paging && operation != "queue_read") || (guarded && operation == "queue_read") {
        return envelope().await.refused(
            "Paging fields are for reads; native guard and selection fields are for edits.",
            Refusal::invalid_parameter(
                "action",
                &["read", "jump", "reorder", "remove", "clear"],
                "Use only the fields documented for the selected action.",
            ),
        );
    }
    // Explicit native input must not silently become a standard request (in
    // particular a guarded edit must never become an unguarded provider write).
    let lms_native = target == ZoneTarget::Lms;
    #[cfg(feature = "standalone")]
    let prefer_extension = target == ZoneTarget::Roon
        && operation == "queue_read"
        && state.embedded_settings().is_some()
        && !state.aggregator.phone_direct();
    #[cfg(not(feature = "standalone"))]
    let prefer_extension = false;
    let native = lms_native
        || paging
        || guarded
        || (target == ZoneTarget::Roon
            && !prefer_extension
            && crate::music_actions::ready(state, &args.zone_id)
                .await
                .is_some());
    if native {
        let unexpected = if operation == "queue_read" && !lms_native {
            None
        } else if args.position.is_some() {
            Some("position")
        } else if args.item_id.is_some() {
            Some("item_id")
        } else if args.target_zone_id.is_some() {
            Some("target_zone_id")
        } else if args.queue_item_id.is_some() && operation != "queue_jump" {
            Some("queue_item_id")
        } else if args.queue_item_ids.is_some()
            && !matches!(operation, "queue_reorder" | "queue_remove")
        {
            Some("queue_item_ids")
        } else if args.placement.is_some() && operation != "queue_reorder" {
            Some("placement")
        } else if args.anchor_item_id.is_some()
            && (operation != "queue_reorder"
                || !matches!(args.placement.as_deref(), Some("before" | "after")))
        {
            Some("anchor_item_id")
        } else {
            None
        };
        if let Some(parameter) = unexpected {
            return envelope().await.refused(
                format!("{parameter} is not used by this native queue action."),
                Refusal::invalid_parameter(
                    parameter,
                    &["omit this field"],
                    "Use only the fields documented for the selected action.",
                ),
            );
        }

        if operation == "queue_read" {
            let offset = args.offset.unwrap_or(0);
            let limit = args.limit.unwrap_or(50);
            let params = json!({"offset": offset, "limit": limit});
            if lms_native {
                if !(1..=100).contains(&limit) {
                    return envelope().await.refused(
                        "Queue limit must be 1 to 100.",
                        Refusal::invalid_parameter("limit", &["1–100"], "Use a bounded page size."),
                    );
                }
                return lms_queue(state, envelope().await, &args.zone_id, operation, params).await;
            }
            let result = crate::music_actions::native(
                state,
                "hifi_queue",
                operation,
                &args.zone_id,
                operation,
                params,
            )
            .await?;
            return Ok(with_standard_read_fields(result, &args.zone_id, limit));
        }

        let params = json!({
            "queue_ref": args.queue_ref,
            "queue_revision": args.queue_revision,
            "queue_item_id": args.queue_item_id,
            "queue_item_ids": args.queue_item_ids,
            "placement": args.placement,
            "anchor_item_id": args.anchor_item_id,
        });
        if lms_native {
            return lms_queue(state, envelope().await, &args.zone_id, operation, params).await;
        }
        return crate::music_actions::native(
            state,
            "hifi_queue",
            operation,
            &args.zone_id,
            operation,
            params,
        )
        .await;
    }

    let env = envelope().await;
    let capability = match operation {
        "queue_read" => Capability::QueueRead,
        "queue_jump" => Capability::QueueJump,
        "queue_reorder" => Capability::QueueReorder,
        "queue_remove" => Capability::QueueRemove,
        _ => Capability::QueueClear,
    };
    if !matches!(support(target, capability), Support::Supported) {
        return env.failed(format!(
            "Queue read is not available for {} zones",
            target.label()
        ));
    }
    match target.for_library() {
        LibraryRoute::Roon => match state
            .adapter_registry
            .read_library_queue("roon", &args.zone_id)
            .await
        {
            Ok(value) => Ok(env.json_result(&value)),
            Err(e) => env.failed(format!("Roon queue error: {e}")),
        },
        LibraryRoute::Spotify => match state
            .adapter_registry
            .read_library_queue("spotify", &args.zone_id)
            .await
        {
            Ok(value) => Ok(env.json_result(&value)),
            Err(e) => env.refused(format!("Queue error: {e}"), refusal_for_spotify_error(&e)),
        },
        LibraryRoute::AppleMusic => match state
            .adapter_registry
            .read_library_queue("applemusic", &args.zone_id)
            .await
        {
            Ok(value) => Ok(env.json_result(&value)),
            Err(e) => env.failed(format!("Queue error: {e}")),
        },
        LibraryRoute::MusicAssistant => match if operation == "queue_read" {
            state
                .adapter_registry
                .read_library_queue("musicassistant", &args.zone_id)
                .await
        } else {
            let mut params = serde_json::json!({"zone_id": args.zone_id});
            if let Some(item_id) = args.item_id {
                params["item_id"] = item_id.into();
            }
            if let Some(position) = args.position {
                params["position"] = position.into();
            }
            state
                .adapter_registry
                .library_content("musicassistant", operation, &params)
                .await
        } {
            Ok(value) => Ok(env.json_result(&value)),
            Err(e) => env.failed(format!("Queue error: {e}")),
        },
        _ => env.failed("Queue read is not implemented for this provider"),
    }
}

// A room operation is never an edit on the source's individual items. For LMS
// the guard authorizes replacing one specific snapshot of the other room.
async fn transfer_queue(
    state: &AppState,
    env: Envelope,
    provider: ZoneTarget,
    operation: &str,
    args: &HifiQueueTool,
) -> Result<CallToolResult, CallToolError> {
    let destination = args.target_zone_id.as_deref().unwrap_or_default();
    let valid_id = |id: &str| {
        id.split_once(':')
            .is_some_and(|(_, raw)| !raw.is_empty() && raw.trim() == raw)
    };
    if !matches!(
        support(provider, Capability::QueueTransfer),
        Support::Supported
    ) || !valid_id(&args.zone_id)
        || (operation != "queue_transfer" && provider != ZoneTarget::Lms)
    {
        return env.refused(
            "This zone doesn't support the requested room action.",
            Refusal::invalid_parameter(
                "zone_id",
                &["a supported zone from hifi_zones"],
                "Check hifi_capabilities. Copy and swap require LMS.",
            ),
        );
    }
    if ZoneTarget::classify(destination) != provider
        || !valid_id(destination)
        || destination == args.zone_id
    {
        return env.refused(
            "Choose another room on the same provider.",
            Refusal::invalid_parameter(
                "target_zone_id",
                &["another zone from hifi_zones"],
                "Provide a different destination on the same provider.",
            ),
        );
    }
    let mut params = json!({"zone_id": args.zone_id, "target_zone_id": destination});
    match (&args.queue_ref, &args.queue_revision) {
        (None, None) => {}
        (Some(reference), Some(revision))
            if provider == ZoneTarget::Lms && !reference.is_empty() && !revision.is_empty() =>
        {
            params["queue_ref"] = json!(reference);
            params["queue_revision"] = json!(revision);
        }
        _ => {
            return env.refused(
                "Only LMS accepts a destination guard, and both fields are required together.",
                Refusal::invalid_parameter(
                    "queue_ref",
                    &["paired with queue_revision for LMS only"],
                    "Use the confirmed destination's latest queue snapshot.",
                ),
            )
        }
    }
    if provider == ZoneTarget::Lms {
        for (parameter, zone) in [
            ("zone_id", args.zone_id.as_str()),
            ("target_zone_id", destination),
        ] {
            if state.aggregator.get_zone(zone).await.is_none() {
                let detail = "Unknown LMS room; refresh hifi_zones.";
                return env.refused(
                    detail,
                    Refusal::UnknownTarget {
                        parameter,
                        discover_with: "hifi_zones",
                        detail: detail.into(),
                    },
                );
            }
        }
    }
    match state
        .adapter_registry
        .library_content(provider.label(), operation, &params)
        .await
    {
        Ok(value) => Ok(env.json_result(&value)),
        Err(e) => env.failed(format!("Queue error: {e}")),
    }
}

async fn lms_queue(
    state: &AppState,
    env: Envelope,
    zone: &str,
    operation: &str,
    mut params: Value,
) -> Result<CallToolResult, CallToolError> {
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
    params["zone_id"] = json!(zone);
    match state
        .adapter_registry
        .library_content("lms", operation, &params)
        .await
    {
        Ok(data) => Ok(env.json_result(&data)),
        Err(e) => env.failed(format!("Lyrion queue error: {e}")),
    }
}

/// Native reads add guards and pagination, but standard Roon queue clients
/// still consume the flat track fields and page summary of the original tool.
fn with_standard_read_fields(
    mut result: CallToolResult,
    zone_id: &str,
    limit: u32,
) -> CallToolResult {
    let Some(data) = result
        .structured_content
        .as_mut()
        .and_then(|content| content.get_mut("data"))
    else {
        return result;
    };
    let Some(count) = data["count"].as_u64() else {
        return result;
    };
    let Some(items) = data["items"].as_array_mut() else {
        return result;
    };
    let returned = items.len();
    for item in items {
        item["title"] = item["three_line"]["line1"].clone();
        item["artist"] = item["three_line"]["line2"].clone();
        item["album"] = item["three_line"]["line3"].clone();
        item["duration_seconds"] = item["length"].clone();
        if item.get("image_key").is_none() {
            item["image_key"] = Value::Null;
        }
    }
    let truncated = count > returned as u64;
    data["zone_id"] = json!(zone_id);
    data["returned"] = json!(returned);
    data["limit"] = json!(limit);
    data["truncated"] = json!(truncated);
    data["total"] = json!((!truncated).then_some(count));
    if let Ok(text) = serde_json::to_string_pretty(data) {
        result.content = text_result(text).content;
    }
    result
}
