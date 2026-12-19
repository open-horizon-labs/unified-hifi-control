use crate::api::{zone_metadata, AppState};
use crate::mcp::envelope::{Envelope, Refusal, Scope};
use crate::mcp::routing::ZoneTarget;
use rust_mcp_sdk::{
    macros::{mcp_tool, JsonSchema},
    schema::{schema_utils::CallToolError, CallToolResult},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

// The SDK's schema derive does not describe generic maps. Keep the typed map
// for deserialization and advertise its string-valued entries explicitly.
#[derive(Debug, Deserialize, Serialize)]
#[serde(transparent)]
struct RoomMetadata(zone_metadata::Metadata);

impl RoomMetadata {
    fn json_schema() -> Map<String, Value> {
        Map::from_iter([
            ("type".into(), json!("object")),
            ("additionalProperties".into(), json!({"type": "string"})),
        ])
    }
}

pub(in crate::mcp) const TOOL_NAME: &str = "hifi_zone_metadata";

#[mcp_tool(
    name = "hifi_zone_metadata",
    description = "Read or replace local notes for one room, even offline.",
    destructive_hint = true,
    open_world_hint = false,
    read_only_hint = false
)]
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct HifiZoneMetadataTool {
    /// Exact provider-qualified zone ID; no default.
    zone_id: String,
    /// read or replace. Replace overwrites, never merges.
    action: String,
    /// Required for replace; {} clears. Nonempty trimmed keys, string values, max 4096 compact JSON bytes.
    #[serde(skip_serializing_if = "Option::is_none")]
    metadata: Option<RoomMetadata>,
}

pub(in crate::mcp) async fn handle_zone_metadata(
    state: &AppState,
    args: HifiZoneMetadataTool,
) -> Result<CallToolResult, CallToolError> {
    let (env, result) = match args.action.as_str() {
        "read" => (
            Envelope::read(TOOL_NAME, "read"),
            zone_metadata::read(&args.zone_id),
        ),
        "replace" => {
            let env = Envelope::write(TOOL_NAME, "replace");
            let Some(RoomMetadata(metadata)) = args.metadata else {
                let detail =
                    "Replace requires a metadata object with string values; use {} to clear.";
                return env.refused(detail, Refusal::invalid_parameter("metadata", &[], detail));
            };
            (env, zone_metadata::replace(&args.zone_id, metadata))
        }
        _ => {
            let detail = "Choose read or replace.";
            return Envelope::read(TOOL_NAME, "unknown_action").refused(
                detail,
                Refusal::invalid_parameter("action", &["read", "replace"], detail),
            );
        }
    };

    match result {
        Ok(payload) => {
            let provider = ZoneTarget::classify(&args.zone_id).provider();
            let scope = Scope::for_zone(state, &args.zone_id, provider).await;
            Ok(env
                .param("zone_id", args.zone_id)
                .scope(scope)
                .json_result(&payload))
        }
        Err(zone_metadata::Error::Invalid) => {
            let (parameter, detail) = if args.action == "read" {
                (
                    "zone_id",
                    "Supply an exact provider-qualified zone ID with a nonempty suffix.",
                )
            } else {
                ("arguments", "Supply an exact provider-qualified zone ID and a metadata object with nonempty, trimmed keys and at most 4096 compact JSON bytes.")
            };
            env.refused(detail, Refusal::invalid_parameter(parameter, &[], detail))
        }
        Err(zone_metadata::Error::Storage) => env.failed("Room metadata storage is unavailable."),
    }
}
