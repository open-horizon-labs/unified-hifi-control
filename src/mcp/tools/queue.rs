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
    description = "Read the queue. Native Roon and LMS use paged reads and edits guarded by queue_ref and queue_revision from a fresh read. Music Assistant supports edits and transfers."
)]
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct HifiQueueTool {
    /// Zone ID.
    pub zone_id: String,
    /// read (default), jump, reorder, remove, clear, transfer. Guarded clear removes upcoming items only; transfer is Music Assistant only.
    #[serde(default = "default_action")]
    pub action: String,
    /// Music Assistant jump/reorder/remove: queue item ID.
    #[serde(default)]
    pub item_id: Option<String>,
    /// Music Assistant reorder: zero-based destination.
    #[serde(default)]
    pub position: Option<i64>,
    /// transfer: Music Assistant destination.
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
    /// Guarded edits: opaque queue reference from a fresh read of this zone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_ref: Option<String>,
    /// Guarded edits: revision from the same read as queue_ref.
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
        _ => {
            return Envelope::write("hifi_queue", "queue").refused(
                "Unknown queue action.",
                crate::mcp::envelope::Refusal::invalid_parameter(
                    "action",
                    &["read", "jump", "reorder", "remove", "clear", "transfer"],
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
    let guarded = args.queue_ref.is_some()
        || args.queue_revision.is_some()
        || args.queue_item_id.is_some()
        || args.queue_item_ids.is_some()
        || args.placement.is_some()
        || args.anchor_item_id.is_some();
    if (paging && operation != "queue_read")
        || (guarded && matches!(operation, "queue_read" | "queue_transfer"))
    {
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
    let lms_native = target == ZoneTarget::Lms && operation != "queue_transfer";
    let native = lms_native
        || paging
        || guarded
        || (operation != "queue_transfer"
            && target == ZoneTarget::Roon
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
        "queue_transfer" => Capability::QueueTransfer,
        _ => Capability::QueueClear,
    };
    if !matches!(support(target, capability), Support::Supported) {
        return env.failed(format!(
            "Queue read is not available for {} zones",
            target.label()
        ));
    }
    if operation == "queue_transfer" {
        let target_zone_id = match args.target_zone_id.as_deref() {
            Some(id) if !id.trim().is_empty() => id,
            _ => {
                return env.refused(
                    "transfer requires target_zone_id.",
                    crate::mcp::envelope::Refusal::invalid_parameter(
                        "target_zone_id",
                        &["a zone_id from hifi_zones"],
                        "Provide the destination zone's zone_id.",
                    ),
                )
            }
        };
        let target_target = ZoneTarget::classify(target_zone_id);
        if !matches!(target.for_library(), LibraryRoute::MusicAssistant)
            || !matches!(target_target.for_library(), LibraryRoute::MusicAssistant)
        {
            return env.refused(
                "transfer requires both zones to be Music Assistant zones.",
                crate::mcp::envelope::Refusal::invalid_parameter(
                    "target_zone_id",
                    &["a Music Assistant zone_id from hifi_zones"],
                    "Queue transfer is only implemented between two Music Assistant zones.",
                ),
            );
        }
        return match state
            .adapter_registry
            .library_content(
                "musicassistant",
                operation,
                &serde_json::json!({"zone_id": args.zone_id, "target_zone_id": target_zone_id}),
            )
            .await
        {
            Ok(value) => Ok(env.json_result(&value)),
            Err(e) => env.failed(format!("Queue error: {e}")),
        };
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
