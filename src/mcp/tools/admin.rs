//! Server-only switch management. Never serialize the settings document or
//! reflect parser/adapter diagnostics: neither is a public, secret-free schema.
use crate::api::{self, AppSettings, AppState, SettingsUpdateError};
use crate::coordinator::AVAILABLE_ADAPTERS;
use crate::mcp::envelope::{Envelope, Refusal};
use rust_mcp_sdk::{
    macros::{mcp_tool, JsonSchema},
    schema::{schema_utils::CallToolError, CallToolResult},
};
use serde::{Deserialize, Serialize};

pub(crate) const TOOL_NAME: &str = "hifi_admin";
// The CLI observes LMS and shares its switch. MQTT is a publisher, not a player.
fn setting_names() -> impl Iterator<Item = &'static str> {
    AVAILABLE_ADAPTERS
        .iter()
        .copied()
        .filter(|name| *name != "lms-cli")
        .chain(["mqtt", "roon_direct", "roon_native_writes", "roon_history"])
}

#[mcp_tool(
    name = "hifi_admin",
    description = "Manage adapters and Roon permissions. Requires MCP opt-in in Settings. No credentials.",
    read_only_hint = false,
    destructive_hint = true,
    open_world_hint = true
)]
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HifiAdminTool {
    /// settings_read lists switches; set changes one.
    pub action: String,
    /// For set: exact name from settings_read.
    pub setting: Option<String>,
    /// For set: desired on/off state.
    pub enabled: Option<bool>,
    /// For set: true only after user confirmation.
    pub confirm: Option<bool>,
    /// Only when enabling roon_history: exact ID from hifi_profiles. Shares past plays with MCP clients.
    pub profile_id: Option<String>,
}

#[derive(Serialize)]
struct Switch {
    setting: &'static str,
    enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile_id: Option<String>,
}

fn switches(settings: &AppSettings) -> Vec<Switch> {
    let mut rows = Vec::with_capacity(AVAILABLE_ADAPTERS.len() + 3);
    for setting in setting_names() {
        let mut profile_id = None;
        let enabled = match setting {
            "roon_history" => {
                profile_id = settings
                    .capabilities
                    .roon_history_profile()
                    .map(str::to_owned);
                profile_id.is_some()
            }
            "roon_direct" => settings.direct_roon_allowed(),
            "roon_native_writes" => settings.capabilities.roon_native_writes_enabled(),
            adapter => {
                let Some(enabled) = settings.adapters.toggle(adapter) else {
                    continue;
                };
                enabled
            }
        };
        rows.push(Switch {
            setting,
            enabled,
            profile_id,
        });
    }
    rows
}

fn require_permission(settings: &AppSettings) -> Result<(), SettingsUpdateError> {
    if settings.capabilities.mcp_admin == Some(true) {
        Ok(())
    } else {
        Err(SettingsUpdateError::AdminDisabled)
    }
}

pub(crate) async fn handle_admin(
    state: &AppState,
    args: HifiAdminTool,
) -> Result<CallToolResult, CallToolError> {
    match args.action.as_str() {
        "settings_read" => {
            let env = Envelope::read(TOOL_NAME, "settings_read").param("action", "settings_read");
            if args.setting.is_some()
                || args.enabled.is_some()
                || args.confirm.is_some()
                || args.profile_id.is_some()
            {
                let detail = "Send only action for settings_read.";
                return env.refused(
                    detail,
                    Refusal::invalid_parameter("action", &["set"], detail),
                );
            }
            // Do not expose a provisional opt-in while an HTTP update may still roll back.
            let Ok(_update) = state.coordinator.settings_update.try_acquire() else {
                return env.failed(SettingsUpdateError::Busy);
            };
            let settings = state.app_settings();
            if let Err(error) = require_permission(&settings) {
                return env.failed(error);
            }
            Ok(env.json_result(&switches(&settings)))
        }
        "set" => {
            let env = Envelope::write(TOOL_NAME, "set").param("action", "set");
            let Some(setting) = setting_names().find(|name| Some(*name) == args.setting.as_deref())
            else {
                let detail = "Choose a setting from settings_read.";
                return env.refused(
                    detail,
                    Refusal::invalid_parameter(
                        "setting",
                        &setting_names().collect::<Vec<_>>(),
                        detail,
                    ),
                );
            };
            let env = env.param("setting", setting);
            let Some(enabled) = args.enabled else {
                let detail = "Specify enabled as true or false.";
                return env.refused(
                    detail,
                    Refusal::invalid_parameter("enabled", &["true", "false"], detail),
                );
            };
            let env = env.param("enabled", enabled);
            if args.confirm != Some(true) {
                let detail = "Confirm this change with the user before sending confirm=true.";
                return env.refused(
                    detail,
                    Refusal::invalid_parameter("confirm", &["true"], detail),
                );
            }
            let env = env.param("confirm", true);
            let history = setting == "roon_history";
            if (history && enabled) != args.profile_id.is_some()
                || args.profile_id.as_deref().is_some_and(|id| {
                    !(2..=256).contains(&id.len())
                        || !id.len().is_multiple_of(2)
                        || !id.bytes().all(|b| b.is_ascii_hexdigit())
                })
            {
                let detail =
                    "Pass a profile_id from hifi_profiles only when enabling roon_history.";
                return env.refused(
                    detail,
                    Refusal::invalid_parameter("profile_id", &[], detail),
                );
            }
            // Check before any profile lookup and again inside the transaction.
            if history {
                if let Err(error) = require_permission(&state.app_settings()) {
                    return env.failed(error);
                }
            }
            let profile = history.then(|| args.profile_id.unwrap_or_default());
            let result = api::update_settings(state, profile, |current| {
                require_permission(current)?;
                match setting {
                    "roon_history" => (),
                    "roon_direct" => current.capabilities.roon_direct = Some(enabled),
                    "roon_native_writes" => current.capabilities.roon_native_writes = Some(enabled),
                    adapter => {
                        *current
                            .adapters
                            .toggle_mut(adapter)
                            .ok_or(SettingsUpdateError::UnknownSetting)? = enabled;
                        if adapter == "hqplayer" {
                            current.hide_hqp_page = !enabled;
                        }
                    }
                }
                Ok(())
            })
            .await;
            match result {
                Ok(saved) => Ok(env.json_result(&switches(&saved))),
                Err(SettingsUpdateError::Start { .. }) => env.failed(
                    "Could not start the adapter. Check its configuration and read settings again.",
                ),
                Err(error) => env.failed(error),
            }
        }
        _ => {
            let detail = "Choose settings_read or set.";
            Envelope::read(TOOL_NAME, "parse_arguments").refused(
                detail,
                Refusal::invalid_parameter("action", &["settings_read", "set"], detail),
            )
        }
    }
}
