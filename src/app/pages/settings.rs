//! Settings page component.
//!
//! Adapter settings and discovery status using Dioxus resources.

use dioxus::prelude::*;

use crate::app::api::{
    source_label, AppSettings, AppleBridgeStatus, HiphiCompleteRequest, HiphiCompleteResponse,
    HiphiEnrollmentHandoff, HiphiInitiateRequest, HiphiInitiateResponse, HiphiPrepareResponse,
    HqpStatus, LmsConfig, ManagedZone, ManagedZonesResponse, MoveDirection, MqttConfigureRequest,
    MqttStatusResponse, MusicAssistantConfigureRequest, MusicAssistantStatusResponse,
    ProviderAuthResponse, ProviderOAuthStart, RoonConnectionCommand, RoonStatus,
    SpotifyAccountResponse, SpotifyConfigureRequest, SpotifyConfigureResponse, ZoneNameRequest,
    ZoneOrderRequest, ZoneVisibilityRequest, ZonesResponse,
};
use crate::app::components::{ErrorAlert, Layout};
use crate::app::settings_context::{initial_app_settings, use_settings};
use crate::app::sse::use_sse;
use crate::app::theme::{use_theme, Theme};
use crate::app::{McpEndpoint, Route};

/// OpenHome status response
#[derive(Clone, Debug, Default, serde::Deserialize, PartialEq)]
struct OpenHomeStatus {
    device_count: usize,
}

/// UPnP status response
#[derive(Clone, Debug, Default, serde::Deserialize, PartialEq)]
struct UpnpStatus {
    renderer_count: usize,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum CopyState {
    #[default]
    Idle,
    #[cfg(target_arch = "wasm32")]
    Copying,
    #[cfg(target_arch = "wasm32")]
    Copied,
    #[cfg(target_arch = "wasm32")]
    Failed,
}

impl CopyState {
    fn label(self, idle_label: &'static str) -> &'static str {
        match self {
            Self::Idle => idle_label,
            #[cfg(target_arch = "wasm32")]
            Self::Copying => "Copying…",
            #[cfg(target_arch = "wasm32")]
            Self::Copied => "Copied",
            #[cfg(target_arch = "wasm32")]
            Self::Failed => "Copy failed",
        }
    }
}

fn copy_to_clipboard(value: String, state: Signal<CopyState>) {
    #[cfg(target_arch = "wasm32")]
    {
        use wasm_bindgen::JsCast;

        let mut state = state;

        let Some(window) = web_sys::window() else {
            state.set(CopyState::Failed);
            return;
        };

        let clipboard = js_sys::Reflect::get(
            window.navigator().as_ref(),
            &wasm_bindgen::JsValue::from_str("clipboard"),
        )
        .ok()
        .filter(|value| !value.is_null() && !value.is_undefined())
        .and_then(|value| value.dyn_into::<web_sys::Clipboard>().ok());

        if let Some(clipboard) = clipboard {
            state.set(CopyState::Copying);
            let promise = clipboard.write_text(&value);
            spawn(async move {
                let next = if wasm_bindgen_futures::JsFuture::from(promise).await.is_ok() {
                    CopyState::Copied
                } else {
                    CopyState::Failed
                };
                show_copy_result(state, next);
            });
            return;
        }

        let next = if copy_to_clipboard_legacy(&window, &value) {
            CopyState::Copied
        } else {
            CopyState::Failed
        };
        show_copy_result(state, next);
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        // Event handlers run in the hydrated WASM client, never during SSR.
        let _ = (value, state);
    }
}

const RESET_PAIRING_EFFECT: &str = "UHC forgets only this installation’s local Cloud pairing. Remote control stops until you pair again. Your HiPhi Cloud account, installation identity, settings, music and players stay unchanged.";

#[component]
fn HiphiCloudPairing() -> Element {
    let connection = crate::app::cloud_connection::use_cloud_connection();
    let status_failed = matches!(&*connection.status.read(), Some(Err(_)));
    let status = (connection.last_confirmed)();
    let resetting = (connection.resetting)();

    rsx! {
        section { class: "mb-8", aria_labelledby: "hiphi-cloud-heading",
            div { class: "mb-4",
                h2 { id: "hiphi-cloud-heading", class: "text-xl font-semibold", "Connect HiPhi Cloud" }
                p { class: "text-muted text-sm",
                    "HiPhi Cloud adds secure remote and Garmin control while local listening stays local. "
                    a { href: "https://hiphi.audio/#cloud", target: "_blank", rel: "noopener noreferrer", "Why sign up?" }
                }
            }
            div { class: "card p-5 sm:p-6 space-y-6",
                if status_failed {
                    p { role: "alert", "UHC couldn’t check its Cloud connection. Try again shortly; you don’t need to start pairing again." }
                } else if let Some(status) = status {
                    if status.paired {
                        div {
                            if !status.needs_pairing_attention() {
                                div { class: if status.connector_state == "online" { "status-ok" } else { "text-secondary" }, role: "status",
                                    p { class: "font-medium", "This UHC installation is paired." }
                                    if status.pause_reason.is_none() {
                                        p { class: "mt-1", "{status.display_state()}" }
                                    }
                                    if status.connector_state == "offline" && status.pause_reason.is_none() {
                                        p { class: "mt-2 text-sm", "UHC retries automatically. During an outage, retries slow to about once every 15 minutes to limit Cloud usage." }
                                    }
                                }
                            }
                            crate::app::cloud_connection::CloudConnectionNotice {}
                            if let Some(installation_id) = status.reset_installation_id().map(str::to_owned) {
                                p { class: "mt-2 text-xs text-muted break-all", "Installation ID: {installation_id}" }
                                p { class: "mt-3 text-sm text-secondary", "{RESET_PAIRING_EFFECT}" }
                                button {
                                    r#type: "button",
                                    class: if status.needs_pairing_attention() { "btn btn-primary mt-3" } else { "btn btn-outline mt-3" },
                                    disabled: resetting || (connection.busy)(),
                                    onclick: move |_| {
                                        if browser_confirm(&format!("Reset pairing for installation {installation_id}?\n\n{RESET_PAIRING_EFFECT}")) {
                                            connection.reset(installation_id.clone());
                                        }
                                    },
                                    if resetting { "Resetting pairing…" } else { "Reset Cloud pairing…" }
                                }
                            }
                        }
                    } else {
                        HiphiEnrollment {}
                    }
                } else {
                    p { class: "text-sm text-secondary", "Checking this installation’s HiPhi Cloud connection…" }
                }
                if let Some(message) = (connection.reset_error)() {
                    p { class: "status-err break-all", role: "alert", "UHC couldn’t confirm the pairing reset. {message}" }
                }
            }
        }
    }
}

// Keep one-use credentials and completion feedback scoped to a single enrollment.
// Once paired, unmounting this form also cancels any pending enrollment work.
#[component]
fn HiphiEnrollment() -> Element {
    let mut action = use_signal(ProviderActionState::default);
    let mut error = use_signal(|| None::<String>);
    let mut prepared = use_signal(|| None::<HiphiPrepareResponse>);
    let mut handoff = use_signal(|| None::<HiphiEnrollmentHandoff>);
    let mut initiated = use_signal(|| None::<HiphiInitiateResponse>);
    let mut account_id = use_signal(String::new);
    let mut completed = use_signal(|| None::<HiphiCompleteResponse>);
    let public_key_copy = use_signal(CopyState::default);
    let pairing_id_copy = use_signal(CopyState::default);
    let pairing_secret_copy = use_signal(CopyState::default);
    let mut pairing_status = crate::app::cloud_connection::use_cloud_connection().status;

    let prepare = move |_| {
        action.set(ProviderActionState::Loading);
        error.set(None);
        spawn(async move {
            match crate::app::api::post_json::<serde_json::Value, HiphiPrepareResponse>(
                "/api/hiphi/pairing/prepare",
                &serde_json::json!({}),
            )
            .await
            {
                Ok(response) => {
                    prepared.set(Some(response));
                    action.set(ProviderActionState::Success);
                }
                Err(message) => {
                    action.set(ProviderActionState::Failed);
                    error.set(crate::app::api::suppress_controller_unauthorized(message));
                }
            }
        });
    };

    let start_pairing = move |_| {
        let Some(enrollment) = handoff() else {
            error.set(Some(
                "Choose the enrollment file downloaded from HiPhi Cloud first.".to_string(),
            ));
            return;
        };
        action.set(ProviderActionState::Loading);
        error.set(None);
        spawn(async move {
            let request = HiphiInitiateRequest { enrollment };
            match crate::app::api::post_json::<HiphiInitiateRequest, HiphiInitiateResponse>(
                "/api/hiphi/pairing/initiate",
                &request,
            )
            .await
            {
                Ok(response) => {
                    initiated.set(Some(response));
                    action.set(ProviderActionState::Success);
                }
                Err(message) => {
                    action.set(ProviderActionState::Failed);
                    error.set(crate::app::api::suppress_controller_unauthorized(message));
                }
            }
        });
    };

    let complete_pairing = move |_| {
        let account = account_id().trim().to_string();
        if account.is_empty() {
            error.set(Some(
                "Paste the account ID shown after confirming the installation in HiPhi Cloud."
                    .to_string(),
            ));
            return;
        }
        action.set(ProviderActionState::Loading);
        error.set(None);
        spawn(async move {
            match crate::app::api::post_json::<HiphiCompleteRequest, HiphiCompleteResponse>(
                "/api/hiphi/pairing/complete",
                &HiphiCompleteRequest {
                    account_id: account,
                },
            )
            .await
            {
                Ok(response) if response.paired => {
                    completed.set(Some(response));
                    pairing_status.restart();
                    action.set(ProviderActionState::Success);
                }
                Ok(_) => {
                    action.set(ProviderActionState::Failed);
                    error.set(Some("HiPhi Cloud did not confirm pairing.".to_string()));
                }
                Err(message) => {
                    action.set(ProviderActionState::Failed);
                    error.set(crate::app::api::suppress_controller_unauthorized(message));
                }
            }
        });
    };

    rsx! {
        if let Some(result) = completed() {
            div { class: "mt-4 status-ok", role: "status",
                p { class: "font-medium", "This UHC installation is paired." }
                if result.restart_required { p { class: "mt-1", "The connector could not start automatically. Restart Unified Hi-Fi Control using this installation’s normal restart control." } }
            }
        } else {
            div { class: "space-y-6",
                div {
                    h3 { class: "font-semibold", "1. Prepare this UHC installation" }
                    p { class: "mt-1 text-sm text-secondary", "The private installation key stays with this UHC installation. Only its public key is shown." }
                    button {
                        r#type: "button",
                        class: "btn btn-primary mt-3",
                        disabled: matches!(action(), ProviderActionState::Loading),
                        onclick: prepare,
                        if prepared().is_some() { "Show installation identity" } else { "Prepare installation identity" }
                    }
                    if let Some(identity) = prepared() {
                        div { class: "mt-4 rounded-md border border-default bg-elevated p-4",
                            label { class: "text-sm font-medium", "Installation public key" }
                            div { class: "mt-2 flex flex-col gap-2 sm:flex-row",
                                code { class: "min-w-0 flex-1 break-all", "{identity.installation_public_key}" }
                                button {
                                    r#type: "button", class: "btn btn-outline shrink-0",
                                    onclick: move |_| copy_to_clipboard(identity.installation_public_key.clone(), public_key_copy),
                                    "{public_key_copy().label(\"Copy public key\")}"
                                }
                            }
                            p { class: "mt-3 text-xs text-muted", "Fingerprint: {identity.installation_fingerprint}" }
                            a { class: "btn btn-primary mt-4", href: "https://app.hiphi.audio/", target: "_blank", rel: "noopener noreferrer", "Open HiPhi Cloud" }
                        }
                    }
                }

                div { class: "border-t border-default pt-6",
                    h3 { class: "font-semibold", "2. Import the one-use handoff" }
                    p { class: "mt-1 text-sm text-secondary", "In HiPhi Cloud, paste the public key above and download the enrollment file. It expires after five minutes." }
                    label { class: "mt-3 block text-sm font-medium", r#for: "hiphi-enrollment-file", "Choose enrollment file" }
                    input {
                        id: "hiphi-enrollment-file",
                        r#type: "file",
                        accept: "application/json,.json",
                        class: "mt-2 block w-full text-sm",
                        onchange: move |event| {
                            let Some(file) = event.files().into_iter().next() else { return; };
                            if file.size() > 4096 {
                                error.set(Some("The enrollment file is larger than the supported contract.".to_string()));
                                return;
                            }
                            spawn(async move {
                                match file.read_string().await
                                    .map_err(|read_error| read_error.to_string())
                                    .and_then(|contents| serde_json::from_str::<HiphiEnrollmentHandoff>(&contents).map_err(|parse_error| parse_error.to_string()))
                                {
                                    Ok(enrollment) => { handoff.set(Some(enrollment)); error.set(None); }
                                    Err(message) => { handoff.set(None); error.set(Some(format!("That is not a valid HiPhi enrollment file: {message}"))); }
                                }
                            });
                        }
                    }
                    button {
                        r#type: "button",
                        class: "btn btn-primary mt-3",
                        disabled: handoff().is_none() || matches!(action(), ProviderActionState::Loading),
                        onclick: start_pairing,
                        "Start pairing"
                    }
                    if let Some(pairing) = initiated() {
                        div { class: "mt-4 rounded-md border border-default bg-elevated p-4 space-y-3",
                            p { class: "font-medium", "Return to HiPhi Cloud and claim this pending UHC installation." }
                            label { class: "text-sm font-medium", "Pairing ID" }
                            div { class: "flex flex-col gap-2 sm:flex-row",
                                code { class: "min-w-0 flex-1 break-all", "{pairing.pairing_id}" }
                                button { r#type: "button", class: "btn btn-outline shrink-0", onclick: move |_| copy_to_clipboard(pairing.pairing_id.clone(), pairing_id_copy), "{pairing_id_copy().label(\"Copy ID\")}" }
                            }
                            label { class: "text-sm font-medium", "One-time pairing secret" }
                            div { class: "flex flex-col gap-2 sm:flex-row",
                                code { class: "min-w-0 flex-1 break-all", "{pairing.pairing_secret}" }
                                button { r#type: "button", class: "btn btn-outline shrink-0", onclick: move |_| copy_to_clipboard(pairing.pairing_secret.clone(), pairing_secret_copy), "{pairing_secret_copy().label(\"Copy secret\")}" }
                            }
                            p { class: "text-sm font-medium", "Pairing fingerprint" }
                            code { class: "block break-all", "{pairing.installation_fingerprint}" }
                        }
                    }
                }

                div { class: "border-t border-default pt-6",
                    h3 { class: "font-semibold", "3. Complete pairing" }
                    p { class: "mt-1 text-sm text-secondary", "After confirming the exact fingerprint in HiPhi Cloud, paste the account ID it shows." }
                    label { class: "mt-3 block text-sm font-medium", r#for: "hiphi-account-id", "HiPhi account ID" }
                    input { id: "hiphi-account-id", class: "input mt-2 w-full", value: "{account_id}", oninput: move |event| account_id.set(event.value()) }
                    button { r#type: "button", class: "btn btn-primary mt-3", disabled: initiated().is_none() || matches!(action(), ProviderActionState::Loading), onclick: complete_pairing, "Complete pairing" }
                }
                if let Some(message) = error() { p { class: "status-err", role: "alert", "{message}" } }
            }
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
enum ProviderActionState {
    #[default]
    Idle,
    Loading,
    Success,
    Failed,
}

/// A Settings switch is persisted server-side before the page is refreshed.
/// This keeps adapter lifecycle changes transactional and gives the next page
/// render one authoritative configuration to hydrate from.
#[derive(Clone)]
enum SettingsToggle {
    RoonHistory(String),
    Adapter(AdapterToggle, bool),
    HideKnobs(bool),
    RoonDirect(bool),
    RoonNativeWrites(bool),
    McpAdmin(bool),
}

#[derive(Clone, Copy)]
enum AdapterToggle {
    Roon,
    Lms,
    OpenHome,
    Upnp,
    HqPlayer,
    Spotify,
    AppleMusic,
    MusicAssistant,
    Devices,
    Mqtt,
}

fn settings_with_toggle(mut settings: AppSettings, toggle: SettingsToggle) -> AppSettings {
    // Never replay a session command or a stale permission from the snapshot.
    settings.capabilities = Default::default();
    match toggle {
        SettingsToggle::Adapter(AdapterToggle::Roon, enabled) => settings.adapters.roon = enabled,
        SettingsToggle::Adapter(AdapterToggle::Lms, enabled) => settings.adapters.lms = enabled,
        SettingsToggle::Adapter(AdapterToggle::OpenHome, enabled) => {
            settings.adapters.openhome = enabled
        }
        SettingsToggle::Adapter(AdapterToggle::Upnp, enabled) => settings.adapters.upnp = enabled,
        SettingsToggle::Adapter(AdapterToggle::HqPlayer, enabled) => {
            settings.adapters.hqplayer = enabled;
            settings.hide_hqp_page = !enabled;
        }
        SettingsToggle::Adapter(AdapterToggle::Spotify, enabled) => {
            settings.adapters.spotify = enabled
        }
        SettingsToggle::Adapter(AdapterToggle::AppleMusic, enabled) => {
            settings.adapters.applemusic = enabled
        }
        SettingsToggle::Adapter(AdapterToggle::MusicAssistant, enabled) => {
            settings.adapters.musicassistant = enabled
        }
        SettingsToggle::Adapter(AdapterToggle::Devices, enabled) => {
            settings.adapters.devices = enabled
        }
        SettingsToggle::Adapter(AdapterToggle::Mqtt, enabled) => settings.adapters.mqtt = enabled,
        SettingsToggle::HideKnobs(enabled) => settings.hide_knobs_page = !enabled,
        SettingsToggle::McpAdmin(enabled) => settings.capabilities.mcp_admin = Some(enabled),
        SettingsToggle::RoonDirect(enabled) => settings.capabilities.roon_direct = Some(enabled),
        SettingsToggle::RoonNativeWrites(enabled) => {
            settings.capabilities.roon_native_writes = Some(enabled);
        }
        SettingsToggle::RoonHistory(profile) => {
            settings.capabilities.roon_history_profile_id = Some(profile);
        }
    }
    settings
}

#[cfg(target_arch = "wasm32")]
fn reload_settings_page() {
    if let Some(window) = web_sys::window() {
        let _ = window.location().reload();
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn reload_settings_page() {}

#[cfg(target_arch = "wasm32")]
fn show_settings_save_error(error: &str) {
    if let Some(window) = web_sys::window() {
        let _ = window.alert_with_message(&format!(
            "UHC could not apply that change. Your previous setting is still active.\n\n{error}"
        ));
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn show_settings_save_error(_error: &str) {}

fn persist_settings_then_reload(requested: impl serde::Serialize + 'static) {
    spawn(async move {
        let result =
            crate::app::api::post_json::<_, serde_json::Value>("/api/settings", &requested)
                .await
                .and_then(|response| settings_write_error(&response).map_or(Ok(()), Err));

        if let Err(error) = result {
            show_settings_save_error(&error);
        }
        reload_settings_page();
    });
}

const ROON_EDITS_LABEL: &str = "Allow edits through the direct Roon connection";

#[component]
fn FeatureToggle(
    label: &'static str,
    enabled: bool,
    #[props(default)] disabled: bool,
    onclick: EventHandler<MouseEvent>,
) -> Element {
    rsx! {
        button {
            r#type: "button",
            class: "feature-toggle shrink-0",
            role: "switch",
            aria_label: label,
            disabled,
            // ARIA attributes are string-valued. Keeping this explicit avoids
            // Dioxus interpreting a Rust bool differently between SSR and the
            // browser's hydration pass.
            aria_checked: if enabled { "true" } else { "false" },
            "data-settings-toggle": match label {
                "Enable Roon" => "adapters.roon",
                "Enable OpenHome" => "adapters.openhome",
                "Enable UPnP/DLNA" => "adapters.upnp",
                "Enable LMS" => "adapters.lms",
                "Enable HQPlayer" => "adapters.hqplayer",
                "Enable Spotify" => "adapters.spotify",
                "Enable Apple Music" => "adapters.applemusic",
                "Enable receiver and amplifier control" => "adapters.devices",
                "Enable MQTT/Home Assistant" => "adapters.mqtt",
                "Show Controllers page" => "hide_knobs_page",
                "Allow direct Roon connection" => "capabilities.roon_direct",
                ROON_EDITS_LABEL => "capabilities.roon_native_writes",
                "Allow agents to manage settings via MCP" => "capabilities.mcp_admin",
                _ => "",
            },
            onclick: move |event| onclick.call(event),
            span { class: "feature-toggle__knob", aria_hidden: "true" }
            span { class: "sr-only", "{label}" }
        }
    }
}

struct RoonAction {
    label: &'static str,
    command: RoonConnectionCommand,
}

// A command must not replace settings changed by another controller.
fn roon_command_request(command: &RoonConnectionCommand) -> serde_json::Value {
    serde_json::json!({"capabilities": {"roon_connection": command}})
}

fn roon_action(status: &RoonStatus) -> Option<RoonAction> {
    let direct = status.direct.as_ref()?;
    let session_id = direct.session_id.as_deref().filter(|id| !id.is_empty())?;
    let (action, label) = match direct.state.as_str() {
        "available" if !status.connected && !direct.temporary => {
            ("use_while_waiting", "Use direct while waiting")
        }
        "stopped" if status.connected && !direct.temporary => ("start", "Resume direct connection"),
        "connecting" | "ready" | "unavailable" => ("stop", "Stop direct connection"),
        _ => return None,
    };
    Some(RoonAction {
        label,
        command: RoonConnectionCommand {
            action: action.into(),
            session_id: session_id.into(),
        },
    })
}

#[derive(serde::Deserialize)]
struct HistoryProfile {
    id: String,
    name: Option<String>,
}

#[component]
fn RoonHistoryChoice(
    saved: String,
    zone: Option<String>,
    disabled: bool,
    on_save: EventHandler<String>,
) -> Element {
    #[derive(serde::Deserialize)]
    struct Profiles {
        profiles: Vec<HistoryProfile>,
    }
    #[derive(serde::Deserialize)]
    struct Reply {
        data: Profiles,
    }

    let ready = zone.is_some();
    let mut selected = use_signal(|| saved.clone());
    let mut profiles = use_resource(use_reactive!(|zone| async move {
        let body = serde_json::json!({"zone_id": zone?});
        crate::app::api::post_json::<_, Reply>("/api/profiles", &body)
            .await
            .ok()
            .map(|reply| reply.data.profiles)
    }));
    let result = profiles.read();
    let choices = result
        .as_ref()
        .and_then(Option::as_deref)
        .unwrap_or_default();
    let missing = !saved.is_empty() && !choices.iter().any(|p| p.id == saved);
    let changed = *selected.read() != saved
        && (selected.read().is_empty() || choices.iter().any(|p| p.id == *selected.read()));
    rsx! {
        div { class: "border-t border-default pt-5",
            label { r#for: "roon-history-profile", class: "font-medium", "Roon listening history" }
            p { id: "roon-history-help", class: "text-secondary text-sm",
                "Share up to 28 days of one profile’s past plays with MCP clients. Roon doesn’t identify rooms. No edit permission needed."
            }
            div { class: "mt-3 flex flex-wrap items-center gap-2",
                select {
                    id: "roon-history-profile",
                    class: "input w-auto max-w-full min-w-48",
                    aria_describedby: "roon-history-help",
                    disabled: disabled || (choices.is_empty() && saved.is_empty()),
                    onchange: move |event| selected.set(event.value()),
                    option { value: "", selected: selected.read().is_empty(), "Off" }
                    if missing {
                        option { value: "{saved}", selected: *selected.read() == saved, "Saved profile (unavailable)" }
                    }
                    for profile in choices {
                        option {
                            key: "{profile.id}",
                            value: "{profile.id}",
                            selected: profile.id == *selected.read(),
                            if let Some(name) = profile.name.as_deref().filter(|name| !name.trim().is_empty()) {
                                "{name}"
                            } else {
                                "Unnamed profile"
                            }
                            if choices.iter().filter(|p| p.name == profile.name).nth(1).is_some() {
                                " ({profile.id})"
                            }
                        }
                    }
                }
                button {
                    r#type: "button",
                    class: "btn btn-outline disabled:opacity-50",
                    disabled: disabled || !changed,
                    onclick: move |_| on_save.call(selected()),
                    if selected.read().is_empty() && !saved.is_empty() {
                        "Stop importing"
                    } else {
                        "Import history"
                    }
                }
            }
            p { class: "mt-2 text-sm text-secondary", role: "status",
                if !ready {
                    "Connect directly to your paired Roon Server to choose a profile."
                } else if result.is_none() {
                    "Loading profiles…"
                } else if choices.is_empty() || missing {
                    "Can’t find the profile on this server. "
                    button { r#type: "button", class: "underline", onclick: move |_| profiles.restart(), "Reload profiles" }
                } else if !saved.is_empty() {
                    "UHC refreshes every 15 minutes. Choose Off to clear imported plays."
                }
            }
        }
    }
}

#[component]
fn ServerCapabilities(
    enabled: bool,
    direct_allowed: bool,
    writes_allowed: bool,
    history_profile: String,
    managed_zones: Resource<Option<ManagedZonesResponse>>,
    mcp_admin: bool,
    loaded: bool,
    settings_failed: bool,
    status: Resource<Option<RoonStatus>>,
    on_toggle: EventHandler<SettingsToggle>,
) -> Element {
    let mut saving = use_signal(|| false);
    let disabled = !loaded || saving();
    let result = status.read();
    let current = result.as_ref().and_then(Option::as_ref);
    let direct = current.and_then(|s| s.direct.as_ref());
    let paired_session = direct
        .filter(|d| enabled && direct_allowed && d.state == "ready" && !d.temporary)
        .and_then(|d| d.session_id.as_deref());
    let history_zone = paired_session.and_then(|_| {
        let zones = managed_zones.read();
        let zones = &zones.as_ref()?.as_ref()?.zones;
        zones
            .iter()
            .find(|z| z.zone_id.starts_with("roon:") && !z.hidden)
            .map(|z| z.zone_id.clone())
    });
    let action = if enabled && direct_allowed && loaded {
        current.and_then(roon_action)
    } else {
        None
    };

    rsx! {
        section { class: "mb-8", aria_labelledby: "capabilities-heading",
            h2 { id: "capabilities-heading", class: "mb-4 text-xl font-semibold", "Capabilities" }
            div { class: "card p-4 sm:p-6 space-y-5",
                div {
                    h3 { class: "font-semibold", "Official Roon extension" }
                    p { class: "mt-1 text-sm text-secondary break-words", role: "status",
                        if settings_failed {
                            "UHC couldn’t load your Roon permissions. "
                            button {
                                r#type: "button",
                                class: "underline",
                                onclick: move |_| reload_settings_page(),
                                "Reload settings"
                            }
                        } else if !enabled {
                            "Turn on Roon in Features to connect."
                        } else if !loaded || result.is_none() {
                            "Checking the extension…"
                        } else if let Some(status) = current {
                            if status.connected {
                                span { class: "status-ok",
                                    if let Some(name) = &status.core_name {
                                        "Connected to {name}. "
                                    } else {
                                        "Connected. "
                                    }
                                }
                                "UHC uses the extension for every action it supports."
                            } else {
                                "In Roon, open Settings → Extensions and enable "
                                strong { "Unified Hi-Fi Control" }
                                ". UHC switches to the extension automatically after approval."
                            }
                        } else {
                            "UHC couldn’t check the Roon connection. Retrying automatically."
                        }
                    }
                }

                div { class: "border-t border-default pt-5 flex items-start gap-4",
                    FeatureToggle {
                        label: "Allow direct Roon connection",
                        enabled: direct_allowed,
                        disabled,
                        onclick: move |_| {
                            saving.set(true);
                            on_toggle.call(SettingsToggle::RoonDirect(!direct_allowed));
                        }
                    }
                    div { class: "min-w-0",
                        p { class: "font-medium", "Allow direct Roon connection" }
                        p { class: "text-secondary text-sm",
                            "Browse profiles, Favorites and Listen Later on your paired Roon Server. This unofficial connection works without edit permission. Choose a profile below to import past plays."
                        }
                        if enabled && direct_allowed {
                            if let Some(direct) = direct {
                                div { class: "mt-2 text-sm break-words", role: "status",
                                    if let Some(server) = &direct.server {
                                        strong { "{server}: " }
                                    }
                                    match direct.state.as_str() {
                                        "disabled" => rsx! { "Direct connection is off." },
                                        "waiting" => rsx! { "Looking for a Roon Server…" },
                                        "available" => rsx! { "Waiting for extension approval. You can allow playback for this session only, without library edits." },
                                        "connecting" => rsx! { "Connecting directly…" },
                                        "ready" => rsx! { span { class: "status-ok", "Direct connection ready." } },
                                        "unavailable" => rsx! { "Can’t connect directly. UHC will retry automatically." },
                                        "stopped" => rsx! { "Direct connection stopped." },
                                        "unsupported" => rsx! { "UHC can’t verify this server for a direct connection. Use the extension instead." },
                                        _ => rsx! { "Direct connection status unknown." },
                                    }
                                    if direct.temporary {
                                        " This session allows playback only and ends when you approve the extension."
                                    } else if direct.state == "ready" {
                                        if direct.writes_enabled {
                                            " Edits allowed."
                                        } else {
                                            " Read-only."
                                        }
                                    }
                                }
                            } else if current.is_some() {
                                p { class: "mt-2 text-sm text-secondary", "Direct connection status unavailable." }
                            }
                            if let Some(RoonAction { label, command }) = action {
                                button {
                                    r#type: "button",
                                    class: "btn btn-outline mt-3 disabled:opacity-50",
                                    disabled,
                                    onclick: move |_| {
                                        if !*saving.peek() {
                                            saving.set(true);
                                            persist_settings_then_reload(roon_command_request(&command));
                                        }
                                    },
                                    "{label}"
                                }
                            }
                        }
                    }
                }

                RoonHistoryChoice {
                    saved: history_profile,
                    zone: history_zone,
                    disabled,
                    on_save: move |profile| {
                        saving.set(true);
                        on_toggle.call(SettingsToggle::RoonHistory(profile));
                    },
                }

                div { class: "border-t border-default pt-5 flex items-start gap-4",
                    FeatureToggle {
                        label: ROON_EDITS_LABEL,
                        enabled: writes_allowed,
                        disabled,
                        onclick: move |_| {
                            saving.set(true);
                            on_toggle.call(SettingsToggle::RoonNativeWrites(!writes_allowed));
                        }
                    }
                    div {
                        p { class: "font-medium", "{ROON_EDITS_LABEL}" }
                        p { class: "text-secondary text-sm", "Turn this on to let apps and agents:" }
                        ul { class: "my-2 list-disc pl-5 text-sm text-secondary space-y-1",
                            li { "Add or remove Favorites." }
                            li { "Manage Listen Later." }
                            li { "Add albums to your library." }
                            li { "Edit playlists and remove queued tracks." }
                        }
                        p { class: "text-secondary text-sm",
                            "These changes appear in Roon and require an approved extension. Leave this off for browsing and normal playback."
                        }
                    }
                }

                div { class: "border-t border-default pt-5 flex items-start gap-4",
                    FeatureToggle {
                        label: "Allow agents to manage settings via MCP",
                        enabled: mcp_admin,
                        disabled,
                        onclick: move |_| {
                            saving.set(true);
                            on_toggle.call(SettingsToggle::McpAdmin(!mcp_admin));
                        }
                    }
                    div {
                        p { class: "font-medium", "Allow agents to manage settings via MCP (alpha)" }
                        p { class: "text-secondary text-sm",
                            "Any MCP client can turn adapters on or off, allow Roon edits and choose whose Roon history to share. Enable only on a trusted network."
                        }
                    }
                }
            }
        }
    }
}

fn settings_write_error(response: &serde_json::Value) -> Option<String> {
    if response.get("ok").and_then(serde_json::Value::as_bool) == Some(true) {
        return None;
    }
    Some(
        response
            .get("error")
            .and_then(serde_json::Value::as_str)
            .filter(|message| !message.is_empty())
            .unwrap_or("UHC could not apply that change. Your previous setting was restored.")
            .to_string(),
    )
}

impl ProviderActionState {
    fn message(self) -> Option<&'static str> {
        match self {
            Self::Idle | Self::Loading => None,
            Self::Success => Some("Updated."),
            Self::Failed => Some("Something went wrong. Try again or open Client settings."),
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn redirect_to(url: &str) -> Result<(), String> {
    web_sys::window()
        .ok_or_else(|| "Browser window is unavailable".to_string())?
        .location()
        .set_href(url)
        .map_err(|error| format!("Could not open provider authorization: {error:?}"))
}

#[cfg(not(target_arch = "wasm32"))]
fn redirect_to(_url: &str) -> Result<(), String> {
    Err("Provider authorization is available in the browser".to_string())
}

/// Bring an element into view by id. Used after "Save client settings":
/// saving collapses the client-settings editor, and without an explicit
/// scroll the browser anchors somewhere below the Connect button, forcing
/// the user to scroll back up and reorient before the very next step.
#[cfg(target_arch = "wasm32")]
fn scroll_to_element(id: &str) {
    if let Some(element) = web_sys::window()
        .and_then(|window| window.document())
        .and_then(|document| document.get_element_by_id(id))
    {
        element.scroll_into_view();
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn scroll_to_element(_id: &str) {}

#[cfg(target_arch = "wasm32")]
fn current_location_search() -> Option<String> {
    let window = web_sys::window()?;
    if let Ok(search) = window.location().search() {
        if !search.is_empty() {
            return Some(search);
        }
    }
    // The router normalizes the URL -- dropping the OAuth-return query --
    // before this page's first client render, so `location.search` is
    // already empty by the time anything here can read it (#597 probe
    // finding). The browser keeps the document's original navigation URL in
    // the performance timeline; recover the query from there. Memoized
    // (idempotently -- hydration can initialize the page's hooks more than
    // once) so every reader in this document sees the same value; a real
    // reload of the normalized URL naturally clears it, because the fresh
    // navigation entry carries no query.
    use std::sync::OnceLock;
    static NAVIGATION_QUERY: OnceLock<Option<String>> = OnceLock::new();
    NAVIGATION_QUERY
        .get_or_init(|| {
            let entries = window.performance()?.get_entries_by_type("navigation");
            let entry = entries.get(0);
            use wasm_bindgen::JsCast;
            let entry = entry.dyn_ref::<web_sys::PerformanceEntry>()?;
            let name = entry.name();
            let (_, query) = name.split_once('?')?;
            Some(format!("?{query}"))
        })
        .clone()
}

#[cfg(not(target_arch = "wasm32"))]
fn current_location_search() -> Option<String> {
    // Event handlers and the initial location query only exist in the
    // hydrated WASM client; the SSR render always shows no callback feedback.
    None
}

fn callback_feedback() -> Option<CallbackFeedback> {
    spotify_callback_feedback(&current_location_search()?)
}

const DEFAULT_SPOTIFY_REDIRECT_URI: &str = "https://app.hiphi.audio/api/spotify/callback";

/// Per-step info (ⓘ) disclosure panel for the Spotify stepper (#597).
/// Written as full literals so Tailwind's `.rs` source scan keeps every
/// utility. The closed variant still reveals on hover (`group-hover`) for
/// mouse users; touch and keyboard users pin it open with the ⓘ button,
/// which swaps in the open variant and sets `aria-expanded`.
const SPOTIFY_INFO_PANEL_OPEN: &str = "absolute right-0 top-full z-20 mt-1 w-72 max-w-[85vw] rounded-md border border-default bg-elevated p-3 text-left text-xs text-secondary shadow-lg";
const SPOTIFY_INFO_PANEL_CLOSED: &str = "absolute right-0 top-full z-20 mt-1 w-72 max-w-[85vw] rounded-md border border-default bg-elevated p-3 text-left text-xs text-secondary shadow-lg hidden group-hover:block";

/// The same ⓘ disclosure for the MQTT section (#605), which needs one panel
/// rather than the stepper's one-per-step. Anchored `left-0` because it
/// hangs off a heading at the left edge, where the Spotify panel's
/// right-anchoring would push it off-screen.
const MQTT_INFO_PANEL_OPEN: &str = "absolute left-0 top-full z-20 mt-1 w-80 max-w-[85vw] rounded-md border border-default bg-elevated p-3 text-left text-xs text-secondary shadow-lg";
const MQTT_INFO_PANEL_CLOSED: &str = "absolute left-0 top-full z-20 mt-1 w-80 max-w-[85vw] rounded-md border border-default bg-elevated p-3 text-left text-xs text-secondary shadow-lg hidden group-hover:block";

/// How often Settings re-reads `/api/mqtt/status` while the publisher is on
/// (#607). A broker going away produces no SSE event, so without this the
/// section would keep claiming whatever was true when the page loaded.
const MQTT_STATUS_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

/// After Save, how often and how many times to re-read the status while
/// waiting for the new broker settings to produce a verdict. Stops early on
/// the first status that has one - see [`mqtt_status_settled`].
const MQTT_POST_SAVE_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);
const MQTT_POST_SAVE_POLL_ATTEMPTS: u32 = 15;

/// Shown under the port when it is 8123: the port people copy out of their
/// Home Assistant URL, which is the web UI, not the broker.
pub(crate) const MQTT_HA_WEB_PORT_WARNING: &str =
    "8123 is Home Assistant's web port. Mosquitto (MQTT) normally listens on 1883.";
/// Shown when Use TLS is ticked against 1883, the plain-MQTT port.
pub(crate) const MQTT_TLS_ON_PLAIN_PORT_WARNING: &str =
    "Port 1883 is usually plain MQTT; TLS brokers normally use 8883.";

/// Inline, non-blocking warnings for broker port/TLS combinations that are
/// almost always a mistake. `port` is the field as typed.
pub(crate) fn mqtt_port_warnings(port: &str, tls: bool) -> Vec<&'static str> {
    match port.trim().parse::<u16>() {
        Ok(8123) => vec![MQTT_HA_WEB_PORT_WARNING],
        Ok(1883) if tls => vec![MQTT_TLS_ON_PLAIN_PORT_WARNING],
        _ => Vec::new(),
    }
}

/// Whether a status read after Save already says how the new settings went:
/// connected, or a failure with its reason. Until then the post-save poll
/// keeps looking.
pub(crate) fn mqtt_status_settled(status: &MqttStatusResponse) -> bool {
    status.is_connected() || status.last_error.is_some()
}

/// Feedback for the Spotify OAuth redirect back to Settings. Kept separate
/// from `callback_feedback`'s `web_sys` lookup so the query-string parsing and
/// per-error-code messaging stay covered by ordinary (non-wasm) unit tests.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CallbackFeedback {
    message: String,
    is_error: bool,
}

/// Parse the `?spotify=...&reason=...` query string Spotify's OAuth callback
/// redirects to (see `oauth_callback` in `src/api/provider_auth.rs`) into a
/// message a non-technical user can act on. Every `code` value produced by
/// that handler must have an arm below so a new failure mode never falls back
/// to the generic message silently.
fn spotify_callback_feedback(search: &str) -> Option<CallbackFeedback> {
    if search.contains("spotify=connected") || search.contains("oauth=success") {
        return Some(CallbackFeedback {
            message: "Spotify connected. Refreshing available devices…".to_string(),
            is_error: false,
        });
    }
    if search.contains("spotify=error") || search.contains("oauth=error") {
        let reason = query_param(search, "reason");
        return Some(CallbackFeedback {
            message: spotify_oauth_error_message(reason.as_deref()),
            is_error: true,
        });
    }
    None
}

/// Extract one query-string parameter's value without pulling in a full URL
/// parser; the callback redirect only ever carries simple ASCII tokens.
fn query_param(search: &str, key: &str) -> Option<String> {
    search
        .trim_start_matches('?')
        .split('&')
        .find_map(|pair| pair.strip_prefix(key)?.strip_prefix('='))
        .map(|value| urlencoding::decode(value).unwrap_or_default().into_owned())
}

/// Map an `oauth_callback` error `code` to an actionable message. Codes come
/// from `error(...)` calls in `src/api/provider_auth.rs::oauth_callback_json`.
fn spotify_oauth_error_message(reason: Option<&str>) -> String {
    match reason {
        Some("invalid_state") | Some("expired_state") => {
            "This Spotify sign-in link expired or was already used. Click Connect Spotify below to start a fresh authorization.".to_string()
        }
        Some("provider_denied") => {
            "Spotify authorization was declined. Click Connect Spotify to try again.".to_string()
        }
        Some("provider_oauth_error") | Some("missing_authorization_code") => {
            "Spotify did not return an authorization code. Click Connect Spotify to try again.".to_string()
        }
        Some("token_exchange_failed") => {
            "Spotify rejected the sign-in exchange. Confirm that the fixed HiPhi callback shown in step 2 is registered exactly in your Spotify app, then connect again.".to_string()
        }
        Some("token_storage_failed") => {
            "Spotify authorized, but the token could not be saved on this UHC server. Check the server's credential storage and try Connect again.".to_string()
        }
        Some("oauth_not_configured") | Some("invalid_client_configuration") => {
            "Spotify client settings are missing or invalid. Enter and save your Client ID below before connecting.".to_string()
        }
        Some("hiphi_cloud_required") => {
            "Spotify setup uses HiPhi Cloud for its secure callback. Pair this UHC installation with HiPhi Cloud, then connect again.".to_string()
        }
        Some("hiphi_cloud_unavailable") => {
            "This UHC installation's HiPhi Cloud pairing is unavailable. Repair the pairing, then connect again.".to_string()
        }
        Some("adapter_unavailable") | Some("adapter_start_failed") => {
            "Spotify authorized, but the adapter could not start. Refresh this page and try again.".to_string()
        }
        Some("companion_required") => {
            "This provider is authorized through its companion app, not this OAuth flow.".to_string()
        }
        _ => "Spotify authorization did not complete. Try Connect again or open Client settings.".to_string(),
    }
}

fn zone_state_label(zone: &crate::app::api::Zone) -> &str {
    zone.state.as_deref().unwrap_or("unknown")
}

fn spotify_device_state_label(zone: &crate::app::api::Zone) -> &str {
    match zone_state_label(zone) {
        "playing" => "Playing",
        "paused" => "Paused",
        "unknown" => "No playback reported",
        state => state,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppleMusicStatusState {
    Unpaired,
    PairedWaiting,
    Live,
}

fn apple_music_status_state(status: Option<&AppleBridgeStatus>) -> AppleMusicStatusState {
    let Some(status) = status else {
        return AppleMusicStatusState::Unpaired;
    };

    let companion_paired = status.companions.iter().any(|companion| companion.paired);
    let companion_live = status
        .companions
        .iter()
        .any(|companion| companion.paired && companion.live);

    if status.live || companion_live {
        AppleMusicStatusState::Live
    } else if status.paired || companion_paired {
        AppleMusicStatusState::PairedWaiting
    } else {
        AppleMusicStatusState::Unpaired
    }
}

fn apple_music_live_companion_count(status: Option<&AppleBridgeStatus>) -> usize {
    status
        .map(|status| {
            status
                .companions
                .iter()
                .filter(|companion| companion.paired && companion.live)
                .count()
        })
        .unwrap_or(0)
}

#[cfg(target_arch = "wasm32")]
fn browser_confirm(message: &str) -> bool {
    web_sys::window()
        .and_then(|window| window.confirm_with_message(message).ok())
        .unwrap_or(false)
}

#[cfg(not(target_arch = "wasm32"))]
fn browser_confirm(_message: &str) -> bool {
    false
}

#[cfg(target_arch = "wasm32")]
fn browser_prompt(message: &str, default: &str) -> Option<String> {
    web_sys::window()
        .and_then(|window| {
            window
                .prompt_with_message_and_default(message, default)
                .ok()
        })
        .flatten()
}

#[cfg(not(target_arch = "wasm32"))]
fn browser_prompt(_message: &str, _default: &str) -> Option<String> {
    None
}

#[cfg(target_arch = "wasm32")]
fn show_copy_result(mut state: Signal<CopyState>, result: CopyState) {
    state.set(result);
    spawn(async move {
        dioxus_sdk_time::sleep(std::time::Duration::from_secs(2)).await;
        if state() == result {
            state.set(CopyState::Idle);
        }
    });
}

#[cfg(target_arch = "wasm32")]
fn copy_to_clipboard_legacy(window: &web_sys::Window, value: &str) -> bool {
    use wasm_bindgen::JsCast;

    let result = (|| -> Result<bool, ()> {
        let document = window.document().ok_or(())?;
        let html_document = document
            .clone()
            .dyn_into::<web_sys::HtmlDocument>()
            .map_err(|_| ())?;
        let textarea = document
            .create_element("textarea")
            .map_err(|_| ())?
            .dyn_into::<web_sys::HtmlTextAreaElement>()
            .map_err(|_| ())?;

        textarea.set_value(value);
        textarea.set_attribute("readonly", "").map_err(|_| ())?;
        textarea
            .set_attribute("aria-hidden", "true")
            .map_err(|_| ())?;
        textarea
            .style()
            .set_property("position", "fixed")
            .map_err(|_| ())?;
        textarea
            .style()
            .set_property("inset-inline-start", "-9999px")
            .map_err(|_| ())?;

        let body = document.body().ok_or(())?;
        body.append_child(&textarea).map_err(|_| ())?;
        let _ = textarea.focus();
        textarea.select();

        let copied = html_document.exec_command("copy");
        textarea.remove();

        copied.map_err(|_| ())
    })();

    result.unwrap_or(false)
}

/// Settings page component.
#[component]
pub fn Settings() -> Element {
    let sse = use_sse();
    let theme_ctx = use_theme();
    let settings_ctx = use_settings();
    let mcp_endpoint = use_context::<McpEndpoint>();
    let agent_config = mcp_endpoint.agent_config();
    let config_copy_state = use_signal(CopyState::default);
    let url_copy_state = use_signal(CopyState::default);

    let initial_settings = initial_app_settings();
    // Adapter toggle signals all begin from the same app-root snapshot SSR
    // used, so the first client tree has the same topology as the server tree.
    let mut roon_enabled = use_signal(|| initial_settings.adapters.roon);
    let mut lms_enabled = use_signal(|| initial_settings.adapters.lms);
    let mut openhome_enabled = use_signal(|| initial_settings.adapters.openhome);
    let mut upnp_enabled = use_signal(|| initial_settings.adapters.upnp);
    let mut hqplayer_enabled = use_signal(|| initial_settings.adapters.hqplayer);
    let mut spotify_enabled = use_signal(|| initial_settings.adapters.spotify);
    let mut applemusic_enabled = use_signal(|| initial_settings.adapters.applemusic);
    let mut musicassistant_enabled = use_signal(|| initial_settings.adapters.musicassistant);
    let mut devices_enabled = use_signal(|| initial_settings.adapters.devices);
    let mut mqtt_enabled = use_signal(|| initial_settings.adapters.mqtt);
    let mut roon_direct = use_signal(|| initial_settings.capabilities.roon_direct.unwrap_or(false));
    let mut roon_native_writes =
        use_signal(|| initial_settings.capabilities.roon_native_writes_enabled());

    // Streaming-provider onboarding state. Provider credentials are never
    // rendered or stored in the browser; the backend owns OAuth tokens.
    let mut spotify_action = use_signal(ProviderActionState::default);
    let mut spotify_error = use_signal(|| None::<String>);
    let mut spotify_local_setup_saved = use_signal(|| false);
    // Spotify onboarding stepper (#597). Steps 1 and 2 happen inside
    // Spotify's developer dashboard where UHC cannot observe completion,
    // so each carries a one-tap local attestation; steps 3 and 4 derive
    // purely from server state (client settings saved / account
    // connected), so landing on the page mid-setup resumes at the right
    // step. `spotify_reopen_step` re-expands a completed step without
    // changing its completion.
    let mut spotify_step_app_done = use_signal(|| false);
    let mut spotify_step_callback_done = use_signal(|| false);
    let mut spotify_reopen_step = use_signal(|| None::<u8>);
    // Which step's info (ⓘ) disclosure is pinned open by click/tap; hover
    // reveal is CSS-only (group-hover) so touch and mouse both work.
    let mut spotify_info_open = use_signal(|| None::<u8>);
    // Which action the shared status message belongs to, so errors render
    // inside their own step (3 = save, 4 = connect, 5 = disconnect)
    // rather than as a distant banner.
    let mut spotify_action_scope = use_signal(|| 0u8);
    // True while the redirect URI shown in the browser diverges from what
    // was last saved; sends the stepper back
    // to Save before Connect even when the server is already configured.
    let mut spotify_resave_needed = use_signal(|| false);
    let mut spotify_client_id = use_signal(String::new);
    let spotify_callback_copy_state = use_signal(CopyState::default);
    let mut musicassistant_action = use_signal(ProviderActionState::default);
    let mut musicassistant_error = use_signal(|| None::<String>);
    let mut musicassistant_host = use_signal(String::new);
    let mut musicassistant_port = use_signal(|| "8095".to_string());
    let mut musicassistant_token = use_signal(String::new);
    let mut musicassistant_tls = use_signal(|| true);
    let mut musicassistant_insecure_http = use_signal(|| false);
    let mut mqtt_action = use_signal(ProviderActionState::default);
    let mut mqtt_error = use_signal(|| None::<String>);
    let mut mqtt_host = use_signal(String::new);
    let mut mqtt_port = use_signal(String::new);
    let mut mqtt_username = use_signal(String::new);
    let mut mqtt_password = use_signal(String::new);
    let mut mqtt_base_topic = use_signal(|| "unified-hifi".to_string());
    let mut mqtt_discovery_prefix = use_signal(|| "homeassistant".to_string());
    let mut mqtt_tls = use_signal(|| false);
    // ⓘ disclosure for what the Home Assistant side has to do (#605).
    let mut mqtt_info_open = use_signal(|| false);
    // The same disclosure for the integration card (#613).
    let mut ha_info_open = use_signal(|| false);
    // When the add-on supplies the broker there is nothing for the user to
    // fill in, so the manual form starts collapsed rather than sitting there
    // pre-filled and inviting them to re-enter settings they never chose.
    let mut mqtt_manual_open = use_signal(|| false);
    let mut confirmed_settings = use_signal(|| None::<AppSettings>);

    // Hide knobs signal (LMS/HQPlayer visibility follows adapter enabled state)
    let mut hide_knobs = use_signal(|| initial_settings.hide_knobs_page);

    // Load settings resource
    let settings = use_resource(|| async {
        crate::app::api::fetch_json::<AppSettings>("/api/settings")
            .await
            .ok()
    });

    // Proactively check controller-auth status once on mount (#570): the
    // Settings page hosts every owner-gated action (Spotify client
    // settings, Music Assistant, Apple Music pairing), so a
    // fresh NAS install can be routed into the bootstrap prompt before the
    // user even attempts a save, not just after it 401s. No tracked signal
    // is read here, so -- like `settings_context::use_settings_provider`'s
    // equivalent effect -- this runs exactly once per mount rather than
    // looping (reactive-loop-lint).
    #[cfg(target_arch = "wasm32")]
    use_effect(move || {
        spawn(async move {
            if let Ok(status) = crate::app::api::fetch_controller_status().await {
                if status.auth_required && status.bootstrap_required && !status.authenticated {
                    crate::app::controller_auth::open_bootstrap_prompt();
                }
            }
        });
    });

    // Sync settings to signals when loaded
    use_effect(move || {
        if let Some(Some(s)) = settings.read().as_ref() {
            roon_enabled.set(s.adapters.roon);
            lms_enabled.set(s.adapters.lms);
            openhome_enabled.set(s.adapters.openhome);
            upnp_enabled.set(s.adapters.upnp);
            hqplayer_enabled.set(s.adapters.hqplayer);
            spotify_enabled.set(s.adapters.spotify);
            applemusic_enabled.set(s.adapters.applemusic);
            musicassistant_enabled.set(s.adapters.musicassistant);
            devices_enabled.set(s.adapters.devices);
            mqtt_enabled.set(s.adapters.mqtt);
            roon_direct.set(s.capabilities.roon_direct.unwrap_or(false));
            roon_native_writes.set(s.capabilities.roon_native_writes_enabled());
            hide_knobs.set(s.hide_knobs_page);
            confirmed_settings.set(Some(s.clone()));
            // Sync to shared context for Nav reactivity (page visibility follows adapter state)
            settings_ctx.update(
                s.hide_knobs_page,
                s.adapters.hqplayer,
                s.adapters.lms,
                s.adapters.spotify,
                s.adapters.devices,
            );
            settings_ctx.mark_loaded();
        }
    });

    // Zone management: every zone the user can manage, hidden ones included. Deliberately not
    // `/zones`, which excludes hidden zones -- this is the one view that has to show them, or
    // hiding would be a one-way door.
    let mut managed_zones = use_resource(|| async {
        crate::app::api::fetch_json::<ManagedZonesResponse>("/api/zones/visibility")
            .await
            .ok()
    });

    // Announced to assistive tech after every zone change. Without it a screen-reader user presses
    // "move up" and hears nothing at all -- the row moves silently.
    let mut zone_status = use_signal(String::new);
    let mut zone_error = use_signal(|| Option::<String>::None);
    // Bumped on a failed write. It is part of each row's key, so a failure forces Dioxus to recreate
    // the row's DOM nodes. Without that, a rejected checkbox click leaves the browser's natively
    // toggled checkbox showing the opposite of the truth: the refetched data is unchanged, so the
    // VDOM `checked` value is unchanged, so the diff emits no correcting mutation.
    let mut zone_revision = use_signal(|| 0u32);
    // In-progress name edits, by zone id.
    //
    // `value:` on a Dioxus input makes it *controlled*: after every input event the DOM value is
    // reset to whatever the VDOM says. With only an `onchange` handler -- which fires on blur, not
    // per keystroke -- nothing held the typed text, so each character was immediately overwritten by
    // the server's name and the field appeared to reject typing. Every other text input in this app
    // pairs `value:` with an `oninput` that writes to a signal; this is that signal, per row.
    //
    // A draft is cleared once the rename commits, so the field falls back to the server's answer --
    // which is what makes the "reset" button visibly restore the provider's name.
    let mut name_drafts = use_signal(std::collections::HashMap::<String, String>::new);

    let mut report_zone_failure = move |err: String| {
        zone_error.set(Some(err));
        zone_revision += 1;
    };

    let set_zone_hidden = move |zone: ManagedZone| {
        let label = zone.qualified_label();
        let now_hidden = !zone.hidden;
        spawn(async move {
            let result = crate::app::api::post_json::<_, serde_json::Value>(
                "/api/zones/visibility",
                &ZoneVisibilityRequest {
                    zone_id: zone.zone_id.clone(),
                    hidden: now_hidden,
                },
            )
            .await;
            match result {
                Ok(_) => {
                    zone_error.set(None);
                    zone_status.set(if now_hidden {
                        format!("{label} hidden.")
                    } else {
                        format!("{label} shown.")
                    });
                }
                Err(err) => report_zone_failure(err),
            }
            managed_zones.restart();
        });
    };

    let move_zone = move |zone: ManagedZone, direction: MoveDirection, at_boundary: bool| {
        let label = zone.qualified_label();
        spawn(async move {
            if at_boundary {
                // The control stays focusable at the boundary rather than becoming `disabled`,
                // because a disabled element cannot hold focus -- pressing "up" on the second row
                // would move the zone to first, disable the button under the user's finger, and drop
                // focus to <body>. Saying so is better than silence.
                zone_status.set(match direction {
                    MoveDirection::Up => format!("{label} is already first."),
                    MoveDirection::Down => format!("{label} is already last."),
                });
                return;
            }
            let result = crate::app::api::post_json::<_, serde_json::Value>(
                "/api/zones/order",
                &ZoneOrderRequest::step(zone.zone_id.clone(), direction),
            )
            .await;
            match result {
                Ok(body) => {
                    zone_error.set(None);
                    // The server reports whether a swap actually happened. `at_boundary` above is
                    // computed from the first/last *visible* rows, so a hidden row never matches it
                    // and always sends a request -- and a hidden row that is already first has
                    // nothing to swap with. Announcing "moved up" there would tell a screen-reader
                    // user, who has no other feedback for this action, something untrue.
                    let moved = body
                        .get("moved")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(true);
                    zone_status.set(match (moved, direction) {
                        (true, MoveDirection::Up) => format!("{label} moved up."),
                        (true, MoveDirection::Down) => format!("{label} moved down."),
                        (false, MoveDirection::Up) => format!("{label} is already first."),
                        (false, MoveDirection::Down) => format!("{label} is already last."),
                    });
                }
                Err(err) => report_zone_failure(err),
            }
            managed_zones.restart();
        });
    };

    // Drag-and-drop state. HTML5 drag events do not fire on touch devices, so this is an
    // enhancement layered over the up/down buttons rather than a replacement for them -- the buttons
    // remain the path for phones and for keyboard users.
    let mut dragging = use_signal(|| Option::<String>::None);
    let mut drop_target = use_signal(|| Option::<String>::None);

    let drop_zone_onto = move |zone: ManagedZone, target: ManagedZone| {
        let label = zone.qualified_label();
        let target_label = target.qualified_label();
        spawn(async move {
            let result = crate::app::api::post_json::<_, serde_json::Value>(
                "/api/zones/order",
                &ZoneOrderRequest::drop_onto(zone.zone_id.clone(), target.zone_id.clone()),
            )
            .await;
            match result {
                Ok(_) => {
                    zone_error.set(None);
                    zone_status.set(format!("{label} moved to {target_label}'s position."));
                }
                Err(err) => report_zone_failure(err),
            }
            managed_zones.restart();
        });
    };

    let mut rename_zone = move |zone: ManagedZone, name: String| {
        let trimmed = name.trim().to_string();
        if trimmed == zone.zone_name {
            // Nothing to save, but drop the draft anyway so a field edited only by whitespace snaps
            // back to the canonical name instead of keeping the user's spacing.
            name_drafts.write().remove(&zone.zone_id);
            return;
        }
        spawn(async move {
            let cleared = trimmed.is_empty();
            let result = crate::app::api::post_json::<_, serde_json::Value>(
                "/api/zones/name",
                &ZoneNameRequest {
                    zone_id: zone.zone_id.clone(),
                    name: if cleared { None } else { Some(trimmed.clone()) },
                },
            )
            .await;
            match result {
                Ok(_) => {
                    zone_error.set(None);
                    zone_status.set(if cleared {
                        format!("Name reset to {}.", zone.provider_name)
                    } else {
                        format!("Renamed to {trimmed}.")
                    });
                }
                Err(err) => report_zone_failure(err),
            }
            // The server is now authoritative for this row -- but only for the text we submitted.
            // The user can start typing again while the request is in flight, so drop the draft
            // only if it still matches what was sent; otherwise the newer keystrokes would vanish
            // and the field would snap back to the name they had just moved on from.
            let stale = name_drafts
                .read()
                .get(&zone.zone_id)
                .is_some_and(|draft| draft.trim() == trimmed);
            if stale {
                name_drafts.write().remove(&zone.zone_id);
            }
            managed_zones.restart();
        });
    };

    // Discovery status resources
    let mut roon_status = use_resource(|| async {
        crate::app::api::fetch_json::<RoonStatus>("/roon/status")
            .await
            .ok()
    });
    // Approval, automatic handoff and commands from another controller need
    // not produce a discovery event. Don't interrupt an outstanding read.
    use_future(move || async move {
        loop {
            dioxus_sdk_time::sleep(std::time::Duration::from_secs(5)).await;
            if *roon_enabled.peek()
                && matches!(*roon_status.state().peek(), UseResourceState::Ready)
            {
                roon_status.restart();
            }
        }
    });
    let mut openhome_status = use_resource(|| async {
        crate::app::api::fetch_json::<OpenHomeStatus>("/openhome/status")
            .await
            .ok()
    });
    let mut upnp_status = use_resource(|| async {
        crate::app::api::fetch_json::<UpnpStatus>("/upnp/status")
            .await
            .ok()
    });
    let mut lms_config = use_resource(|| async {
        crate::app::api::fetch_json::<LmsConfig>("/lms/config")
            .await
            .ok()
    });
    let mut hqp_status = use_resource(|| async {
        crate::app::api::fetch_json::<HqpStatus>("/hqplayer/status")
            .await
            .ok()
    });
    let mut provider_zones = use_resource(|| async {
        crate::app::api::fetch_json::<ZonesResponse>("/zones")
            .await
            .map(|response| response.zones)
    });
    let mut spotify_account = use_resource(|| async {
        crate::app::api::fetch_json::<SpotifyAccountResponse>("/api/providers/spotify/account")
            .await
            .ok()
    });
    let mut musicassistant_status = use_resource(|| async {
        crate::app::api::fetch_json::<MusicAssistantStatusResponse>(
            "/api/providers/musicassistant/status",
        )
        .await
        .ok()
    });
    let mut apple_bridge_status = use_resource(|| async {
        crate::app::api::fetch_json::<AppleBridgeStatus>("/api/bridges/applemusic/status").await
    });
    let mut mqtt_status = use_resource(|| async {
        crate::app::api::fetch_json::<MqttStatusResponse>("/api/mqtt/status")
            .await
            .ok()
    });
    // Where UHC's own Home Assistant integration stands (#613). Fetched once
    // rather than polled: the two things it reports - what the add-on did on
    // this start, and whether Home Assistant has loaded the result - only
    // change when the add-on restarts or Home Assistant does, and either of
    // those reloads this page anyway.
    let ha_integration = use_resource(|| async {
        crate::app::api::fetch_json::<crate::app::api::HomeAssistantIntegrationStatus>(
            "/api/home-assistant/integration",
        )
        .await
        .ok()
    });

    use_effect(move || {
        if let Some(Some(status)) = musicassistant_status.read().as_ref() {
            if let Some(endpoint) = status.endpoint.as_ref() {
                musicassistant_host.set(endpoint.host.clone());
                musicassistant_port.set(endpoint.port.to_string());
                musicassistant_tls.set(endpoint.tls);
                musicassistant_insecure_http.set(endpoint.allow_insecure_http);
            }
        }
    });

    // Fill the broker form from the saved settings ONCE, on the first status
    // that arrives. Deliberately not on every status: `mqtt_status` is now
    // re-read on a timer (#607, below) and on SSE discovery refreshes, and
    // an unguarded rehydrate would reset the fields under a user who is
    // part-way through typing a new broker address - observed live, where a
    // corrected host was silently replaced by the stored one between typing
    // it and pressing Save. Same rule as the Spotify Redirect URI above
    // (#592): a value the user has entered is never silently replaced.
    let mut mqtt_form_hydrated = use_signal(|| false);
    use_effect(move || {
        if *mqtt_form_hydrated.peek() {
            return;
        }
        if let Some(Some(status)) = mqtt_status.read().as_ref() {
            if let Some(host) = status.host.as_ref() {
                mqtt_host.set(host.clone());
            }
            if let Some(port) = status.port {
                mqtt_port.set(port.to_string());
            }
            if let Some(tls) = status.tls {
                mqtt_tls.set(tls);
            }
            if let Some(base_topic) = status.base_topic.as_ref() {
                mqtt_base_topic.set(base_topic.clone());
            }
            if let Some(discovery_prefix) = status.discovery_prefix.as_ref() {
                mqtt_discovery_prefix.set(discovery_prefix.clone());
            }
            mqtt_form_hydrated.set(true);
        }
    });

    // Broker connectivity changes with the network, not with UHC's own bus,
    // so a broker dying (or a corrected hostname starting to answer) emits
    // no SSE event and the discovery-refresh above never fires for it. Poll
    // while the publisher is switched on (#607): the guard signal is only
    // `peek`ed, and the
    // refresh happens inside `spawn` rather than in the effect body, so
    // neither subscribes this effect to its own write.
    let mut mqtt_polling = use_signal(|| false);
    use_effect(move || {
        if !mqtt_enabled() || *mqtt_polling.peek() {
            return;
        }
        mqtt_polling.set(true);
        spawn(async move {
            loop {
                dioxus_sdk_time::sleep(MQTT_STATUS_POLL_INTERVAL).await;
                if !*mqtt_enabled.peek() {
                    break;
                }
                mqtt_status.restart();
            }
            mqtt_polling.set(false);
        });
    });

    // Refresh discovery on SSE events
    let event_count = sse.event_count;
    use_effect(move || {
        let _ = event_count();
        if sse.should_refresh_discovery() {
            roon_status.restart();
            openhome_status.restart();
            upnp_status.restart();
            lms_config.restart();
            hqp_status.restart();
            provider_zones.restart();
            spotify_account.restart();
            musicassistant_status.restart();
            apple_bridge_status.restart();
            mqtt_status.restart();
        }
        // The zone set changes while the user is on this page -- they power on a speaker precisely
        // because they are configuring it. Without this the table only updates on a manual reload.
        if sse.should_refresh_zones() {
            managed_zones.restart();
        }
    });

    // A companion creates its pairing request through the Bonjour discovery
    // endpoint. That request does not produce a playback SSE event, so keep
    // the Settings view's pending-code display fresh while Apple Music is
    // enabled. This also covers a companion being opened on another device
    // after this page has loaded.
    use_effect(move || {
        if !applemusic_enabled() {
            return;
        }
        let enabled = applemusic_enabled;
        spawn(async move {
            loop {
                dioxus_sdk_time::sleep(std::time::Duration::from_secs(2)).await;
                if !enabled() {
                    break;
                }
                apple_bridge_status.restart();
            }
        });
    });

    let start_spotify_oauth = move |_| {
        spotify_action_scope.set(4);
        spotify_action.set(ProviderActionState::Loading);
        spotify_error.set(None);
        spawn(async move {
            match crate::app::api::fetch_json::<ProviderOAuthStart>(
                "/api/providers/spotify/oauth/start",
            )
            .await
            {
                Ok(response) if !response.authorization_url.is_empty() => {
                    if let Err(error) = redirect_to(&response.authorization_url) {
                        spotify_action.set(ProviderActionState::Failed);
                        spotify_error.set(Some(error));
                    }
                }
                Ok(_) => {
                    spotify_action.set(ProviderActionState::Failed);
                    spotify_error.set(Some(
                        "Spotify did not return an authorization URL.".to_string(),
                    ));
                }
                Err(error) => {
                    spotify_action.set(ProviderActionState::Failed);
                    // A `controller_unauthorized` 401 already opened the
                    // bootstrap prompt (#570); don't also show its raw text.
                    spotify_error.set(crate::app::api::suppress_controller_unauthorized(error));
                }
            }
        });
    };

    let disconnect_spotify = move |_| {
        spotify_action_scope.set(5);
        spotify_action.set(ProviderActionState::Loading);
        spotify_error.set(None);
        spawn(async move {
            match crate::app::api::post_json::<serde_json::Value, ProviderAuthResponse>(
                "/api/providers/spotify/oauth/revoke",
                &serde_json::json!({}),
            )
            .await
            {
                Ok(_) => {
                    spotify_action.set(ProviderActionState::Success);
                    provider_zones.restart();
                }
                Err(error) => {
                    spotify_action.set(ProviderActionState::Failed);
                    spotify_error.set(crate::app::api::suppress_controller_unauthorized(error));
                }
            }
        });
    };

    let save_spotify_local = move |_| {
        spotify_action_scope.set(3);
        let client_id = spotify_client_id().trim().to_string();
        if client_id.is_empty() {
            spotify_action.set(ProviderActionState::Failed);
            spotify_error.set(Some("Enter your Client ID first.".to_string()));
            return;
        }
        spotify_action.set(ProviderActionState::Loading);
        spotify_error.set(None);
        spawn(async move {
            let request = SpotifyConfigureRequest {
                client_id,
                client_secret: None,
                redirect_uri: None,
            };
            match crate::app::api::post_json::<SpotifyConfigureRequest, SpotifyConfigureResponse>(
                "/api/providers/spotify/configure",
                &request,
            )
            .await
            {
                Ok(response) if response.configured => {
                    spotify_action.set(ProviderActionState::Success);
                    spotify_local_setup_saved.set(true);
                    spotify_resave_needed.set(false);
                    spotify_reopen_step.set(None);
                    // Saving collapses the editor; land the user on the next
                    // step (Connect) instead of wherever the browser anchors.
                    scroll_to_element("spotify-connect-button");
                }
                Ok(_) => {
                    spotify_action.set(ProviderActionState::Failed);
                    spotify_error.set(Some("Spotify configuration was not accepted.".to_string()));
                }
                Err(error) => {
                    spotify_action.set(ProviderActionState::Failed);
                    spotify_error.set(crate::app::api::suppress_controller_unauthorized(error));
                }
            }
        });
    };

    let refresh_providers = move |_| {
        provider_zones.restart();
        spotify_account.restart();
        apple_bridge_status.restart();
        musicassistant_status.restart();
    };

    let save_musicassistant = move |_| {
        let host = musicassistant_host().trim().to_string();
        let port = musicassistant_port().trim().parse::<u16>().unwrap_or(0);
        let token = musicassistant_token().trim().to_string();
        if host.is_empty() || port == 0 {
            musicassistant_action.set(ProviderActionState::Failed);
            musicassistant_error.set(Some(
                "Enter a Music Assistant host and valid port.".to_string(),
            ));
            return;
        }
        musicassistant_action.set(ProviderActionState::Loading);
        musicassistant_error.set(None);
        let tls = musicassistant_tls();
        let allow_insecure_http = musicassistant_insecure_http();
        spawn(async move {
            let request = MusicAssistantConfigureRequest {
                host,
                port,
                token: (!token.is_empty()).then_some(token),
                tls,
                allow_insecure_http,
            };
            match crate::app::api::post_json::<MusicAssistantConfigureRequest, serde_json::Value>(
                "/api/providers/musicassistant/configure",
                &request,
            )
            .await
            {
                Ok(_) => {
                    musicassistant_action.set(ProviderActionState::Success);
                    musicassistant_token.set(String::new());
                    musicassistant_status.restart();
                    provider_zones.restart();
                }
                Err(error) => {
                    musicassistant_action.set(ProviderActionState::Failed);
                    musicassistant_error
                        .set(crate::app::api::suppress_controller_unauthorized(error));
                }
            }
        });
    };

    let save_mqtt = move |_| {
        let host = mqtt_host().trim().to_string();
        if host.is_empty() {
            mqtt_action.set(ProviderActionState::Failed);
            mqtt_error.set(Some("Enter an MQTT broker host.".to_string()));
            return;
        }
        let port = mqtt_port().trim().parse::<u16>().ok();
        let username = mqtt_username().trim().to_string();
        let password = mqtt_password().trim().to_string();
        let base_topic = mqtt_base_topic().trim().to_string();
        let discovery_prefix = mqtt_discovery_prefix().trim().to_string();
        let tls = mqtt_tls();
        mqtt_action.set(ProviderActionState::Loading);
        mqtt_error.set(None);
        spawn(async move {
            let request = MqttConfigureRequest {
                host,
                port,
                tls,
                username: (!username.is_empty()).then_some(username),
                password: (!password.is_empty()).then_some(password),
                base_topic: (!base_topic.is_empty()).then_some(base_topic),
                discovery_prefix: (!discovery_prefix.is_empty()).then_some(discovery_prefix),
            };
            match crate::app::api::post_json::<MqttConfigureRequest, serde_json::Value>(
                "/api/mqtt/configure",
                &request,
            )
            .await
            {
                Ok(_) => {
                    mqtt_action.set(ProviderActionState::Success);
                    mqtt_password.set(String::new());
                    mqtt_status.restart();
                    // The POST returns before the publisher has dialled the
                    // new broker, so that first refresh can only say
                    // "connecting". Keep looking, briefly, until there is a
                    // verdict (#607) - connected, or a reason it is not - so
                    // a typo'd host produces its explanation, and a good one
                    // its confirmation, while the user is still on the
                    // button. The 5s background poll takes over after.
                    for _ in 0..MQTT_POST_SAVE_POLL_ATTEMPTS {
                        dioxus_sdk_time::sleep(MQTT_POST_SAVE_POLL_INTERVAL).await;
                        let settled = mqtt_status
                            .peek()
                            .as_ref()
                            .and_then(|status| status.as_ref())
                            .is_some_and(mqtt_status_settled);
                        if settled {
                            break;
                        }
                        mqtt_status.restart();
                    }
                }
                Err(error) => {
                    mqtt_action.set(ProviderActionState::Failed);
                    mqtt_error.set(Some(error));
                }
            }
        });
    };

    let toggle_setting = move |toggle: SettingsToggle| {
        let Some(settings) = confirmed_settings() else {
            return;
        };
        persist_settings_then_reload(settings_with_toggle(settings, toggle));
    };

    let roon_st = roon_status.read();
    let openhome_st = openhome_status.read().clone().flatten();
    let upnp_st = upnp_status.read().clone().flatten();
    let lms_cfg = lms_config.read().clone().flatten();
    let hqp_st = hqp_status.read().clone().flatten();
    let provider_zones_result = provider_zones.read().clone();
    let spotify_account_result = spotify_account.read().clone().flatten();
    let spotify_devices = provider_zones_result
        .as_ref()
        .and_then(|result| result.as_ref().ok())
        .map(|zones| {
            zones
                .iter()
                .filter(|zone| zone.zone_id.starts_with("spotify:"))
                .cloned()
                .collect::<Vec<_>>()
        });
    let spotify_connected = spotify_account_result
        .as_ref()
        .and_then(|response| response.account.as_ref())
        .is_some();
    let spotify_configured = spotify_account_result
        .as_ref()
        .map(|response| response.configured)
        .unwrap_or(false)
        || spotify_connected
        || spotify_local_setup_saved();
    let apple_st = apple_bridge_status.read().clone().and_then(Result::ok);
    let apple_music_state = apple_music_status_state(apple_st.as_ref());
    let apple_music_live_count = apple_music_live_companion_count(apple_st.as_ref());
    // Snapshot the OAuth-return query once, on the first client render: the
    // router normalizes the URL (dropping `?spotify=...&reason=...`) shortly
    // after hydration, so re-reading `location.search` every render made the
    // feedback vanish as soon as any signal re-rendered the page (#597 probe
    // finding). SSR still renders no feedback (the non-wasm helper returns
    // None), and only `hidden` attributes differ on hydration.
    // Captured in a mount-only effect -- not a signal initializer -- so the
    // read happens strictly in the hydrated client, matching the
    // remote-origin pattern above (#570): no tracked signal is read inside,
    // so it runs exactly once (reactive-loop-lint).
    let mut spotify_callback_snapshot = use_signal(|| None::<CallbackFeedback>);
    use_effect(move || {
        if let Some(feedback) = callback_feedback() {
            spotify_callback_snapshot.set(Some(feedback));
        }
    });
    let callback_message = spotify_callback_snapshot();
    let spotify_status_is_error = spotify_error().is_some();
    let spotify_status_message =
        spotify_error().or_else(|| spotify_action().message().map(str::to_string));
    let spotify_account = spotify_account_result
        .as_ref()
        .and_then(|response| response.account.as_ref());
    let spotify_account_display = spotify_account
        .and_then(|account| {
            account
                .display_name
                .as_deref()
                .filter(|name| !name.is_empty())
        })
        .or_else(|| spotify_account.map(|account| account.id.as_str()))
        .unwrap_or("Not connected");
    let spotify_account_id = spotify_account
        .map(|account| account.id.as_str())
        .unwrap_or("");
    let spotify_account_email = spotify_account
        .and_then(|account| account.email.as_deref().filter(|email| !email.is_empty()))
        .unwrap_or("Email unavailable; reconnect Spotify to grant profile access.");
    let spotify_account_error = spotify_account_result
        .as_ref()
        .and_then(|response| response.error.as_deref());
    let spotify_account_error_hint = spotify_account_error
        .map(|error| error.contains("not registered for this application"))
        .unwrap_or(false);

    // Spotify onboarding stepper state (#597). Steps 3 and 4 come from
    // server state; steps 1 and 2 are dashboard-side actions UHC cannot
    // observe, so they complete via a one-tap attestation -- or implicitly
    // once the server is configured (a saved config proves the user got
    // through the dashboard).
    let spotify_step1_complete = spotify_configured || spotify_step_app_done();
    let spotify_step2_complete = spotify_configured || spotify_step_callback_done();
    let spotify_step3_complete = spotify_configured && !spotify_resave_needed();
    let spotify_step4_complete = spotify_connected;
    let spotify_current_step: u8 = if !spotify_step1_complete {
        1
    } else if !spotify_step2_complete {
        2
    } else if !spotify_step3_complete {
        3
    } else if !spotify_step4_complete {
        4
    } else {
        5
    };
    let spotify_reopened_step = spotify_reopen_step();
    let spotify_step1_open = spotify_current_step == 1 || spotify_reopened_step == Some(1);
    let spotify_step2_open = spotify_current_step == 2 || spotify_reopened_step == Some(2);
    let spotify_step3_open = spotify_current_step == 3 || spotify_reopened_step == Some(3);
    let spotify_step4_open = spotify_current_step == 4 || spotify_reopened_step == Some(4);
    let spotify_info_pinned = spotify_info_open();
    let spotify_scope = spotify_action_scope();
    let spotify_step_class = |n: u8, complete: bool| {
        if spotify_current_step == n {
            "relative rounded-md border border-default bg-elevated p-4"
        } else if complete {
            "relative rounded-md border border-default p-4"
        } else {
            "relative rounded-md border border-default p-4 opacity-60"
        }
    };
    let spotify_info_panel_class = |n: u8| {
        if spotify_info_pinned == Some(n) {
            SPOTIFY_INFO_PANEL_OPEN
        } else {
            SPOTIFY_INFO_PANEL_CLOSED
        }
    };
    let mqtt_info_panel_class = if mqtt_info_open() {
        MQTT_INFO_PANEL_OPEN
    } else {
        MQTT_INFO_PANEL_CLOSED
    };
    let ha_info_panel_class = if ha_info_open() {
        MQTT_INFO_PANEL_OPEN
    } else {
        MQTT_INFO_PANEL_CLOSED
    };
    // The Home Assistant add-on hands the broker over from the Supervisor
    // (#605). When it has, there is nothing here for the user to fill in, so
    // the manual form collapses behind an opt-in rather than presenting
    // itself as the setup step.
    let mqtt_env_managed = mqtt_status
        .read()
        .clone()
        .flatten()
        .is_some_and(|status| status.is_environment_managed());
    let mqtt_show_manual_form = !mqtt_env_managed || mqtt_manual_open();
    // Running as the Home Assistant add-on (#613). Everything add-on-specific
    // on this page hangs off this: the integration card, and the fact that
    // MQTT is optional here rather than the way in.
    let ha_status = ha_integration.read().clone().flatten();
    let is_addon = ha_status.as_ref().is_some_and(|status| status.addon);

    rsx! {
        Layout {
            title: "Settings".to_string(),
            nav_active: "settings".to_string(),
            // Disabled adapters must not leak dead top-level tabs while the
            // browser finishes loading its Settings context.
            hide_hqp: !hqplayer_enabled(),
            hide_lms: !lms_enabled(),
            hide_spotify: !spotify_enabled(),
            hide_devices: !devices_enabled(),
            hide_knobs: hide_knobs(),

            h1 { class: "text-2xl font-bold mb-6", "Settings" }

            HiphiCloudPairing {}

            // Features section (adapters + page visibility)
            section { class: "mb-8",
                div { class: "mb-4",
                    h2 { class: "text-xl font-semibold", "Features" }
                    p { class: "text-muted text-sm", "Zone sources and page visibility" }
                }

                div { class: "card overflow-x-auto p-4 sm:p-6",
                    table { class: "w-full", id: "features-table",
                        thead {
                            tr { class: "border-b border-default",
                                th { class: "text-left py-2 px-3 font-semibold w-12", "" }
                                th { class: "text-left py-2 px-3 font-semibold", "Feature" }
                                th { class: "text-left py-2 px-3 font-semibold", "Status" }
                            }
                        }
                        tbody {
                            // Roon (adapter only, no dedicated page)
                            tr { class: "border-b border-default",
                                td { class: "py-2 px-3",
                                    FeatureToggle {
                                        label: "Enable Roon",
                                        enabled: roon_enabled(),
                                        onclick: move |_| {
                                            toggle_setting(SettingsToggle::Adapter(AdapterToggle::Roon, !roon_enabled()));
                                        }
                                    }
                                }
                                td { class: "py-2 px-3", "Roon" }
                                td { class: "py-2 px-3",
                                    if roon_enabled() {
                                        if let Some(Some(status)) = roon_st.as_ref() {
                                            if status.connected {
                                                span { class: "status-ok",
                                                    if let Some(name) = &status.core_name {
                                                        "Extension: {name}"
                                                    } else {
                                                        "Extension connected"
                                                    }
                                                }
                                            } else {
                                                button {
                                                    r#type: "button",
                                                    class: "text-secondary underline",
                                                    onclick: move |_| scroll_to_element("capabilities-heading"),
                                                    if status.direct.as_ref().is_some_and(|d| d.temporary && d.state == "ready") {
                                                        "Direct playback · approve extension"
                                                    } else {
                                                        "Set up the Roon extension"
                                                    }
                                                }
                                            }
                                        } else if roon_st.is_none() {
                                            "Checking…"
                                        } else {
                                            "Retrying…"
                                        }
                                    } else {
                                        span { class: "text-muted", "-" }
                                    }
                                }
                            }
                            // OpenHome (adapter only, no dedicated page)
                            tr { class: "border-b border-default",
                                td { class: "py-2 px-3",
                                    FeatureToggle {
                                        label: "Enable OpenHome",
                                        enabled: openhome_enabled(),
                                        onclick: move |_| {
                                            toggle_setting(SettingsToggle::Adapter(AdapterToggle::OpenHome, !openhome_enabled()));
                                        }
                                    }
                                }
                                td { class: "py-2 px-3", "OpenHome" }
                                td { class: "py-2 px-3",
                                    if openhome_enabled() {
                                        if let Some(ref status) = openhome_st {
                                            if status.device_count > 0 {
                                                span { class: "status-ok", "✓ {status.device_count} devices" }
                                            } else {
                                                "Searching..."
                                            }
                                        } else {
                                            "..."
                                        }
                                    } else {
                                        span { class: "text-muted", "-" }
                                    }
                                }
                            }
                            // UPnP/DLNA
                            tr { class: "border-b border-default",
                                td { class: "py-2 px-3",
                                    FeatureToggle {
                                        label: "Enable UPnP/DLNA",
                                        enabled: upnp_enabled(),
                                        onclick: move |_| {
                                            toggle_setting(SettingsToggle::Adapter(AdapterToggle::Upnp, !upnp_enabled()));
                                        }
                                    }
                                }
                                td { class: "py-2 px-3", "UPnP/DLNA" }
                                td { class: "py-2 px-3",
                                    if upnp_enabled() {
                                        if let Some(ref status) = upnp_st {
                                            if status.renderer_count > 0 {
                                                span { class: "status-ok", "✓ {status.renderer_count} renderers" }
                                            } else {
                                                "Searching..."
                                            }
                                        } else {
                                            "..."
                                        }
                                    } else {
                                        span { class: "text-muted", "-" }
                                    }
                                }
                            }
                            // LMS (adapter + page)
                            tr { class: "border-b border-default",
                                td { class: "py-2 px-3",
                                    FeatureToggle {
                                        label: "Enable LMS",
                                        enabled: lms_enabled(),
                                        onclick: move |_| {
                                            toggle_setting(SettingsToggle::Adapter(AdapterToggle::Lms, !lms_enabled()));
                                        }
                                    }
                                }
                                td { class: "py-2 px-3", "LMS" }
                                td { class: "py-2 px-3",
                                    if lms_enabled() {
                                        if let Some(ref cfg) = lms_cfg {
                                            if cfg.connected {
                                                if cfg.cli_subscription_active {
                                                    span { class: "status-ok", "✓ CLI" }
                                                } else {
                                                    span { class: "text-yellow-500", "⚠ Polling" }
                                                }
                                            } else {
                                                span { class: "status-err", "✗ Not connected" }
                                            }
                                        } else {
                                            "..."
                                        }
                                    } else {
                                        span { class: "text-muted", "-" }
                                    }
                                }
                            }
                            // HQPlayer (adapter + page)
                            tr { class: "border-b border-default",
                                td { class: "py-2 px-3",
                                    FeatureToggle {
                                        label: "Enable HQPlayer",
                                        enabled: hqplayer_enabled(),
                                        onclick: move |_| {
                                            toggle_setting(SettingsToggle::Adapter(AdapterToggle::HqPlayer, !hqplayer_enabled()));
                                        }
                                    }
                                }
                                td { class: "py-2 px-3", "HQPlayer" }
                                td { class: "py-2 px-3",
                                    if hqplayer_enabled() {
                                        if let Some(ref status) = hqp_st {
                                            if status.connected {
                                                span { class: "status-ok", "✓ Connected" }
                                            } else {
                                                span { class: "status-err", "✗ Not connected" }
                                            }
                                        } else {
                                            "..."
                                        }
                                    } else {
                                        span { class: "text-muted", "-" }
                                    }
                                }
                            }
                            // Playback device control (#774): receivers, amplifiers and streamers, not
                            // music providers. Alpha; links and control are API/MCP-only for now.
                            tr { class: "border-b border-default",
                                td { class: "py-2 px-3",
                                    FeatureToggle {
                                        label: "Enable receiver and amplifier control",
                                        enabled: devices_enabled(),
                                        onclick: move |_| {
                                            toggle_setting(SettingsToggle::Adapter(AdapterToggle::Devices, !devices_enabled()));
                                        }
                                    }
                                }
                                td { class: "py-2 px-3",
                                    div { class: "flex items-center gap-2",
                                        "Receivers & amplifiers"
                                        span { class: "badge badge-secondary", "Alpha" }
                                    }
                                }
                                td { class: "py-2 px-3",
                                    if devices_enabled() {
                                        span { class: "text-muted",
                                            "Power, volume and input for linked zones. "
                                            Link { class: "link", to: Route::Devices {}, "Open Devices →" }
                                        }
                                    } else {
                                        span { class: "text-muted", "-" }
                                    }
                                }
                            }
                            // Music Assistant is an optional outbound peer adapter.
                            tr { class: "border-b border-default",
                                td { class: "py-2 px-3",
                                    FeatureToggle {
                                        label: "Enable Music Assistant",
                                        enabled: musicassistant_enabled(),
                                        onclick: move |_| {
                                            toggle_setting(SettingsToggle::Adapter(AdapterToggle::MusicAssistant, !musicassistant_enabled()));
                                        }
                                    }
                                }
                                td { class: "py-2 px-3",
                                    div { class: "flex items-center gap-2",
                                        "Music Assistant"
                                        span { class: "badge badge-secondary", "Alpha" }
                                    }
                                }
                                td { class: "py-2 px-3",
                                    if musicassistant_enabled() {
                                        if let Some(status) = musicassistant_status.read().clone().flatten() {
                                            if status.running {
                                                span { class: "status-ok", "✓ Connected" }
                                            } else if status.configured {
                                                span { class: "text-yellow-500", "Configured · waiting" }
                                            } else {
                                                span { class: "text-muted", "Setup required" }
                                            }
                                        } else { "..." }
                                    } else { span { class: "text-muted", "-" } }
                                }
                            }
                            // Knobs (page only, no adapter)
                            // Spotify (controller adapter; zones arrive through the bus)
                            tr { class: "border-b border-default",
                                td { class: "py-2 px-3",
                                    FeatureToggle {
                                        label: "Enable Spotify",
                                        enabled: spotify_enabled(),
                                        onclick: move |_| {
                                            toggle_setting(SettingsToggle::Adapter(AdapterToggle::Spotify, !spotify_enabled()));
                                        }
                                    }
                                }
                                td { class: "py-2 px-3",
                                    div { class: "flex items-center gap-2",
                                        "Spotify"
                                        span { class: "badge badge-secondary", "Alpha" }
                                    }
                                }
                                td { class: "py-2 px-3",
                                    if spotify_enabled() {
                                        if let Some(ref devices) = spotify_devices {
                                            if devices.is_empty() {
                                                span { class: "status-err", "✗ No Connect devices" }
                                            } else {
                                                span { class: "status-ok", "✓ {devices.len()} device(s)" }
                                            }
                                        } else {
                                            "..."
                                        }
                                    } else {
                                        span { class: "text-muted", "-" }
                                    }
                                }
                            }
                            // Apple Music (native companion adapter; zones arrive through the bus)
                            tr { class: "border-b border-default",
                                td { class: "py-2 px-3",
                                    FeatureToggle {
                                        label: "Enable Apple Music",
                                        enabled: applemusic_enabled(),
                                        onclick: move |_| {
                                            toggle_setting(SettingsToggle::Adapter(AdapterToggle::AppleMusic, !applemusic_enabled()));
                                        }
                                    }
                                }
                                td { class: "py-2 px-3",
                                    div { class: "flex items-center gap-2",
                                        "Apple Music"
                                        span { class: "badge badge-secondary", "Alpha" }
                                    }
                                }
                                td { class: "py-2 px-3",
                                    if applemusic_enabled() {
                                        if apple_st.is_some() {
                                            if matches!(apple_music_state, AppleMusicStatusState::Live) {
                                                span { class: "status-ok", "✓ Companion live" }
                                            } else if matches!(apple_music_state, AppleMusicStatusState::PairedWaiting) {
                                                span { class: "text-yellow-500", "⚠ Paired · waiting" }
                                            } else {
                                                span { class: "text-muted", "Not paired" }
                                            }
                                        } else {
                                            "Checking..."
                                        }
                                    } else {
                                        span { class: "text-muted", "-" }
                                    }
                                }
                            }
                            // MQTT/Home Assistant discovery publisher (bus consumer, not a zone adapter)
                            tr { class: "border-b border-default",
                                td { class: "py-2 px-3",
                                    FeatureToggle {
                                        label: "Enable MQTT/Home Assistant",
                                        enabled: mqtt_enabled(),
                                        onclick: move |_| {
                                            toggle_setting(SettingsToggle::Adapter(AdapterToggle::Mqtt, !mqtt_enabled()));
                                        }
                                    }
                                }
                                td { class: "py-2 px-3",
                                    div { class: "flex items-center gap-2",
                                        "MQTT/Home Assistant"
                                        span { class: "badge badge-secondary", "Alpha" }
                                    }
                                }
                                // The broker form lives in its own section far
                                // below this table, so a user who flips the
                                // toggle with no broker saved would otherwise
                                // get silence. Say what is missing here, and
                                // offer the jump (#605).
                                td { class: "py-2 px-3",
                                    if mqtt_enabled() {
                                        if let Some(status) = mqtt_status.read().clone().flatten() {
                                            // "Publishing" now means the broker
                                            // answered, not merely that the task
                                            // started (#607). A broker that never
                                            // answers used to land in this same
                                            // branch and read as success.
                                            if status.is_connected() {
                                                // Publishing into a broker
                                                // nobody reads is not success,
                                                // however well the publishing
                                                // itself is going (#610). This
                                                // row used to show a green tick
                                                // for exactly that case.
                                                if status.should_warn_home_assistant_missing() {
                                                    button {
                                                        r#type: "button",
                                                        class: "text-yellow-500 underline text-left",
                                                        onclick: move |_| scroll_to_element("mqtt-anchor"),
                                                        "Publishing, but Home Assistant isn't set up to receive it"
                                                    }
                                                } else if status.is_environment_managed() {
                                                    span { class: "status-ok", "✓ Publishing · via add-on" }
                                                } else {
                                                    span { class: "status-ok", "✓ Publishing" }
                                                }
                                            } else if status.connection_problem().is_some() {
                                                button {
                                                    r#type: "button",
                                                    class: "status-err underline",
                                                    onclick: move |_| scroll_to_element("mqtt-anchor"),
                                                    "Can't reach the broker — see why"
                                                }
                                            } else if status.running {
                                                span { class: "text-yellow-500", "Connecting…" }
                                            } else if status.configured {
                                                span { class: "text-yellow-500", "Configured · waiting" }
                                            } else {
                                                button {
                                                    r#type: "button",
                                                    class: "text-yellow-500 underline",
                                                    onclick: move |_| scroll_to_element("mqtt-anchor"),
                                                    "No broker yet — set one up"
                                                }
                                            }
                                        } else { "..." }
                                    } else if is_addon {
                                        // Under the add-on this is not a
                                        // missing feature (#613): the
                                        // integration above already puts
                                        // zones into Home Assistant, and
                                        // MQTT is a second, optional route.
                                        span { class: "text-muted", "Off — not needed, the integration handles this" }
                                    } else {
                                        span { class: "text-muted", "Off — no Home Assistant entities" }
                                    }
                                }
                            }
                            // Controllers (page only, no adapter)
                            tr { class: "border-b border-default",
                                td { class: "py-2 px-3",
                                    FeatureToggle {
                                        label: "Show Controllers page",
                                        enabled: !hide_knobs(),
                                        onclick: move |_| {
                                            toggle_setting(SettingsToggle::HideKnobs(hide_knobs()));
                                        }
                                    }
                                }
                                td { class: "py-2 px-3", "Controllers" }
                                td { class: "py-2 px-3 text-muted", "-" }
                            }
                        }
                }
            }

            ServerCapabilities {
                enabled: roon_enabled(),
                direct_allowed: roon_direct(),
                writes_allowed: roon_native_writes(),
                history_profile: confirmed_settings.read().as_ref().unwrap_or(&initial_settings)
                    .capabilities.roon_history_profile().unwrap_or_default().to_owned(),
                managed_zones,
                mcp_admin: confirmed_settings.read().as_ref().map_or(
                    initial_settings.capabilities.mcp_admin == Some(true),
                    |s| s.capabilities.mcp_admin == Some(true),
                ),
                loaded: confirmed_settings.read().is_some(),
                settings_failed: matches!(settings.read().as_ref(), Some(None)),
                status: roon_status,
                on_toggle: toggle_setting,
            }

            div { id: "streaming-providers-anchor",
                section {
                    class: "mb-8",
                    hidden: !(spotify_enabled() || applemusic_enabled() || musicassistant_enabled()),
                    aria_labelledby: "streaming-heading",
                div { class: "mb-4",
                    h2 { id: "streaming-heading", class: "text-xl font-semibold", "Streaming providers" }
                    p { class: "text-muted text-sm", "Connect providers without sharing credentials with the browser." }
                }

                // Provider cards occupy the full settings column. Their own
                // setup panes remain responsive two-column layouts; keeping
                // the outer grid single-column prevents Spotify's configuration
                // form from being needlessly squeezed beside another provider.
                div { class: "grid gap-4",
                    // Keep authorization and client settings as separate
                    // actions so the credential boundary stays explicit.
                    div {
                        class: "card p-5 sm:p-6",
                        hidden: !spotify_enabled(),
                        aria_labelledby: "spotify-heading",
                        div { class: "flex flex-col gap-3 sm:flex-row sm:items-start sm:justify-between",
                            div {
                                h3 { id: "spotify-heading", class: "text-lg font-semibold flex items-center gap-2",
                                    "Spotify Connect"
                                    span { class: "badge badge-secondary", "Alpha" }
                                }
                                p { class: "mt-1 text-sm text-secondary", "Control existing Spotify Connect devices. UHC does not act as a receiver." }
                                p { class: "mt-2 text-sm text-secondary",
                                    "New Spotify authorization uses a paired HiPhi Cloud account for the secure callback only. "
                                    a {
                                        class: "link",
                                        href: "https://hiphi.audio/#cloud",
                                        target: "_blank",
                                        rel: "noopener noreferrer",
                                        "Why HiPhi Cloud?"
                                    }
                                }
                                div { class: "mt-4 rounded-md border border-default bg-elevated p-4 text-sm",
                                    p { class: "font-medium text-primary", "Before you start" }
                                    p { class: "mt-1 text-secondary",
                                        "Spotify requires the owner of a Development Mode app to have an active Spotify Premium subscription. Each Spotify account using playback control also needs Premium. If the owner's Premium lapses, the app stops working until the owner resubscribes."
                                    }
                                    p { class: "mt-2 text-secondary",
                                        "A Development Mode app supports up to five authenticated Spotify users. Add any account other than the app owner under Users Management in the Spotify dashboard."
                                    }
                                    p { class: "mt-2 text-secondary",
                                        "HiPhi Cloud routes a one-use authorization response to this paired installation. It does not retain the authorization code. It never receives your Client Secret, PKCE verifier, or Spotify access and refresh tokens. UHC exchanges the code directly with Spotify and keeps the access and refresh tokens encrypted on this UHC server."
                                    }
                                    a {
                                        class: "link mt-2 inline-block",
                                        href: "https://developer.spotify.com/documentation/web-api/concepts/quota-modes",
                                        target: "_blank",
                                        rel: "noopener noreferrer",
                                        "Spotify Premium and Development Mode requirements"
                                    }
                                }
                                div {
                                    class: "mt-2",
                                    hidden: spotify_account.is_none(),
                                    aria_hidden: spotify_account.is_none(),
                                    p { class: "text-sm text-secondary", "Signed in as "
                                        strong { class: "text-primary", "{spotify_account_display}" }
                                    }
                                    details { class: "mt-1 text-xs text-muted",
                                        summary { class: "cursor-pointer", "Show account details" }
                                        div { class: "mt-1 space-y-0.5",
                                            p { "Spotify ID: {spotify_account_id}" }
                                            p { "Email: {spotify_account_email}" }
                                        }
                                    }
                                }
                                div {
                                    class: "mt-3",
                                    hidden: spotify_account_error.is_none(),
                                    aria_hidden: spotify_account_error.is_none(),
                                    p { class: "status-err", role: "alert", "Spotify could not refresh this connection: {spotify_account_error.unwrap_or_default()}" }
                                    p {
                                        class: "mt-2 text-sm text-secondary",
                                        hidden: !spotify_account_error_hint,
                                        "Add the Spotify account email to this app's Development-mode Users list, then reconnect."
                                    }
                                }
                            }
                            if !spotify_enabled() {
                                span { class: "badge badge-secondary shrink-0", "Disabled" }
                            } else if spotify_connected {
                                span { class: "badge badge-success shrink-0", "Connected" }
                            } else if spotify_configured {
                                span { class: "badge badge-secondary shrink-0", "Configured" }
                            } else {
                                span { class: "badge badge-secondary shrink-0", "Setup required" }
                            }
                        }

                        // Success feedback from the Spotify return trip stays a
                        // card-level status line; error feedback renders inside
                        // the Connect step (#597: errors live in their step).
                        p {
                            class: "mt-4 status-ok",
                            hidden: callback_message.as_ref().is_none_or(|feedback| feedback.is_error),
                            aria_hidden: callback_message.as_ref().is_none_or(|feedback| feedback.is_error),
                            role: "status",
                            aria_live: "polite",
                            "{callback_message.as_ref().filter(|feedback| !feedback.is_error).map(|feedback| feedback.message.as_str()).unwrap_or_default()}"
                        }

                        // Onboarding stepper (#597): exactly one step's action is
                        // visible at a time; completed steps collapse to a checked
                        // line that reopens on click; upcoming steps stay dimmed
                        // and inert. Every step body stays mounted and toggles
                        // `hidden` so hydration and event handlers never shift and
                        // step transitions cause no scroll jumps.
                        ol { class: "mt-5 grid list-none gap-3 p-0", aria_label: "Spotify setup steps",

                            // Step 1 -- create the Spotify app (dashboard-side; completes
                            // via attestation or implicitly once the server is configured).
                            li { class: spotify_step_class(1, spotify_step1_complete),
                                div { class: "flex items-start gap-3",
                                    span {
                                        class: if spotify_step1_complete { "flex h-6 w-6 shrink-0 items-center justify-center rounded-full border border-default text-xs status-ok" } else { "flex h-6 w-6 shrink-0 items-center justify-center rounded-full border border-default text-xs text-muted" },
                                        aria_hidden: true,
                                        if spotify_step1_complete { "✓" } else { "1" }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "flex min-w-0 flex-1 cursor-pointer flex-col items-start text-left disabled:cursor-default",
                                        disabled: !spotify_step1_complete,
                                        aria_expanded: spotify_step1_open,
                                        aria_controls: "spotify-step-1-body",
                                        onclick: move |_| {
                                            let reopened = *spotify_reopen_step.peek();
                                            spotify_reopen_step.set(if reopened == Some(1) { None } else { Some(1) });
                                        },
                                        span { class: "font-medium", "Create a Spotify app" }
                                        span {
                                            class: "text-xs text-muted",
                                            hidden: !spotify_step1_complete || spotify_step1_open,
                                            "Done -- using your Spotify app"
                                        }
                                    }
                                    span { class: "group relative shrink-0",
                                        button {
                                            r#type: "button",
                                            class: "flex h-8 w-8 items-center justify-center rounded-full text-muted",
                                            aria_expanded: spotify_info_pinned == Some(1),
                                            aria_controls: "spotify-step-1-info",
                                            aria_label: "More about creating a Spotify app",
                                            onclick: move |_| {
                                                let pinned = *spotify_info_open.peek();
                                                spotify_info_open.set(if pinned == Some(1) { None } else { Some(1) });
                                            },
                                            "ⓘ"
                                        }
                                        div { id: "spotify-step-1-info", class: spotify_info_panel_class(1), role: "note",
                                            p { "Create a personal Development Mode app in Spotify's dashboard. Give it any name, select Web API, and accept Spotify's terms. The app is not published." }
                                            p { class: "mt-2", "The app owner needs active Spotify Premium. Add any other Spotify account that will authorize UHC under Users Management." }
                                        }
                                    }
                                }
                                div {
                                    id: "spotify-step-1-body",
                                    hidden: !spotify_step1_open,
                                    aria_hidden: !spotify_step1_open,
                                    p { class: "mt-2 text-sm text-secondary", "Create an app in Spotify's developer dashboard. Select Web API when Spotify asks which API you plan to use." }
                                    div { class: "mt-3 flex flex-wrap gap-2",
                                        a {
                                            class: "btn btn-primary min-h-11 inline-flex items-center",
                                            href: "https://developer.spotify.com/dashboard",
                                            target: "_blank",
                                            rel: "noopener noreferrer",
                                            "Open the Spotify dashboard"
                                        }
                                        button {
                                            r#type: "button",
                                            class: "btn btn-outline min-h-11",
                                            onclick: move |_| {
                                                spotify_step_app_done.set(true);
                                                spotify_reopen_step.set(None);
                                            },
                                            "I have an app"
                                        }
                                    }
                                }
                            }

                            // Step 2 -- register HiPhi's fixed callback address.
                            li { class: spotify_step_class(2, spotify_step2_complete),
                                div { class: "flex items-start gap-3",
                                    span {
                                        class: if spotify_step2_complete { "flex h-6 w-6 shrink-0 items-center justify-center rounded-full border border-default text-xs status-ok" } else { "flex h-6 w-6 shrink-0 items-center justify-center rounded-full border border-default text-xs text-muted" },
                                        aria_hidden: true,
                                        if spotify_step2_complete { "✓" } else { "2" }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "flex min-w-0 flex-1 cursor-pointer flex-col items-start text-left disabled:cursor-default",
                                        disabled: !spotify_step2_complete,
                                        aria_expanded: spotify_step2_open,
                                        aria_controls: "spotify-step-2-body",
                                        onclick: move |_| {
                                            let reopened = *spotify_reopen_step.peek();
                                            spotify_reopen_step.set(if reopened == Some(2) { None } else { Some(2) });
                                        },
                                        span { class: "font-medium", "Tell Spotify where to send you back" }
                                        span {
                                            class: "text-xs text-muted",
                                            hidden: !spotify_step2_complete || spotify_step2_open,
                                            "Done -- callback address registered"
                                        }
                                    }
                                    span { class: "group relative shrink-0",
                                        button {
                                            r#type: "button",
                                            class: "flex h-8 w-8 items-center justify-center rounded-full text-muted",
                                            aria_expanded: spotify_info_pinned == Some(2),
                                            aria_controls: "spotify-step-2-info",
                                            aria_label: "More about the callback address",
                                            onclick: move |_| {
                                                let pinned = *spotify_info_open.peek();
                                                spotify_info_open.set(if pinned == Some(2) { None } else { Some(2) });
                                            },
                                            "ⓘ"
                                        }
                                        div { id: "spotify-step-2-info", class: spotify_info_panel_class(2), role: "note",
                                            p { "Spotify sends your browser to HiPhi's fixed secure callback. HiPhi routes the one-use response to this paired UHC installation and does not retain the authorization code." }
                                            p { class: "mt-2", "UHC keeps the PKCE verifier local, exchanges the code directly with Spotify, and stores the access and refresh tokens encrypted on this UHC server." }
                                            p { class: "mt-2", "The address never changes, so you register it once and never run a tunnel or expose this server." }
                                        }
                                    }
                                }
                                div {
                                    id: "spotify-step-2-body",
                                    hidden: !spotify_step2_open,
                                    aria_hidden: !spotify_step2_open,

                                        div {
                                            p { class: "mt-2 text-sm text-secondary", "Add this exact address to your Spotify app under Redirect URIs." }
                                            div { class: "mt-2 flex flex-col gap-2 sm:flex-row sm:items-stretch",
                                                code {
                                                    id: "spotify-callback-url-display",
                                                    class: "block min-w-0 flex-1 overflow-x-auto break-all rounded-md bg-hover px-3 py-3 text-xs select-all",
                                                    "{DEFAULT_SPOTIFY_REDIRECT_URI}"
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "btn btn-outline btn-sm shrink-0",
                                                    aria_label: "Copy Spotify callback URL",
                                                    onclick: move |_| copy_to_clipboard(DEFAULT_SPOTIFY_REDIRECT_URI.to_string(), spotify_callback_copy_state),
                                                    span { aria_live: "polite", "{spotify_callback_copy_state().label(\"Copy URL\")}" }
                                                }
                                            }
                                            p { class: "mt-2 text-xs text-muted", "HiPhi Cloud routes the callback response but does not retain the authorization code. Spotify tokens and playback authority stay on this UHC installation." }
                                        }
                                                                        button {
                                        id: "spotify-callback-registered",
                                        r#type: "button",
                                        class: "btn btn-outline mt-3 min-h-11",
                                        onclick: move |_| {
                                            spotify_step_callback_done.set(true);
                                            spotify_reopen_step.set(None);
                                        },
                                        "I've added it to Spotify"
                                    }

                                }
                            }

                            // Step 3 -- Client ID (server state: configured). The
                            // secret stays behind Advanced; errors render here.
                            li { class: spotify_step_class(3, spotify_step3_complete),
                                div { class: "flex items-start gap-3",
                                    span {
                                        class: if spotify_step3_complete { "flex h-6 w-6 shrink-0 items-center justify-center rounded-full border border-default text-xs status-ok" } else { "flex h-6 w-6 shrink-0 items-center justify-center rounded-full border border-default text-xs text-muted" },
                                        aria_hidden: true,
                                        if spotify_step3_complete { "✓" } else { "3" }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "flex min-w-0 flex-1 cursor-pointer flex-col items-start text-left disabled:cursor-default",
                                        disabled: !spotify_step3_complete,
                                        aria_expanded: spotify_step3_open,
                                        aria_controls: "spotify-step-3-body",
                                        onclick: move |_| {
                                            let reopened = *spotify_reopen_step.peek();
                                            spotify_reopen_step.set(if reopened == Some(3) { None } else { Some(3) });
                                        },
                                        span { class: "font-medium", "Enter your Client ID" }
                                        span {
                                            class: "text-xs text-muted",
                                            hidden: !spotify_step3_complete || spotify_step3_open,
                                            "Done -- saved on this UHC server"
                                        }
                                    }
                                    span { class: "group relative shrink-0",
                                        button {
                                            r#type: "button",
                                            class: "flex h-8 w-8 items-center justify-center rounded-full text-muted",
                                            aria_expanded: spotify_info_pinned == Some(3),
                                            aria_controls: "spotify-step-3-info",
                                            aria_label: "More about the Client ID",
                                            onclick: move |_| {
                                                let pinned = *spotify_info_open.peek();
                                                spotify_info_open.set(if pinned == Some(3) { None } else { Some(3) });
                                            },
                                            "ⓘ"
                                        }
                                        div { id: "spotify-step-3-info", class: spotify_info_panel_class(3), role: "note",
                                            p { "The Client ID is the long code on your app's page in the Spotify dashboard. It identifies your app; it is not a password, and it is stored on this UHC server -- never in the browser." }
                                            p { class: "mt-2", "HiPhi never receives your Client Secret or PKCE verifier. UHC stores the Spotify access and refresh tokens encrypted on this server." }
                                        }
                                    }
                                }
                                div {
                                    id: "spotify-step-3-body",
                                    hidden: !spotify_step3_open,
                                    aria_hidden: !spotify_step3_open,
                                    p { class: "mt-2 text-sm text-secondary", "Copy the Client ID from your app's page in the Spotify dashboard and save it here." }
                                    label { class: "mt-3 block text-sm font-medium", r#for: "spotify-client-id", "Client ID" }
                                    input {
                                        id: "spotify-client-id",
                                        class: "input mt-1 min-h-11 w-full",
                                        value: spotify_client_id(),
                                        autocomplete: "off",
                                        oninput: move |event| {
                                            spotify_local_setup_saved.set(false);
                                            spotify_resave_needed.set(true);
                                            spotify_client_id.set(event.value());
                                        },
                                    }
                                    button {
                                        id: "spotify-save-client-settings",
                                        r#type: "button",
                                        class: "btn btn-primary mt-4 min-h-11 w-full sm:w-auto",
                                        disabled: spotify_action() == ProviderActionState::Loading,
                                        aria_busy: spotify_action() == ProviderActionState::Loading,
                                        aria_describedby: "spotify-client-settings-status",
                                        onclick: save_spotify_local,
                                        if spotify_action() == ProviderActionState::Loading { "Saving…" } else { "Save" }
                                    }
                                    p {
                                        id: "spotify-client-settings-status",
                                        class: if spotify_status_is_error { "mt-2 status-err" } else { "mt-2 text-sm text-secondary" },
                                        hidden: spotify_scope != 3 || spotify_status_message.is_none(),
                                        role: if spotify_status_is_error { "alert" } else { "status" },
                                        aria_live: "polite",
                                        "{spotify_status_message.as_deref().unwrap_or_default()}"
                                    }
                                }
                            }

                            // Step 4 -- connect the account (server state: connected).
                            li { class: spotify_step_class(4, spotify_step4_complete),
                                div { class: "flex items-start gap-3",
                                    span {
                                        class: if spotify_step4_complete { "flex h-6 w-6 shrink-0 items-center justify-center rounded-full border border-default text-xs status-ok" } else { "flex h-6 w-6 shrink-0 items-center justify-center rounded-full border border-default text-xs text-muted" },
                                        aria_hidden: true,
                                        if spotify_step4_complete { "✓" } else { "4" }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "flex min-w-0 flex-1 cursor-pointer flex-col items-start text-left disabled:cursor-default",
                                        disabled: !spotify_step4_complete,
                                        aria_expanded: spotify_step4_open,
                                        aria_controls: "spotify-step-4-body",
                                        onclick: move |_| {
                                            let reopened = *spotify_reopen_step.peek();
                                            spotify_reopen_step.set(if reopened == Some(4) { None } else { Some(4) });
                                        },
                                        span { class: "font-medium", "Connect your account" }
                                        span {
                                            class: "text-xs status-ok",
                                            hidden: !spotify_step4_complete || spotify_step4_open,
                                            "Connected as {spotify_account_display}"
                                        }
                                    }
                                    span { class: "group relative shrink-0",
                                        button {
                                            r#type: "button",
                                            class: "flex h-8 w-8 items-center justify-center rounded-full text-muted",
                                            aria_expanded: spotify_info_pinned == Some(4),
                                            aria_controls: "spotify-step-4-info",
                                            aria_label: "More about connecting",
                                            onclick: move |_| {
                                                let pinned = *spotify_info_open.peek();
                                                spotify_info_open.set(if pinned == Some(4) { None } else { Some(4) });
                                            },
                                            "ⓘ"
                                        }
                                        div { id: "spotify-step-4-info", class: spotify_info_panel_class(4), role: "note",
                                            p { "Connect opens HiPhi's owner check and then Spotify's approval page for the app you created. The response returns only to this paired installation." }
                                            p { class: "mt-2", "Your sign-in lives on this UHC server and renews itself locally. Reconnecting later uses the same fixed callback address." }
                                        }
                                    }
                                }
                                div {
                                    id: "spotify-step-4-body",
                                    hidden: !spotify_step4_open,
                                    aria_hidden: !spotify_step4_open,
                                    p { class: "mt-2 text-sm text-secondary", "Approve access on Spotify's page -- you'll land right back here." }
                                    p {
                                        class: "mt-2 status-err",
                                        hidden: !callback_message.as_ref().is_some_and(|feedback| feedback.is_error),
                                        aria_hidden: !callback_message.as_ref().is_some_and(|feedback| feedback.is_error),
                                        role: "alert",
                                        aria_live: "polite",
                                        "{callback_message.as_ref().filter(|feedback| feedback.is_error).map(|feedback| feedback.message.as_str()).unwrap_or_default()}"
                                    }
                                    button {
                                        id: "spotify-connect-button",
                                        r#type: "button",
                                        class: "btn btn-primary mt-3 min-h-11 w-full sm:w-auto",
                                        disabled: spotify_action() == ProviderActionState::Loading || !spotify_step3_complete,
                                        aria_busy: spotify_action() == ProviderActionState::Loading,
                                        aria_describedby: "spotify-connect-status",
                                        onclick: start_spotify_oauth,
                                        if spotify_action() == ProviderActionState::Loading { "Opening Spotify…" } else if spotify_connected { "Reconnect Spotify" } else if spotify_step3_complete { "Connect Spotify" } else { "Finish the steps above first" }
                                    }
                                    p {
                                        id: "spotify-connect-status",
                                        class: if spotify_status_is_error { "mt-2 status-err" } else { "mt-2 text-sm text-secondary" },
                                        hidden: spotify_scope != 4 || spotify_status_message.is_none(),
                                        role: if spotify_status_is_error { "alert" } else { "status" },
                                        aria_live: "polite",
                                        "{spotify_status_message.as_deref().unwrap_or_default()}"
                                    }
                                }
                            }
                        }
                        div {
                            class: "flex justify-end",
                            hidden: !spotify_configured,
                            aria_hidden: !spotify_configured,
                            button {
                                r#type: "button",
                                class: "btn btn-outline btn-sm min-h-11",
                                onclick: refresh_providers,
                                aria_label: "Refresh Spotify devices",
                                "Refresh devices"
                            }
                        }
                        div {
                            hidden: !(spotify_configured && spotify_devices.is_some()),
                            aria_hidden: !(spotify_configured && spotify_devices.is_some()),
                            div { class: "flex items-center justify-between gap-3",
                                h4 { class: "font-medium",
                                    if let Some(ref devices) = spotify_devices {
                                        "Available devices ({devices.len()})"
                                    } else {
                                        "Available devices"
                                    }
                                }
                            }
                            div {
                                class: "rounded-md border border-default bg-elevated p-4",
                                hidden: !spotify_devices.as_ref().is_some_and(Vec::is_empty),
                                aria_hidden: !spotify_devices.as_ref().is_some_and(Vec::is_empty),
                                role: "status",
                                aria_live: "polite",
                                p { class: "font-medium", "No Spotify devices found" }
                                p { class: "mt-1 text-sm text-secondary", "Start Spotify on a Connect-capable player; UHC will detect it automatically." }
                            }
                            div {
                                hidden: spotify_devices.as_ref().is_none_or(Vec::is_empty),
                                aria_hidden: spotify_devices.as_ref().is_none_or(Vec::is_empty),
                                ul { class: "mt-3 grid gap-2 sm:grid-cols-2", aria_label: "Spotify devices",
                                    if let Some(ref devices) = spotify_devices {
                                        for device in devices {
                                            li { class: "flex min-h-14 items-center justify-between gap-3 rounded-md border border-default bg-elevated px-3 py-2",
                                                div { class: "min-w-0",
                                                    p { class: "font-medium", "{device.zone_name}" }
                                                    details { class: "mt-1 text-xs text-muted",
                                                        summary { class: "cursor-pointer", "Show device ID" }
                                                        code { class: "mt-1 block break-all", "{device.zone_id}" }
                                                    }
                                                }
                                                span { class: if zone_state_label(device) == "unknown" { "text-muted text-sm" } else { "status-ok text-sm" }, "{spotify_device_state_label(device)}" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        div {
                            class: "rounded-md border border-default bg-elevated p-4",
                            hidden: !(spotify_configured && provider_zones_result.is_none()),
                            aria_hidden: !(spotify_configured && provider_zones_result.is_none()),
                            role: "status",
                            aria_live: "polite",
                            "Loading Spotify devices…"
                        }
                        div {
                            class: "rounded-md border border-default bg-elevated p-4 status-err",
                            hidden: !(spotify_configured && provider_zones_result.as_ref().is_some_and(|result| result.is_err())),
                            aria_hidden: !(spotify_configured && provider_zones_result.as_ref().is_some_and(|result| result.is_err())),
                            role: "alert",
                            "Unable to load Spotify devices. Refresh and try again."
                        }

                        div {
                            class: "mt-5 flex flex-wrap items-center gap-3 border-t border-default pt-4",
                            hidden: !(spotify_configured || spotify_connected),
                            aria_hidden: !(spotify_configured || spotify_connected),
                                button {
                                    r#type: "button",
                                    class: "btn btn-outline min-h-11",
                                    disabled: spotify_action() == ProviderActionState::Loading,
                                    aria_describedby: "spotify-disconnect-status",
                                    onclick: disconnect_spotify,
                                    "Disconnect Spotify"
                                }
                                p {
                                    id: "spotify-disconnect-status",
                                    class: if spotify_status_is_error { "status-err" } else { "text-sm text-secondary" },
                                    hidden: spotify_scope != 5 || spotify_status_message.is_none(),
                                    role: if spotify_status_is_error { "alert" } else { "status" },
                                    aria_live: "polite",
                                    "{spotify_status_message.as_deref().unwrap_or_default()}"
                                }
                            }
                        }
                    }

                    div {
                        class: "card p-5 sm:p-6",
                        hidden: !musicassistant_enabled(),
                        aria_labelledby: "musicassistant-heading",
                        h3 { id: "musicassistant-heading", class: "text-lg font-semibold flex items-center gap-2",
                            "Music Assistant"
                            span { class: "badge badge-secondary", "Alpha" }
                        }
                        p { class: "mt-1 text-sm text-secondary", "Connect UHC directly to a Music Assistant server. Its access token is encrypted and never returned to this page." }
                        if let Some(status) = musicassistant_status.read().clone().flatten() {
                            div { class: "mt-3 text-sm",
                                if status.running {
                                    p { class: "status-ok", "Connected" }
                                    p { class: "mt-1 text-secondary", "Your Music Assistant zones are ready to use in UHC." }
                                    Link { class: "link mt-2 inline-flex min-h-11 items-center", to: Route::Zones {}, "View discovered zones" }
                                }
                                else if status.configured { p { class: "text-yellow-500", "Configured, not currently connected" } }
                                else { p { class: "text-muted", "Setup required" } }
                                if let Some(endpoint) = status.endpoint {
                                    p { class: "mt-1 text-secondary",
                                        "Current endpoint: "
                                        if endpoint.tls { "HTTPS" } else { "HTTP" }
                                        "://{endpoint.host}:{endpoint.port}"
                                    }
                                }
                                if let Some(message) = status.error {
                                    p { class: "mt-2 status-err", role: "alert", "{message}" }
                                }
                            }
                        }
                        if musicassistant_status
                            .read()
                            .clone()
                            .flatten()
                            .is_none_or(|status| !status.configured)
                        {
                            div { class: "mt-4 border-y border-default py-4",
                                h4 { class: "font-medium", "Before you connect" }
                                p { class: "mt-1 text-sm text-secondary", "Create a long-lived access token in Music Assistant, then paste it here." }
                                p { class: "mt-1 text-sm text-muted", "You need the server address and token; the default port is 8095." }
                            }
                        }
                        div { class: "mt-4 grid gap-4 sm:grid-cols-2",
                            div {
                                label { class: "block text-sm font-medium", r#for: "musicassistant-host", "Server host" }
                                input { id: "musicassistant-host", class: "input mt-1 min-h-11 w-full", value: musicassistant_host(), autocomplete: "url", placeholder: "music-assistant.local", oninput: move |event| musicassistant_host.set(event.value()) }
                            }
                            div {
                                label { class: "block text-sm font-medium", r#for: "musicassistant-port", "Port" }
                                input { id: "musicassistant-port", class: "input mt-1 min-h-11 w-full", r#type: "number", value: musicassistant_port(), oninput: move |event| musicassistant_port.set(event.value()) }
                            }
                            div { class: "sm:col-span-2",
                                label { class: "block text-sm font-medium", r#for: "musicassistant-token", "Long-lived access token" }
                                input { id: "musicassistant-token", class: "input mt-1 min-h-11 w-full", r#type: "password", value: musicassistant_token(), autocomplete: "new-password", placeholder: "Leave blank to keep the saved token", oninput: move |event| musicassistant_token.set(event.value()) }
                            }
                        }
                        label { class: "mt-4 flex items-center gap-2 text-sm",
                            input { r#type: "checkbox", checked: musicassistant_tls(), onchange: move |event| musicassistant_tls.set(event.checked()) }
                            "Use HTTPS (recommended)"
                        }
                        details { class: "mt-4 border-t border-default pt-4", open: musicassistant_insecure_http(),
                            summary { class: "cursor-pointer text-sm font-medium text-secondary", "Advanced connection options" }
                            p { class: "mt-2 text-sm text-muted", "Only use plaintext HTTP when UHC and Music Assistant communicate over a trusted local or private network." }
                            label { class: "mt-3 flex items-center gap-2 text-sm",
                                input { r#type: "checkbox", checked: musicassistant_insecure_http(), onchange: move |event| musicassistant_insecure_http.set(event.checked()) }
                                "Allow plaintext HTTP for this trusted local/private peer"
                            }
                        }
                        button { id: "musicassistant-save-settings", r#type: "button", class: "btn btn-primary mt-5 min-h-11", disabled: musicassistant_action() == ProviderActionState::Loading, aria_busy: musicassistant_action() == ProviderActionState::Loading, onclick: save_musicassistant,
                            if musicassistant_action() == ProviderActionState::Loading { "Checking connection…" } else { "Save and connect" }
                        }
                        p { class: "mt-2 text-sm status-err", hidden: musicassistant_error().is_none(), role: "alert", "{musicassistant_error().unwrap_or_default()}" }
                    }

                    // Apple Music pairing is initiated by the companion after
                    // Bonjour discovery. Settings is a calm confirmation
                    // surface, never a second setup form.
                    div {
                        class: "card p-5 sm:p-6",
                        hidden: !applemusic_enabled(),
                        aria_labelledby: "apple-music-heading",
                        div { class: "flex items-start justify-between gap-3",
                            div {
                                h3 { id: "apple-music-heading", class: "text-lg font-semibold flex items-center gap-2",
                                    "Apple Music"
                                    span { class: "badge badge-secondary", "Alpha" }
                                }
                                p { class: "mt-1 text-sm text-secondary", "Connect Apple Music on a Mac, iPhone, or iPad, then control that session from UHC." }
                            }
                            if !applemusic_enabled() {
                                span { class: "badge badge-secondary shrink-0", "Disabled" }
                            } else if matches!(apple_music_state, AppleMusicStatusState::Live) {
                                span { class: "badge badge-success shrink-0", "{apple_music_live_count} ", if apple_music_live_count == 1 { "companion live" } else { "companions live" } }
                            } else if matches!(apple_music_state, AppleMusicStatusState::PairedWaiting) {
                                span { class: "badge badge-secondary shrink-0", "Paired · waiting" }
                            } else {
                                span { class: "badge badge-secondary shrink-0", "Not paired" }
                            }
                        }
                        if let Some(ref status) = apple_st {
                            if let Some(pending) = status.pending_pairings.first() {
                                div { class: "mt-5 rounded-lg bg-surface-muted p-5",
                                    p { class: "font-medium", "Confirm the code on your companion" }
                                    p { class: "mt-2 text-sm text-secondary", "UHC found a companion on your local network. Check that this code matches the code on the companion, then confirm there." }
                                    p { class: "mt-4 font-mono text-4xl font-semibold tracking-[0.22em] text-primary", aria_label: "Apple Music pairing confirmation code", "{pending.pairing_code}" }
                                    p { class: "mt-3 text-xs text-muted", "Waiting for {pending.bridge_id} to confirm. This request expires automatically if it is not confirmed." }
                                }
                            } else if status.companions.is_empty() {
                                if status.paired {
                                    div { class: "mt-5 rounded-lg bg-surface-muted p-5",
                                        p { class: "font-medium", "Paired; waiting for companion" }
                                        p { class: "mt-2 text-sm text-secondary", "Pairing is saved. UHC is waiting for the companion to reconnect over Bonjour." }
                                    }
                                } else {
                                    div { class: "mt-5 rounded-lg bg-surface-muted p-5",
                                        p { class: "font-medium", "Pair a companion" }
                                        p { class: "mt-2 text-sm text-secondary", "Open the UHC Apple Music Companion on your iPhone, iPad, or Mac. Authorize Apple Music, then choose Find UHC and show code. The matching code will appear here." }
                                    }
                                }
                            } else {
                                div { class: "mt-4 grid gap-3 sm:grid-cols-2",
                                    for companion in status.companions.iter() {
                                        div { class: "rounded-lg bg-surface-muted p-4",
                                            div { class: "flex items-center justify-between gap-3",
                                                p { class: "font-medium truncate", "{companion.display_name}" }
                                                span { class: if companion.paired && companion.live { "badge badge-success" } else { "badge badge-secondary" }, if companion.paired && companion.live { "Live" } else { "Offline · paired" } }
                                            }
                                            p { class: "mt-2 text-xs text-secondary", if companion.paired && companion.live { "Ready for playback through UHC." } else if companion.paired { "Pairing is saved. Open the companion app to reconnect it to UHC." } else { "Waiting for this companion to finish pairing." } }
                                            div { class: "mt-3 flex flex-wrap items-center gap-3",
                                                button {
                                                    r#type: "button",
                                                    class: "btn btn-outline min-h-9 px-3 text-sm",
                                                    onclick: {
                                                        let bridge_id = companion.bridge_id.clone();
                                                        let current_name = companion.display_name.clone();
                                                        move |_| {
                                                            let Some(display_name) = browser_prompt("Name this Apple Music companion", &current_name) else { return; };
                                                            let mut apple_bridge_status = apple_bridge_status;
                                                            let bridge_id = bridge_id.clone();
                                                            spawn(async move {
                                                                let _ = crate::app::api::post_json_no_response(
                                                                    "/api/bridges/applemusic/rename",
                                                                    &serde_json::json!({ "bridge_id": bridge_id, "display_name": display_name }),
                                                                ).await;
                                                                apple_bridge_status.restart();
                                                            });
                                                        }
                                                    },
                                                    "Rename"
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "btn btn-ghost min-h-9 px-3 text-sm text-danger",
                                                    onclick: {
                                                        let bridge_id = companion.bridge_id.clone();
                                                        let display_name = companion.display_name.clone();
                                                        move |_| {
                                                            if !browser_confirm(&format!("Remove {display_name} from UHC? This revokes its saved pairing.")) { return; }
                                                            let mut apple_bridge_status = apple_bridge_status;
                                                            let bridge_id = bridge_id.clone();
                                                            spawn(async move {
                                                                let _ = crate::app::api::post_json_no_response(
                                                                    "/api/bridges/applemusic/remove",
                                                                    &serde_json::json!({ "bridge_id": bridge_id }),
                                                                ).await;
                                                                apple_bridge_status.restart();
                                                            });
                                                        }
                                                    },
                                                    "Remove companion"
                                                }
                                            }
                                            p { class: "mt-3 text-[11px] text-muted", "Device ID: {companion.bridge_id}" }
                                        }
                                    }
                                }
                            }
                        } else {
                            p { class: "mt-5 text-sm text-muted", role: "status", aria_live: "polite", "Checking for Apple Music companions…" }
                        }
                        button {
                            r#type: "button",
                            class: "btn btn-outline mt-5 min-h-11",
                            onclick: move |_| {
                                apple_bridge_status.restart();
                            },
                            "Check again"
                        }
                }
                }
                }
            }

            // Home Assistant integration (#613). Add-on only: on a standalone
            // install the add-on never ran, so there is no install to report
            // and no restart to ask for, and this whole block stays out of
            // the way.
            if let Some(ha) = ha_status.clone() {
                if ha.addon {
                    section {
                        id: "ha-integration",
                        class: "mb-8",
                        aria_labelledby: "ha-integration-heading",
                        div { class: "mb-4",
                            div { class: "flex items-center gap-2",
                                h2 { id: "ha-integration-heading", class: "text-xl font-semibold",
                                    "Home Assistant"
                                }
                                // Same ⓘ disclosure as the MQTT section
                                // (#597): one line on screen, the detail
                                // one click away.
                                span { class: "group relative shrink-0",
                                    button {
                                        r#type: "button",
                                        class: "flex h-8 w-8 items-center justify-center rounded-full text-muted",
                                        aria_expanded: ha_info_open(),
                                        aria_controls: "ha-integration-info",
                                        aria_label: "More about the Home Assistant integration",
                                        onclick: move |_| {
                                            let open = *ha_info_open.peek();
                                            ha_info_open.set(!open);
                                        },
                                        "ⓘ"
                                    }
                                    div { id: "ha-integration-info", class: ha_info_panel_class, role: "note",
                                        p { "This add-on copies the Unified Hi-Fi Control integration into Home Assistant for you. Home Assistant only picks up new integrations when it starts, which is why it needs one restart." }
                                        p { class: "mt-2", "After the restart, look under Settings → Devices & services → Discovered. UHC finds itself on your network, so there is nothing to type." }
                                        p { class: "mt-2", "Each zone becomes a media player you can play, pause, seek, group, and set the volume on." }
                                        p { class: "mt-2", "A copy you installed yourself through HACS, or one you have edited, is never overwritten." }
                                        p { class: "mt-2", "Turn this off with the add-on's install_integration option if you would rather manage it yourself." }
                                    }
                                }
                            }
                            p { class: "text-muted text-sm mt-1",
                                "Your zones as Home Assistant media players. No broker needed."
                            }
                        }
                        div { class: "card p-5 sm:p-6",
                            div { class: "text-sm",
                                if ha.needs_restart {
                                    // The one thing on this page that asks
                                    // the user to act. It is also invisible
                                    // everywhere else: nothing in Home
                                    // Assistant says "an add-on left an
                                    // integration here for you".
                                    p { id: "ha-needs-restart", class: "text-yellow-500 font-medium",
                                        "Restart Home Assistant once to finish setting this up"
                                    }
                                    p { class: "mt-1 text-secondary",
                                        "The integration is installed and waiting. Go to Settings → System, then use the restart button at the top right."
                                    }
                                    p { class: "mt-1 text-secondary",
                                        "After that, Unified Hi-Fi Control appears under Settings → Devices & services → Discovered."
                                    }
                                } else if ha.is_loaded() {
                                    p { id: "ha-integration-loaded", class: "status-ok",
                                        "Home Assistant has the integration — your zones are media players there"
                                    }
                                    p { class: "mt-1 text-secondary",
                                        "If you have not added it yet, it is waiting under Settings → Devices & services → Discovered."
                                    }
                                } else if ha.install_blocked() {
                                    // Everything the add-on could not do.
                                    // One line each, and always an
                                    // alternative - UHC itself is fine.
                                    p { id: "ha-integration-blocked", class: "status-err font-medium",
                                        "The integration could not be installed"
                                    }
                                    p { class: "mt-1 text-secondary",
                                        match ha.install.as_deref() {
                                            Some("skipped_readonly") | Some("skipped_unmapped") => "The add-on could not write to Home Assistant's configuration folder. Everything else here keeps working.",
                                            Some("unavailable") => "This version of the add-on does not carry the integration yet. Updating the add-on is the fix.",
                                            _ => "Check the add-on's Log tab for the reason. Everything else here keeps working.",
                                        }
                                    }
                                    p { class: "mt-1 text-secondary",
                                        "You can also install it through HACS, or set up MQTT below instead."
                                    }
                                } else if ha.install.as_deref() == Some("skipped_disabled") {
                                    p { class: "text-secondary",
                                        "Not installed — the add-on's install_integration option is off."
                                    }
                                } else if ha.install.as_deref() == Some("skipped_foreign") {
                                    p { class: "text-secondary",
                                        "You have your own copy of the integration installed. The add-on leaves it alone."
                                    }
                                } else if ha.install.as_deref() == Some("skipped_modified") {
                                    p { class: "text-secondary",
                                        "Your edited copy of the integration is being kept as-is."
                                    }
                                } else {
                                    // Files are in place; whether Home
                                    // Assistant has them is `unknown` - a
                                    // restart instruction here would be a
                                    // guess, so say only what is certain.
                                    p { class: "text-secondary",
                                        "The integration is installed. If your zones are not in Home Assistant yet, restart Home Assistant once and look under Settings → Devices & services → Discovered."
                                    }
                                }
                                if let Some(version) = ha.version.clone() {
                                    p { class: "mt-2 text-muted text-xs", "Integration version {version}" }
                                }
                            }
                        }
                    }
                }
            }
            div { id: "mqtt-anchor",
                section {
                    class: "mb-8",
                    hidden: !mqtt_enabled(),
                    aria_labelledby: "mqtt-heading",
                    div { class: "mb-4",
                        div { class: "flex items-center gap-2",
                            h2 { id: "mqtt-heading", class: "text-xl font-semibold flex items-center gap-2",
                                "MQTT / Home Assistant"
                                span { class: "badge badge-secondary", "Alpha" }
                            }
                            // One-line summary above, the rest behind ⓘ - the
                            // same disclosure the Spotify stepper uses (#597),
                            // so the setup path never becomes a wall of text.
                            span { class: "group relative shrink-0",
                                button {
                                    r#type: "button",
                                    class: "flex h-8 w-8 items-center justify-center rounded-full text-muted",
                                    aria_expanded: mqtt_info_open(),
                                    aria_controls: "mqtt-info",
                                    aria_label: "More about Home Assistant entities",
                                    onclick: move |_| {
                                        let open = *mqtt_info_open.peek();
                                        mqtt_info_open.set(!open);
                                    },
                                    "ⓘ"
                                }
                                div { id: "mqtt-info", class: mqtt_info_panel_class, role: "note",
                                    p { "Home Assistant discovers the zones by itself, so there is nothing to add per zone - no YAML, no entity list. Set up Home Assistant's MQTT integration, point it at the same broker you enter here, and the entities appear." }
                                    // The two questions the on-screen call to
                                    // action provokes but should not grow to
                                    // answer (#610): "which broker?" and
                                    // "do I have to restart anything?".
                                    p { class: "mt-2", "Adding that integration is a separate step in Home Assistant, under Settings → Devices & services → Add integration → MQTT. If you use the Mosquitto add-on it normally fills the broker in for you." }
                                    p { class: "mt-2", "Nothing here needs restarting afterwards - UHC notices Home Assistant arriving and re-sends everything within a few seconds." }
                                    p { class: "mt-2", "Each zone becomes a media player you can play, pause, and set the volume on. Each hardware controller becomes its own device." }
                                    p { class: "mt-2", "Advanced: the discovery prefix below has to match the one Home Assistant's MQTT integration uses. Leave it at \"homeassistant\" unless you changed it there." }
                                }
                            }
                        }
                        p { class: "text-muted text-sm mt-1",
                            if is_addon {
                                // #613: MQTT is no longer the way in here.
                                "Optional. The integration above already puts your zones in Home Assistant; this publishes them over MQTT as well, for setups that want it."
                            } else {
                                "Your zones and controllers show up in Home Assistant as entities. Point Home Assistant's MQTT integration at the same broker and they appear on their own."
                            }
                        }
                    }
                    div { class: "card p-5 sm:p-6",
                        if let Some(status) = mqtt_status.read().clone().flatten() {
                            div { class: "text-sm", id: "mqtt-connection-status",
                                if status.is_environment_managed() {
                                    // The add-on already did this. Saying so
                                    // is what keeps the form below from
                                    // reading as an unfinished setup step.
                                    p { class: "font-medium mb-1", "Set up by the Home Assistant add-on" }
                                }
                                // One line for what is actually happening,
                                // driven by real broker connectivity rather
                                // than by "the task exists" (#607). Only the
                                // first branch is success; a broker that
                                // never answers now has to say so.
                                if status.should_warn_home_assistant_missing() {
                                    // The failure #610 is about: our own half
                                    // is flawless, and the user still has no
                                    // entities. The click path is the whole
                                    // fix, so it stays on screen rather than
                                    // behind the ⓘ - only the reassurance
                                    // moves in there.
                                    //
                                    // #613 added the gate: only warn someone
                                    // who chose to publish. The add-on used
                                    // to switch MQTT on by itself, and this
                                    // warning then blamed the user for not
                                    // finishing a setup they never started.
                                    p { id: "mqtt-ha-missing", class: "text-yellow-500 font-medium",
                                        "Your zones are being published, but Home Assistant isn't set up to receive them"
                                    }
                                    p { class: "mt-1 text-secondary",
                                        "In Home Assistant, go to Settings → Devices & services → Add integration → MQTT. Your zones then appear on their own."
                                    }
                                } else if status.home_assistant_missing() {
                                    // Same fact, nobody asked for it. State
                                    // it plainly and point at the thing that
                                    // does work, rather than raising an alarm
                                    // about a setting the add-on chose.
                                    p { id: "mqtt-ha-missing-quiet", class: "text-secondary",
                                        "Publishing to your broker. Home Assistant's MQTT integration isn't set up, so nothing is reading it — which is fine if you are using the integration above instead."
                                    }
                                } else if status.home_assistant_is_consuming() {
                                    p { id: "mqtt-ha-consuming", class: "status-ok",
                                        "Publishing your zones — Home Assistant is receiving them"
                                    }
                                } else if status.is_connected() {
                                    p { class: "status-ok", "Publishing your zones to Home Assistant" }
                                } else if let Some(problem) = status.connection_problem() {
                                    p { class: "status-err font-medium",
                                        "Can't reach your broker at "
                                        "{status.broker_address().unwrap_or_default()}"
                                    }
                                    p { class: "mt-1 text-secondary", "{problem}" }
                                    p { class: "mt-1 text-secondary", "Nothing is reaching Home Assistant until this is fixed. UHC keeps trying, so correcting the details below is enough — no restart needed." }
                                } else if status.running {
                                    p { class: "text-yellow-500", "Connecting to your broker…" }
                                } else if status.configured {
                                    p { class: "text-yellow-500", "Configured, not currently connected" }
                                } else {
                                    // The failure this whole section existed
                                    // to explain: unconfigured used to read
                                    // "Setup required" and leave the user to
                                    // work out what they were missing out on.
                                    p { class: "font-medium", "No broker yet — nothing is being published" }
                                    p { class: "mt-1 text-secondary", "Add your broker below and your zones and controllers show up in Home Assistant as entities." }
                                }
                                // We are publishing and genuinely cannot tell
                                // whether anyone reads it - a UHC that is not
                                // an add-on has no Supervisor to ask (#610).
                                // Muted and factual: "we did not check" must
                                // never be dressed up as "you did not do it".
                                if status.home_assistant_undetermined() {
                                    p { id: "mqtt-ha-unknown", class: "mt-1 text-xs text-muted",
                                        "These only become entities once Home Assistant's own MQTT integration is added (Settings → Devices & services → Add integration → MQTT). UHC can't check that from here."
                                    }
                                }
                                // The address is already in the error line
                                // above when there is one; repeating it there
                                // would just pad the failure state out.
                                if status.connection_problem().is_none() {
                                    if let Some(address) = status.broker_address() {
                                        p { class: "mt-1 text-secondary", "Current broker: {address}" }
                                    }
                                }
                            }
                        }
                        if mqtt_env_managed && !mqtt_show_manual_form {
                            button {
                                id: "mqtt-use-own-broker",
                                r#type: "button",
                                class: "btn btn-outline mt-4 min-h-11",
                                onclick: move |_| mqtt_manual_open.set(true),
                                "Use a different broker"
                            }
                            p { class: "mt-2 text-xs text-muted", "Broker settings you save here replace the add-on's and are kept across restarts." }
                        }
                        div { class: "mt-4 grid gap-4 sm:grid-cols-2",
                            hidden: !mqtt_show_manual_form,
                            div {
                                label { class: "block text-sm font-medium", r#for: "mqtt-host", "Broker host" }
                                input { id: "mqtt-host", class: "input mt-1 min-h-11 w-full", value: mqtt_host(), autocomplete: "url", placeholder: "homeassistant.local", oninput: move |event| mqtt_host.set(event.value()) }
                            }
                            div {
                                label { class: "block text-sm font-medium", r#for: "mqtt-port", "Port" }
                                input { id: "mqtt-port", class: "input mt-1 min-h-11 w-full", r#type: "number", value: mqtt_port(), placeholder: "1883", oninput: move |event| mqtt_port.set(event.value()) }
                            }
                            div {
                                label { class: "block text-sm font-medium", r#for: "mqtt-username", "Username (optional)" }
                                input { id: "mqtt-username", class: "input mt-1 min-h-11 w-full", value: mqtt_username(), autocomplete: "username", oninput: move |event| mqtt_username.set(event.value()) }
                            }
                            div {
                                label { class: "block text-sm font-medium", r#for: "mqtt-password", "Password (optional)" }
                                input { id: "mqtt-password", class: "input mt-1 min-h-11 w-full", r#type: "password", value: mqtt_password(), autocomplete: "new-password", placeholder: "Leave blank to keep the saved password", oninput: move |event| mqtt_password.set(event.value()) }
                            }
                            div {
                                label { class: "block text-sm font-medium", r#for: "mqtt-base-topic", "Base topic" }
                                input { id: "mqtt-base-topic", class: "input mt-1 min-h-11 w-full", value: mqtt_base_topic(), oninput: move |event| mqtt_base_topic.set(event.value()) }
                            }
                            div {
                                label { class: "block text-sm font-medium", r#for: "mqtt-discovery-prefix", "Discovery prefix" }
                                input { id: "mqtt-discovery-prefix", class: "input mt-1 min-h-11 w-full", value: mqtt_discovery_prefix(), oninput: move |event| mqtt_discovery_prefix.set(event.value()) }
                            }
                        }
                        label { class: "mt-4 flex items-center gap-2 text-sm",
                            hidden: !mqtt_show_manual_form,
                            input { r#type: "checkbox", checked: mqtt_tls(), onchange: move |event| mqtt_tls.set(event.checked()) }
                            "Use TLS"
                        }
                        // Non-blocking: these combinations are nearly always
                        // a mistake, but Save still does what it is told.
                        div { id: "mqtt-port-warnings", hidden: !mqtt_show_manual_form, role: "status",
                            for warning in mqtt_port_warnings(&mqtt_port(), mqtt_tls()) {
                                p { class: "mt-2 text-sm text-yellow-500", "⚠ {warning}" }
                            }
                        }
                        button { id: "mqtt-save-settings", r#type: "button", class: "btn btn-primary mt-5 min-h-11", hidden: !mqtt_show_manual_form, disabled: mqtt_action() == ProviderActionState::Loading, aria_busy: mqtt_action() == ProviderActionState::Loading, onclick: save_mqtt,
                            if mqtt_action() == ProviderActionState::Loading { "Saving…" } else { "Save and connect" }
                        }
                        p { class: "mt-2 text-xs text-muted", hidden: !mqtt_show_manual_form, "The broker password is encrypted and never sent back to this page." }
                        p { class: "mt-2 text-sm status-err", hidden: mqtt_error().is_none(), role: "alert", "{mqtt_error().unwrap_or_default()}" }
                    }
                }
            }

            // Zone management: name, visibility, and order.
            section { class: "mb-8", aria_labelledby: "zones-heading",
                div { class: "mb-4",
                    h2 { id: "zones-heading", class: "text-xl font-semibold", "Zone list" }
                    p { class: "text-muted text-sm",
                        "Name your zones, choose which ones appear, and set their order. Drag a row to move it, or use the arrows. Applies everywhere — this app, knobs, and connected assistants."
                    }
                }

                // Placed above the table, not below it. This is the sentence that defuses the
                // "am I deleting my speaker?" moment, so it has to arrive before the checkbox
                // rather than several screens below it on a long list. It also sits outside the
                // loaded-and-non-empty branch, so it is present in every state.
                p { class: "text-muted text-sm mb-4",
                    "Hiding only removes a zone from lists. Nothing is deleted, a knob already pointing at it keeps working, and an assistant asked for it by name still finds it. A hidden zone keeps its place in the order, so showing it again puts it back where you left it."
                }

                if let Some(message) = zone_error() {
                    ErrorAlert {
                        message,
                        on_dismiss: move |_| zone_error.set(None),
                    }
                }

                // Announcements for assistive tech. Visually hidden: sighted users see the row
                // move, which this exists to substitute for.
                div {
                    class: "sr-only",
                    role: "status",
                    aria_live: "polite",
                    aria_atomic: "true",
                    "{zone_status}"
                }

                div { class: "card overflow-x-auto p-4 sm:p-6",
                    match managed_zones.read().as_ref() {
                        None => rsx! {
                            p { class: "text-muted py-2", role: "status", aria_live: "polite", "Loading zones…" }
                        },
                        Some(None) => rsx! {
                            div { role: "alert",
                                p { class: "status-err py-2 mb-3", "Could not load the zone list." }
                                button {
                                    r#type: "button",
                                    class: "btn btn-outline btn-sm",
                                    onclick: move |_| managed_zones.restart(),
                                    "Try again"
                                }
                            }
                        },
                        Some(Some(response)) if response.zones.is_empty() => rsx! {
                            p { class: "text-muted py-2",
                                "No zones discovered yet. Check that an adapter is enabled above and connected."
                            }
                        },
                        Some(Some(response)) => {
                            let zones = response.zones.clone();
                            let revision = zone_revision();
                            // Positions count visible zones only, because that is the order every
                            // other surface shows. Numbering hidden zones would promise an order
                            // that nothing displays.
                            let visible_total = zones.iter().filter(|z| !z.hidden).count();
                            let mut visible_position = 0usize;
                            let mut rows = Vec::with_capacity(zones.len());
                            for zone in zones {
                                let position = if zone.hidden {
                                    None
                                } else {
                                    visible_position += 1;
                                    Some(visible_position)
                                };
                                rows.push((zone, position));
                            }
                            let first_visible = rows.iter().position(|(z, _)| !z.hidden);
                            let last_visible = rows.iter().rposition(|(z, _)| !z.hidden);
                            // A drop knows only the dragged zone's id, so the row it belongs to has
                            // to be recoverable by id from inside the drop handler.
                            let drop_lookup: std::rc::Rc<std::collections::HashMap<String, ManagedZone>> =
                                std::rc::Rc::new(
                                    rows.iter()
                                        .map(|(z, _)| (z.zone_id.clone(), z.clone()))
                                        .collect(),
                                );

                            rsx! {
                                table { class: "w-full", id: "zones-table",
                                    thead {
                                        tr { class: "border-b border-default",
                                            // Handle column. Hidden below `sm` because HTML5 drag
                                            // events never fire on touch -- a grip a phone cannot
                                            // use is a false affordance, and the arrows are the
                                            // real control there.
                                            th { class: "w-8 hidden sm:table-cell", span { class: "sr-only", "Drag to reorder" } }
                                            th { class: "text-left py-2 px-2 font-semibold w-12", "Show" }
                                            th { class: "text-left py-2 px-2 font-semibold", "Name" }
                                            th { class: "text-left py-2 px-2 font-semibold hidden sm:table-cell w-28", "Source" }
                                            th { class: "text-right py-2 px-2 font-semibold w-32", "Position" }
                                        }
                                    }
                                    tbody {
                                        for (index, (zone, position)) in rows.into_iter().enumerate() {
                                            tr {
                                                key: "{zone.zone_id}-{revision}",
                                                class: if drop_target() == Some(zone.zone_id.clone()) {
                                                    "zone-row zone-row-drop-target border-b border-default"
                                                } else if dragging() == Some(zone.zone_id.clone()) {
                                                    "zone-row zone-row-dragging border-b border-default"
                                                } else {
                                                    "zone-row border-b border-default"
                                                },
                                                ondragover: {
                                                    let zone_id = zone.zone_id.clone();
                                                    move |evt: DragEvent| {
                                                        // Without preventDefault the browser treats
                                                        // this as an invalid drop target and never
                                                        // fires ondrop.
                                                        evt.prevent_default();
                                                        if dragging().is_some() {
                                                            drop_target.set(Some(zone_id.clone()));
                                                        }
                                                    }
                                                },
                                                ondrop: {
                                                    let target = zone.clone();
                                                    let rows_for_drop = drop_lookup.clone();
                                                    move |evt: DragEvent| {
                                                        evt.prevent_default();
                                                        if let Some(dragged_id) = dragging() {
                                                            if let Some(dragged) = rows_for_drop.get(&dragged_id) {
                                                                drop_zone_onto(dragged.clone(), target.clone());
                                                            }
                                                        }
                                                        dragging.set(None);
                                                        drop_target.set(None);
                                                    }
                                                },
                                                ondragend: move |_| {
                                                    dragging.set(None);
                                                    drop_target.set(None);
                                                },
                                                // The drag handle. `draggable` lives here rather
                                                // than on the row so that selecting text in the
                                                // name field does not start a drag -- the row is
                                                // still the drop target, just not the drag source.
                                                td {
                                                    class: "zone-handle-cell hidden sm:table-cell align-middle",
                                                    draggable: "true",
                                                    ondragstart: {
                                                        let zone_id = zone.zone_id.clone();
                                                        move |_| dragging.set(Some(zone_id.clone()))
                                                    },
                                                    // aria-hidden: dragging has no keyboard
                                                    // equivalent, so the arrows carry the
                                                    // accessible path and this must not add a
                                                    // stop in the tab order that does nothing.
                                                    svg {
                                                        class: "w-4 h-4 text-muted mx-auto",
                                                        fill: "currentColor",
                                                        view_box: "0 0 24 24",
                                                        "aria-hidden": "true",
                                                        circle { cx: "9", cy: "6", r: "1.5" }
                                                        circle { cx: "15", cy: "6", r: "1.5" }
                                                        circle { cx: "9", cy: "12", r: "1.5" }
                                                        circle { cx: "15", cy: "12", r: "1.5" }
                                                        circle { cx: "9", cy: "18", r: "1.5" }
                                                        circle { cx: "15", cy: "18", r: "1.5" }
                                                    }
                                                }
                                                td { class: "py-2 px-2 align-top",
                                                    label { class: "inline-flex min-h-11 min-w-11 items-center justify-center -my-2 -mx-2",
                                                        input {
                                                            r#type: "checkbox",
                                                            class: "checkbox",
                                                            aria_label: "Show {zone.qualified_label()}",
                                                            checked: !zone.hidden,
                                                            onchange: {
                                                                let zone = zone.clone();
                                                                move |_| set_zone_hidden(zone.clone())
                                                            }
                                                        }
                                                    }
                                                }
                                                td { class: "py-2 px-2 align-top",
                                                    input {
                                                        r#type: "text",
                                                        class: if zone.hidden { "input w-full text-muted" } else { "input w-full" },
                                                        // The draft while the user is typing,
                                                        // otherwise the server's name. A controlled
                                                        // input needs somewhere to put keystrokes
                                                        // or the next render throws them away.
                                                        value: "{name_drafts().get(&zone.zone_id).cloned().unwrap_or_else(|| zone.zone_name.clone())}",
                                                        maxlength: "60",
                                                        aria_label: "Name for {zone.qualified_label()}",
                                                        oninput: {
                                                            let zone_id = zone.zone_id.clone();
                                                            move |evt: FormEvent| {
                                                                name_drafts.write().insert(zone_id.clone(), evt.value());
                                                            }
                                                        },
                                                        // Commits on blur and on Enter rather than
                                                        // per keystroke: each save is a disk write
                                                        // plus a full list refetch, and refetching
                                                        // mid-word would fight the cursor.
                                                        onchange: {
                                                            let zone = zone.clone();
                                                            move |evt: FormEvent| rename_zone(zone.clone(), evt.value())
                                                        }
                                                    }
                                                    // Source lives here below `sm`, where the
                                                    // column is hidden to buy back width for the
                                                    // name field on a phone.
                                                    div { class: "text-muted text-xs mt-1 sm:hidden", "{source_label(&zone.source)}" }
                                                    if zone.renamed {
                                                        div { class: "text-muted text-xs mt-1",
                                                            "{zone.provider_name} · "
                                                            button {
                                                                r#type: "button",
                                                                class: "underline",
                                                                onclick: {
                                                                    let zone = zone.clone();
                                                                    move |_| rename_zone(zone.clone(), String::new())
                                                                },
                                                                "reset"
                                                            }
                                                        }
                                                    }
                                                }
                                                td { class: "py-2 px-2 align-top text-muted hidden sm:table-cell", "{source_label(&zone.source)}" }
                                                td { class: "py-2 px-2 align-top",
                                                    div { class: "flex items-center justify-end gap-2",
                                                        span { class: "text-muted text-sm tabular-nums",
                                                            if let Some(position) = position {
                                                                "{position} of {visible_total}"
                                                            } else {
                                                                "Hidden"
                                                            }
                                                        }
                                                        {
                                                            let at_top = Some(index) == first_visible;
                                                            let at_bottom = Some(index) == last_visible;
                                                            let up_zone = zone.clone();
                                                            let down_zone = zone.clone();
                                                            rsx! {
                                                                // `aria-disabled`, not `disabled`:
                                                                // a disabled control cannot hold
                                                                // focus, so moving a zone to first
                                                                // would disable the very button
                                                                // that was just pressed and drop
                                                                // focus to <body>. These stay
                                                                // focusable and announce "already
                                                                // first" instead.
                                                                button {
                                                                    r#type: "button",
                                                                    class: if at_top { "btn btn-outline btn-sm opacity-45" } else { "btn btn-outline btn-sm" },
                                                                    aria_disabled: if at_top { "true" } else { "false" },
                                                                    aria_label: "Move {zone.qualified_label()} up",
                                                                    onclick: move |_| move_zone(up_zone.clone(), MoveDirection::Up, at_top),
                                                                    svg {
                                                                        class: "w-4 h-4",
                                                                        fill: "none",
                                                                        view_box: "0 0 24 24",
                                                                        stroke: "currentColor",
                                                                        "stroke-width": "2",
                                                                        "aria-hidden": "true",
                                                                        path { "stroke-linecap": "round", "stroke-linejoin": "round", d: "M5 15l7-7 7 7" }
                                                                    }
                                                                }
                                                                button {
                                                                    r#type: "button",
                                                                    class: if at_bottom { "btn btn-outline btn-sm opacity-45" } else { "btn btn-outline btn-sm" },
                                                                    aria_disabled: if at_bottom { "true" } else { "false" },
                                                                    aria_label: "Move {zone.qualified_label()} down",
                                                                    onclick: move |_| move_zone(down_zone.clone(), MoveDirection::Down, at_bottom),
                                                                    svg {
                                                                        class: "w-4 h-4",
                                                                        fill: "none",
                                                                        view_box: "0 0 24 24",
                                                                        stroke: "currentColor",
                                                                        "stroke-width": "2",
                                                                        "aria-hidden": "true",
                                                                        path { "stroke-linecap": "round", "stroke-linejoin": "round", d: "M19 9l-7 7-7-7" }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // MCP discovery and agent onboarding
            section { class: "mb-8", aria_labelledby: "mcp-server-heading",
                div { class: "card overflow-hidden",
                    div { class: "px-5 py-5 sm:px-6 sm:py-6 border-b border-default flex flex-col gap-4 sm:flex-row sm:items-start sm:justify-between",
                        div { class: "max-w-3xl",
                            h2 {
                                id: "mcp-server-heading",
                                class: "text-xl font-semibold",
                                "You have an MCP server"
                            }
                            p { class: "mt-2 text-secondary max-w-2xl",
                                "MCP (Model Context Protocol) is how compatible AI agents connect to your hi-fi tools. It is already running with Unified Hi-Fi Control—there is nothing else to install."
                            }
                        }
                        span { class: "badge badge-secondary gap-2 self-start shrink-0",
                            span {
                                class: "block size-2 rounded-full bg-emerald-500",
                                aria_hidden: "true"
                            }
                            "Available now"
                        }
                    }

                    div { class: "grid lg:grid-cols-[minmax(0,0.8fr)_minmax(0,1.2fr)]",
                        div { class: "min-w-0 px-5 py-5 sm:px-6 sm:py-6 lg:border-r border-default",
                            h3 { class: "font-semibold", "Your MCP address" }
                            p { class: "mt-2 text-sm text-secondary max-w-prose",
                                "Agents on your network can reach this address."
                            }
                            div { class: "mt-4",
                                p { class: "text-xs font-medium text-muted", "MCP URL" }
                                div { class: "mt-2 flex flex-col gap-2 sm:flex-row sm:items-stretch",
                                    code {
                                        class: "block min-w-0 flex-1 overflow-x-auto rounded-md bg-hover px-3 py-3 text-sm select-all",
                                        "{mcp_endpoint.url}"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "btn btn-outline btn-sm shrink-0",
                                        aria_label: "Copy MCP URL",
                                        onclick: {
                                            let url = mcp_endpoint.url.clone();
                                            move |_| {
                                                let value = url.clone();
                                                copy_to_clipboard(value, url_copy_state);
                                            }
                                        },
                                        span { aria_live: "polite", "{url_copy_state().label(\"Copy URL\")}" }
                                    }
                                }
                            }
                            p { class: "mt-4 text-xs text-muted max-w-prose",
                                "Keep Unified Hi-Fi Control running, and only connect agents you trust. Connected agents can control playback on your system."
                            }
                        }

                        div { class: "min-w-0 px-5 py-5 sm:px-6 sm:py-6 bg-[var(--surface-base)]",
                            h3 { class: "font-semibold", "Ask your agent to connect" }
                            p { class: "mt-2 text-sm text-secondary max-w-prose",
                                "Copy this JSON, paste it into your agent, and say:"
                            }
                            p { class: "mt-2 text-sm font-medium text-primary max-w-prose",
                                "“Set up this MCP server for me, then confirm it works by listing my hi-fi zones.”"
                            }
                            div { class: "mt-4 w-full min-w-0 overflow-hidden rounded-md bg-hover",
                                div { class: "flex min-h-11 items-center justify-between gap-3 border-b border-default px-3 py-2",
                                    span { class: "text-xs font-medium text-muted", "Agent configuration" }
                                    button {
                                        r#type: "button",
                                        class: "btn btn-outline btn-sm shrink-0",
                                        aria_label: "Copy agent configuration JSON",
                                        onclick: {
                                            let config = agent_config.clone();
                                            move |_| {
                                                let value = config.clone();
                                                copy_to_clipboard(value, config_copy_state);
                                            }
                                        },
                                        span { aria_live: "polite", "{config_copy_state().label(\"Copy JSON\")}" }
                                    }
                                }
                                pre {
                                    class: "w-full min-w-0 overflow-x-auto p-4 text-xs leading-relaxed text-primary",
                                    aria_label: "MCP server configuration",
                                    code { "{agent_config}" }
                                }
                            }
                            p { class: "mt-4 text-sm text-secondary max-w-prose",
                                "Your agent can usually update its own MCP settings. Restart or reload it only if the new hi-fi tools do not appear."
                            }
                            p { class: "mt-3 text-xs text-muted max-w-prose",
                                "If your agent asks for a URL or uses another configuration format, give it the MCP URL shown here."
                            }
                        }
                    }
                }
            }

            // Theme Settings section
            section { class: "mb-8",
                div { class: "mb-4",
                    h2 { class: "text-xl font-semibold", "Appearance" }
                    p { class: "text-muted text-sm", "Choose your preferred color theme" }
                }

                div { class: "card p-6",
                    div { class: "grid grid-cols-2 sm:grid-cols-4 gap-4",
                        for theme in [Theme::System, Theme::Light, Theme::Dark, Theme::Oled] {
                            button {
                                class: if theme_ctx.get() == theme { "btn-primary py-3" } else { "btn-outline py-3" },
                                onclick: move |_| theme_ctx.set(theme),
                                "{theme.label()}"
                            }
                        }
                    }
                    p { class: "mt-4 text-sm text-muted",
                        match theme_ctx.get() {
                            Theme::System => "Using your system's color scheme preference.",
                            Theme::Light => "Light theme for bright environments.",
                            Theme::Dark => "The HiPhi look: navy surfaces, cyan accent. Default theme.",
                            Theme::Oled => "Pure black theme for AMOLED displays.",
                        }
                    }
                }
            }

        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        apple_music_live_companion_count, apple_music_status_state, AppleMusicStatusState,
    };
    use super::{query_param, spotify_callback_feedback, spotify_oauth_error_message};
    use super::{settings_with_toggle, settings_write_error, AdapterToggle, SettingsToggle};
    use crate::app::api::{
        AdapterSettings, AppSettings, AppleBridgeCompanionStatus, AppleBridgeStatus,
    };

    #[cfg(feature = "server")]
    mod hiphi {
        use super::super::HiphiCloudPairing;
        use crate::app::api::HiphiPairingStatus;
        use crate::app::cloud_connection::{use_cloud_connection, use_cloud_connection_provider};
        use dioxus::prelude::*;

        fn preview(status: HiphiPairingStatus) -> Element {
            use_cloud_connection_provider();
            use_cloud_connection().last_confirmed.set(Some(status));
            rsx! { HiphiCloudPairing {} }
        }

        fn render(state: &str, id: Option<&str>) -> String {
            let mut dom = VirtualDom::new_with_props(
                preview,
                HiphiPairingStatus {
                    paired: state != "unconfigured",
                    connector_state: state.into(),
                    installation_id: id.map(str::to_owned),
                    ..Default::default()
                },
            );
            dom.rebuild_in_place();
            dioxus::ssr::render(&dom)
        }

        #[test]
        fn paired_installations_can_reset_locally_even_when_cloud_is_unreachable() {
            for state in ["offline", "online", "revoked", "pairing_rejected"] {
                let html = render(state, Some("example-installation"));
                assert!(html.contains("Reset Cloud pairing"), "{state}: {html}");
                assert!(html.contains("Cloud account") && html.contains("players"));
                assert!(!html.contains("Prepare installation identity"));
                if matches!(state, "revoked" | "pairing_rejected") {
                    assert!(!html.contains("This UHC installation is paired."));
                }
            }
            for missing_id in [None, Some(" ")] {
                assert!(!render("offline", missing_id).contains("Reset Cloud pairing"));
            }
        }

        #[test]
        fn unpaired_installation_starts_with_a_fresh_enrollment() {
            let html = render("unconfigured", None);
            assert!(html.contains("Prepare installation identity"));
            assert!(!html.contains("Reset Cloud pairing"));
            assert!(!html.contains("One-time pairing secret"));
            assert!(!html.contains("This UHC installation is paired."));
        }
    }

    fn settings_fixture() -> AppSettings {
        AppSettings {
            adapters: AdapterSettings {
                roon: true,
                lms: false,
                openhome: false,
                upnp: true,
                hqplayer: false,
                spotify: false,
                applemusic: true,
                musicassistant: false,
                devices: false,
                mqtt: false,
            },
            hide_knobs_page: false,
            hide_hqp_page: true,
            hide_lms_page: true,
            capabilities: Default::default(),
        }
    }

    mod mqtt_form {
        use super::super::{
            mqtt_port_warnings, mqtt_status_settled, MQTT_HA_WEB_PORT_WARNING,
            MQTT_TLS_ON_PLAIN_PORT_WARNING,
        };
        use crate::app::api::MqttStatusResponse;

        #[test]
        fn home_assistants_web_port_is_flagged() {
            assert_eq!(
                mqtt_port_warnings("8123", false),
                vec![MQTT_HA_WEB_PORT_WARNING]
            );
            assert_eq!(
                mqtt_port_warnings(" 8123 ", true),
                vec![MQTT_HA_WEB_PORT_WARNING]
            );
        }

        #[test]
        fn tls_on_the_plain_mqtt_port_is_flagged() {
            assert_eq!(
                mqtt_port_warnings("1883", true),
                vec![MQTT_TLS_ON_PLAIN_PORT_WARNING]
            );
        }

        #[test]
        fn ordinary_combinations_are_left_alone() {
            assert!(mqtt_port_warnings("1883", false).is_empty());
            assert!(mqtt_port_warnings("8883", true).is_empty());
            assert!(mqtt_port_warnings("8883", false).is_empty());
            // Blank means the default for the TLS choice, which is right.
            assert!(mqtt_port_warnings("", true).is_empty());
            assert!(mqtt_port_warnings("", false).is_empty());
            assert!(mqtt_port_warnings("not a port", true).is_empty());
        }

        fn status(connection: &str, last_error: Option<&str>) -> MqttStatusResponse {
            MqttStatusResponse {
                configured: true,
                enabled: true,
                running: connection != "disconnected",
                connection: connection.to_string(),
                last_error: last_error.map(str::to_string),
                ..MqttStatusResponse::default()
            }
        }

        #[test]
        fn a_post_save_poll_stops_on_a_verdict() {
            assert!(mqtt_status_settled(&status("connected", None)));
            assert!(mqtt_status_settled(&status(
                "connecting",
                Some("I/O: Connection refused (os error 61)")
            )));
        }

        #[test]
        fn a_post_save_poll_keeps_going_without_one() {
            assert!(!mqtt_status_settled(&status("connecting", None)));
            // The old task is being swapped out: no task, no verdict yet.
            assert!(!mqtt_status_settled(&status("disconnected", None)));
        }
    }

    #[test]
    fn settings_write_requires_an_explicit_success_acknowledgement() {
        assert_eq!(settings_write_error(&serde_json::json!({"ok": true})), None);
        assert_eq!(
            settings_write_error(
                &serde_json::json!({"ok": false, "error": "Apple Music could not start"})
            ),
            Some("Apple Music could not start".to_string())
        );
        assert!(settings_write_error(&serde_json::json!({})).is_some());
    }

    #[test]
    fn provider_toggle_changes_only_the_requested_provider() {
        let updated = settings_with_toggle(
            settings_fixture(),
            SettingsToggle::Adapter(AdapterToggle::AppleMusic, false),
        );

        assert!(!updated.adapters.applemusic);
        assert!(updated.adapters.roon);
        assert!(updated.adapters.upnp);
        assert!(!updated.adapters.spotify);
    }

    #[test]
    fn switches_never_replay_roon_commands_or_change_unrelated_permissions() {
        let mut settings = settings_fixture();
        settings.capabilities = serde_json::from_value(serde_json::json!({
            "roon_native_writes": true,
            "roon_direct": true,
            "roon_history_profile_id": "1122",
            "mcp_admin": true,
            "roon_connection": {"action": "use_while_waiting", "session_id": "stale"}
        }))
        .unwrap();

        for (toggle, expected) in [
            (SettingsToggle::HideKnobs(false), serde_json::json!({})),
            (
                SettingsToggle::RoonHistory(String::new()),
                serde_json::json!({"roon_history_profile_id": ""}),
            ),
            (
                SettingsToggle::McpAdmin(false),
                serde_json::json!({"mcp_admin": false}),
            ),
            (
                SettingsToggle::RoonDirect(false),
                serde_json::json!({"roon_direct": false}),
            ),
            (
                SettingsToggle::RoonNativeWrites(false),
                serde_json::json!({"roon_native_writes": false}),
            ),
        ] {
            let updated = settings_with_toggle(settings.clone(), toggle);
            assert_eq!(
                serde_json::to_value(updated).unwrap()["capabilities"],
                expected
            );
        }
    }

    #[test]
    fn roon_action_is_bound_to_the_displayed_registration_and_never_posts_settings() {
        let mut status: super::RoonStatus = serde_json::from_value(serde_json::json!({
            "connected": false,
            "direct": {"state": "available", "server": "Studio", "session_id": "first",
                       "temporary": false, "writes_enabled": false}
        }))
        .unwrap();
        let action = super::roon_action(&status).unwrap();
        status.connected = true;
        assert!(super::roon_action(&status).is_none());
        status.direct.as_mut().unwrap().session_id = Some("second".into());
        status.direct.as_mut().unwrap().state = "stopped".into();
        assert_eq!(super::roon_action(&status).unwrap().command.action, "start");
        assert_eq!(
            super::roon_command_request(&action.command),
            serde_json::json!({"capabilities": {"roon_connection": {
                "action": "use_while_waiting", "session_id": "first"
            }}})
        );
    }

    #[test]
    fn roon_actions_require_a_known_active_or_eligible_session() {
        let mut status: super::RoonStatus = serde_json::from_value(serde_json::json!({
            "connected": false,
            "direct": {"state": "ready", "temporary": true, "writes_enabled": false}
        }))
        .unwrap();
        assert!(super::roon_action(&status).is_none());
        status.direct.as_mut().unwrap().session_id = Some("pending".into());
        for state in ["connecting", "ready", "unavailable"] {
            status.direct.as_mut().unwrap().state = state.into();
            assert_eq!(super::roon_action(&status).unwrap().command.action, "stop");
        }
        status.direct.as_mut().unwrap().temporary = false;
        for state in ["disabled", "waiting", "unsupported", "unknown", "stopped"] {
            status.direct.as_mut().unwrap().state = state.into();
            assert!(super::roon_action(&status).is_none());
        }
    }

    #[test]
    fn hqplayer_toggle_keeps_its_derived_page_visibility_in_sync() {
        let updated = settings_with_toggle(
            settings_fixture(),
            SettingsToggle::Adapter(AdapterToggle::HqPlayer, true),
        );

        assert!(updated.adapters.hqplayer);
        assert!(!updated.hide_hqp_page);
    }

    #[test]
    fn apple_music_status_projection_distinguishes_unpaired_from_saved_pairing() {
        let unpaired = AppleBridgeStatus::default();
        assert_eq!(
            apple_music_status_state(Some(&unpaired)),
            AppleMusicStatusState::Unpaired
        );

        let paired_waiting = AppleBridgeStatus {
            paired: true,
            ..AppleBridgeStatus::default()
        };
        assert_eq!(
            apple_music_status_state(Some(&paired_waiting)),
            AppleMusicStatusState::PairedWaiting
        );
    }

    #[test]
    fn apple_music_status_projection_uses_live_companion_state_not_snapshot_presence() {
        let waiting = AppleBridgeStatus {
            paired: true,
            companions: vec![AppleBridgeCompanionStatus {
                bridge_id: "mac".to_string(),
                paired: true,
                live: false,
                has_snapshot: true,
                ..AppleBridgeCompanionStatus::default()
            }],
            ..AppleBridgeStatus::default()
        };
        assert_eq!(
            apple_music_status_state(Some(&waiting)),
            AppleMusicStatusState::PairedWaiting
        );
        assert_eq!(apple_music_live_companion_count(Some(&waiting)), 0);

        let live = AppleBridgeStatus {
            paired: true,
            live: true,
            companions: vec![AppleBridgeCompanionStatus {
                bridge_id: "mac".to_string(),
                paired: true,
                live: true,
                ..AppleBridgeCompanionStatus::default()
            }],
            ..AppleBridgeStatus::default()
        };
        assert_eq!(
            apple_music_status_state(Some(&live)),
            AppleMusicStatusState::Live
        );
        assert_eq!(apple_music_live_companion_count(Some(&live)), 1);
    }

    #[test]
    fn query_param_extracts_and_decodes_value() {
        assert_eq!(
            query_param("?spotify=error&reason=expired_state", "reason"),
            Some("expired_state".to_string())
        );
        assert_eq!(
            query_param("?spotify=error&reason=token_exchange%5Ffailed", "reason"),
            Some("token_exchange_failed".to_string())
        );
        assert_eq!(query_param("?spotify=connected", "reason"), None);
        assert_eq!(query_param("", "reason"), None);
    }

    #[test]
    fn callback_feedback_reports_success_without_error_styling() {
        let feedback = spotify_callback_feedback("?spotify=connected").unwrap();
        assert!(!feedback.is_error);
        assert!(feedback.message.contains("connected"));

        let legacy = spotify_callback_feedback("?oauth=success").unwrap();
        assert!(!legacy.is_error);
    }

    #[test]
    fn callback_feedback_is_none_without_a_recognized_marker() {
        assert!(spotify_callback_feedback("?tab=devices").is_none());
        assert!(spotify_callback_feedback("").is_none());
    }

    #[test]
    fn callback_feedback_reports_errors_with_a_per_reason_actionable_message() {
        let expired = spotify_callback_feedback("?spotify=error&reason=expired_state").unwrap();
        assert!(expired.is_error);
        assert!(expired.message.contains("expired"));

        let mismatch =
            spotify_callback_feedback("?spotify=error&reason=token_exchange_failed").unwrap();
        assert!(mismatch.is_error);
        assert!(mismatch.message.contains("fixed HiPhi callback"));

        let unknown_reason = spotify_callback_feedback("?spotify=error&reason=made_up").unwrap();
        assert!(unknown_reason.is_error);
        assert!(unknown_reason.message.contains("Try Connect again"));

        let no_reason = spotify_callback_feedback("?spotify=error").unwrap();
        assert!(no_reason.is_error);
    }

    #[test]
    fn every_oauth_callback_error_code_has_a_distinct_actionable_message() {
        // Every `code` produced by `oauth_callback_json` in
        // `src/api/provider_auth.rs` must be handled explicitly here so a new
        // failure mode never silently falls back to the generic message.
        let codes = [
            "invalid_state",
            "expired_state",
            "provider_denied",
            "provider_oauth_error",
            "missing_authorization_code",
            "token_exchange_failed",
            "token_storage_failed",
            "oauth_not_configured",
            "invalid_client_configuration",
            "adapter_unavailable",
            "adapter_start_failed",
            "companion_required",
        ];
        let generic = spotify_oauth_error_message(Some("unmapped_code_xyz"));
        for code in codes {
            let message = spotify_oauth_error_message(Some(code));
            assert_ne!(
                message, generic,
                "code {code} should not fall back to the generic message"
            );
        }
    }
}
