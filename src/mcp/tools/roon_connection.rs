//! Server-only control of the owner's permitted direct Roon session.

use crate::api::{roon_connection, AppState};
use crate::app::api::RoonConnectionCommand;
use crate::mcp::envelope::{Envelope, Provider, Refusal, Scope};
use rust_mcp_sdk::{
    macros::{mcp_tool, JsonSchema},
    schema::{schema_utils::CallToolError, CallToolResult},
};
use serde::{Deserialize, Deserializer, Serialize};

pub(crate) const TOOL_NAME: &str = "hifi_roon_connection";
const ACTIONS: &[&str] = &["status", "start", "stop", "use_while_waiting"];

#[mcp_tool(
    name = "hifi_roon_connection",
    description = "Manage direct Roon access within the owner's Settings opt-in. Never grants permission or stops the official extension.",
    read_only_hint = false,
    destructive_hint = true,
    open_world_hint = true
)]
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HifiRoonConnectionTool {
    /// status first. start resumes a stopped paired Core; stop ends direct access. use_while_waiting is only for the current pending registration on explicit user request.
    pub action: String,
    /// Omit for status. Otherwise required: exact current session_id from status.
    #[serde(
        default,
        deserialize_with = "session_id",
        skip_serializing_if = "Option::is_none"
    )]
    pub session_id: Option<String>,
}

// Omission is valid for status, but an explicitly supplied ID must be a string.
fn session_id<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

pub(crate) async fn handle_roon_connection(
    state: &AppState,
    args: HifiRoonConnectionTool,
) -> Result<CallToolResult, CallToolError> {
    let scope = Scope::provider_only(Provider::Roon);
    if !ACTIONS.contains(&args.action.as_str()) {
        let detail = "Choose status, start, stop or use_while_waiting.";
        return Envelope::read(TOOL_NAME, "parse_arguments")
            .scope(scope)
            .refused(
                detail,
                Refusal::invalid_parameter("action", ACTIONS, detail),
            );
    }
    if args.action == "status" {
        let env = Envelope::read(TOOL_NAME, "status")
            .scope(scope)
            .param("action", args.action);
        if args.session_id.is_some() {
            let detail = "Omit session_id for status.";
            return env.refused(
                detail,
                Refusal::invalid_parameter("session_id", &[], detail),
            );
        }
        return match roon_connection::status(state).await {
            Some(status) => Ok(env.json_result(&status)),
            None => env.failed("Direct Roon access is unavailable on this server."),
        };
    }

    let env = Envelope::write(TOOL_NAME, args.action.as_str())
        .scope(scope)
        .param("action", args.action.as_str());
    let Some(session_id) = args.session_id.filter(|id| !id.trim().is_empty()) else {
        let detail = "Read status first and supply its current session_id.";
        return env.refused(
            detail,
            Refusal::invalid_parameter("session_id", &["current session_id"], detail),
        );
    };
    // The shared command checks permission and session identity at the point
    // of use. Never substitute an ID from a fresh read or retry a stale request.
    let env = env.param("session_id", session_id.as_str());
    let command = RoonConnectionCommand {
        action: args.action,
        session_id,
    };
    match roon_connection::change(state, command).await {
        Ok(status) => Ok(env.json_result(&status)),
        Err(error) => env.failed(error),
    }
}
