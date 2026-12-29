//! Client-side API functions for fetching data.
//!
//! These functions use Dioxus server functions to fetch data
//! without causing SSR deadlocks.

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

// =============================================================================
// Status Types
// =============================================================================

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct AppStatus {
    pub version: String,
    #[serde(default)]
    pub git_sha: String,
    pub uptime_secs: u64,
    pub bus_subscribers: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct RoonStatus {
    /// The official extension, independent of a temporary direct session.
    pub connected: bool,
    pub core_name: Option<String>,
    pub core_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct: Option<RoonDirectStatus>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoonDirectStatus {
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    pub temporary: bool,
    pub writes_enabled: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct HqpStatus {
    pub connected: bool,
    pub host: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct LmsStatus {
    pub connected: bool,
    pub host: Option<String>,
    pub port: Option<u16>,
}

// =============================================================================
// Controller-auth types (#570)
//
// Client-side mirrors of `src/api/controller_auth.rs`'s wire types. That
// module gates provider/credential routes behind a one-time owner bootstrap
// token; these types and helpers let the Settings UI (and any other
// owner-gated call site) drive `GET /api/controller/status` and
// `POST /api/controller/bootstrap` without duplicating field names that
// could drift from the server shape.
// =============================================================================

/// The exact `error` text `src/api/controller_auth.rs::unauthorized()` uses
/// for a `controller_unauthorized` 401. A shared constant (referenced
/// directly from that server-side function) rather than two independently
/// typed literals, so detection here can never silently drift from the
/// message it is matching against.
pub const CONTROLLER_UNAUTHORIZED_MESSAGE: &str = "Controller authentication required";

/// True when a fetch helper's formatted `Err(String)` came from the
/// controller-auth 401 gate. `response_error` below already routes this case
/// into the bootstrap prompt as a side effect; callers that render their own
/// error text should pass their `Err` through
/// [`suppress_controller_unauthorized`] so the raw HTTP text is not also
/// shown next to the prompt.
pub fn is_controller_unauthorized_error(message: &str) -> bool {
    message.ends_with(CONTROLLER_UNAUTHORIZED_MESSAGE)
}

/// Drop a `controller_unauthorized` error (it already opened the bootstrap
/// prompt) and pass every other error through unchanged, for call sites that
/// display fetch errors directly.
pub fn suppress_controller_unauthorized(message: String) -> Option<String> {
    if is_controller_unauthorized_error(&message) {
        None
    } else {
        Some(message)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ControllerStatus {
    pub authenticated: bool,
    #[serde(default)]
    pub auth_required: bool,
    pub bootstrap_required: bool,
    #[serde(default)]
    pub expires_at: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ControllerBootstrapRequest {
    pub token: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct ControllerBootstrapResponse {
    pub authenticated: bool,
    pub csrf_token: String,
    pub expires_at: u64,
}

// =============================================================================
// HiPhi Cloud installation pairing
// =============================================================================

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct HiphiPrepareResponse {
    pub installation_public_key: String,
    pub installation_fingerprint: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct HiphiEnrollmentHandoff {
    pub enrollment_capability: String,
    pub installation_audience: String,
    pub expires_at: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct HiphiInitiateRequest {
    pub enrollment: HiphiEnrollmentHandoff,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct HiphiInitiateResponse {
    pub pairing_id: String,
    pub installation_id: String,
    pub pairing_secret: String,
    pub installation_fingerprint: String,
    pub expires_at_ms: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct HiphiCompleteRequest {
    pub account_id: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct HiphiCompleteResponse {
    pub paired: bool,
    pub installation_id: String,
    pub relay_endpoint: String,
    pub restart_required: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct HiphiPairingStatus {
    pub paired: bool,
    pub installation_id: Option<String>,
    pub connector_state: String,
    #[serde(default)]
    pub pause_reason: Option<String>,
    #[serde(default)]
    pub can_resume: bool,
}

impl HiphiPairingStatus {
    pub fn display_state(&self) -> &'static str {
        match self.connector_state.as_str() {
            "online" => "Connected to HiPhi Cloud",
            "connecting" => "Paired · connecting",
            "offline" => "Paired · offline",
            "paused" if self.pause_reason.as_deref() == Some("permissions_changed") => {
                "Remote control is disconnected"
            }
            "paused" if self.pause_reason.as_deref() == Some("cost_limit") => {
                "Cloud paused · cost protection"
            }
            "paused" => "Cloud paused · safety state needs attention",
            "revoked" => "Cloud access revoked",
            _ => "Not paired",
        }
    }
}

/// `GET /api/controller/status`.
pub async fn fetch_controller_status() -> Result<ControllerStatus, String> {
    fetch_json("/api/controller/status").await
}

/// `POST /api/controller/bootstrap`.
pub async fn bootstrap_controller(token: &str) -> Result<ControllerBootstrapResponse, String> {
    post_json(
        "/api/controller/bootstrap",
        &ControllerBootstrapRequest {
            token: token.to_string(),
        },
    )
    .await
}

// =============================================================================
// Settings Types
// =============================================================================

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct AdapterSettings {
    pub roon: bool,
    pub lms: bool,
    pub openhome: bool,
    pub upnp: bool,
    #[serde(default)]
    pub hqplayer: bool,
    #[serde(default)]
    pub spotify: bool,
    #[serde(default)]
    pub applemusic: bool,
    #[serde(default)]
    pub musicassistant: bool,
    /// Playback device control (#774, alpha).
    #[serde(default)]
    pub devices: bool,
    #[serde(default)]
    pub mqtt: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RoonConnectionCommand {
    pub action: String,
    pub session_id: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CapabilitySettings {
    /// Server MCP may manage switches only after a separate Settings opt-in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_admin: Option<bool>,
    /// Only an explicit choice overrides legacy server configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roon_direct: Option<bool>,
    /// Absent in a settings update means leave the owner's choice unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roon_native_writes: Option<bool>,
    /// Omit to preserve consent; an empty string explicitly stops importing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roon_history_profile_id: Option<String>,
    /// One request for the displayed registration, never a saved preference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roon_connection: Option<RoonConnectionCommand>,
}

impl CapabilitySettings {
    pub fn roon_history_profile(&self) -> Option<&str> {
        self.roon_history_profile_id
            .as_deref()
            .filter(|id| !id.is_empty())
    }

    pub fn roon_native_writes_enabled(&self) -> bool {
        self.roon_native_writes.unwrap_or(false)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct AppSettings {
    pub adapters: AdapterSettings,
    #[serde(default)]
    pub capabilities: CapabilitySettings,
    #[serde(default)]
    pub hide_knobs_page: bool,
    #[serde(default)]
    pub hide_hqp_page: bool,
    #[serde(default)]
    pub hide_lms_page: bool,
}

// =============================================================================
// Provider onboarding types
// =============================================================================

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ProviderOAuthStart {
    pub provider: String,
    pub authorization_url: String,
    pub state: String,
    pub expires_at: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ProviderAuthResponse {
    pub provider: String,
    pub authorized: bool,
    pub expires_at: Option<u64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct SpotifyConfigureRequest {
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct SpotifyConfigureResponse {
    pub provider: String,
    pub configured: bool,
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub redirect_uri: Option<String>,
    #[serde(default)]
    pub has_client_secret: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct MusicAssistantConfigureRequest {
    pub host: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    pub tls: bool,
    pub allow_insecure_http: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MusicAssistantEndpoint {
    pub host: String,
    pub port: u16,
    pub tls: bool,
    pub allow_insecure_http: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct MusicAssistantStatusResponse {
    pub provider: String,
    pub configured: bool,
    pub enabled: bool,
    pub running: bool,
    pub endpoint: Option<MusicAssistantEndpoint>,
    pub has_token: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct MqttConfigureRequest {
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default)]
    pub tls: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_topic: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery_prefix: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct MqttStatusResponse {
    pub configured: bool,
    pub enabled: bool,
    /// The publisher task exists. Not the same as reaching the broker
    /// (#607) - see [`MqttStatusResponse::is_connected`].
    pub running: bool,
    /// `"disconnected"`, `"connecting"`, or `"connected"` (#607). Defaults
    /// to empty against a server that predates the field, which
    /// [`MqttStatusResponse::is_connected`] treats as "not connected".
    #[serde(default)]
    pub connection: String,
    /// Raw reason the last connection attempt failed (#607). Rendered
    /// through [`MqttStatusResponse::connection_problem`] rather than shown
    /// verbatim.
    #[serde(default)]
    pub last_error: Option<String>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub tls: Option<bool>,
    pub base_topic: Option<String>,
    pub discovery_prefix: Option<String>,
    pub has_username: bool,
    pub has_password: bool,
    /// `"user"`, `"environment"`, or absent while unconfigured (#605).
    /// `"environment"` means the Home Assistant add-on supplied the broker
    /// from the Supervisor, so Settings shows it as managed rather than
    /// inviting the user to fill in details they never entered.
    #[serde(default)]
    pub source: Option<String>,
    /// Whether Home Assistant is actually reading what we publish (#610):
    /// `"consuming"`, `"not_configured"`, or `"unknown"`. Defaults to empty
    /// against a server that predates the field, which every helper below
    /// treats as "cannot tell" - the safe direction.
    #[serde(default)]
    pub home_assistant: String,
    /// Why we cannot tell, when we cannot (#610). Diagnostic, not copy.
    #[serde(default)]
    pub home_assistant_detail: Option<String>,
    /// Whether a person deliberately chose to publish over MQTT, rather than
    /// the Home Assistant add-on having switched it on for them (#613).
    ///
    /// Defaults to `false` against a server that predates the field, which
    /// is the quiet direction: an old server pairs with old behaviour, where
    /// the add-on auto-enabled MQTT, and that is precisely the case that
    /// should not produce a warning.
    #[serde(default)]
    pub user_opted_in: bool,
}

/// Where UHC's own Home Assistant integration stands (#613), from
/// `GET /api/home-assistant/integration`.
///
/// Every field is inert outside the Home Assistant add-on, so a standalone
/// install renders none of this rather than instructions that make no sense
/// there.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct HomeAssistantIntegrationStatus {
    /// Whether UHC is running as the Home Assistant add-on.
    #[serde(default)]
    pub addon: bool,
    /// What the add-on did on this start: `"installed"`, `"updated"`,
    /// `"current"`, `"skipped_*"`, `"unavailable"`, `"failed"`.
    #[serde(default)]
    pub install: Option<String>,
    /// Version now in Home Assistant's config directory.
    #[serde(default)]
    pub version: Option<String>,
    /// Why, when the outcome alone is not actionable. Diagnostic, not copy.
    #[serde(default)]
    pub detail: Option<String>,
    /// `"loaded"`, `"not_loaded"`, or `"unknown"`.
    #[serde(default)]
    pub loaded: String,
    /// The integration is installed and Home Assistant has not loaded it:
    /// one restart away from working. The server never sets this on a guess.
    #[serde(default)]
    pub needs_restart: bool,
}

impl HomeAssistantIntegrationStatus {
    /// Home Assistant has the integration running. Nothing to tell the user.
    pub fn is_loaded(&self) -> bool {
        self.loaded == "loaded"
    }

    /// The add-on could not put the integration in place, and the user has
    /// to do something about it. Not the same as `!needs_restart`: skipping
    /// because a copy is already there, or because the user opted out, is
    /// not a problem.
    pub fn install_blocked(&self) -> bool {
        matches!(
            self.install.as_deref(),
            Some("skipped_readonly" | "skipped_unmapped" | "unavailable" | "failed")
        )
    }
}

impl MqttStatusResponse {
    /// Whether the active broker came from the Home Assistant add-on rather
    /// than from something the user typed in.
    pub fn is_environment_managed(&self) -> bool {
        self.source.as_deref() == Some("environment")
    }

    /// The broker really answered and entities are being published (#607).
    /// This - not `running` - is the only honest basis for saying so.
    pub fn is_connected(&self) -> bool {
        self.connection == "connected"
    }

    /// The publisher is up but has not reached the broker: either the first
    /// attempt has not landed yet, or it keeps failing. `connection_problem`
    /// tells those two apart.
    pub fn is_connecting(&self) -> bool {
        self.connection == "connecting"
    }

    /// Home Assistant's MQTT integration is set up and reading the broker,
    /// so the zones we publish really do become entities (#610).
    pub fn home_assistant_is_consuming(&self) -> bool {
        self.home_assistant == "consuming"
    }

    /// The #610 case, and the only one that earns a call to action: we are
    /// genuinely publishing, and Home Assistant has positively been found
    /// *not* to have its MQTT integration set up.
    ///
    /// Gated on [`Self::is_connected`] on purpose. An unreachable broker is
    /// its own, louder problem with its own fix (#607), and stacking a
    /// second alarm on top of it would send the user to configure an
    /// integration that could not have helped yet.
    ///
    /// Gated on the *positive* `not_configured` on purpose too: `unknown`
    /// deliberately does not reach here, because accusing someone of not
    /// having set up an integration we simply could not check would be the
    /// same dishonesty in the opposite direction.
    pub fn home_assistant_missing(&self) -> bool {
        self.is_connected() && self.home_assistant == "not_configured"
    }

    /// Whether to *warn* about [`Self::home_assistant_missing`] (#613).
    ///
    /// The fact and the warning came apart when the add-on started
    /// installing UHC's own Home Assistant integration. MQTT is then
    /// optional, and an add-on that switched it on by itself would otherwise
    /// have UHC scolding the user for not finishing a setup they never
    /// started. So the warning needs a person behind it: someone who saved
    /// broker settings, or who flipped the toggle.
    ///
    /// Standalone installs are unaffected in practice - they have no add-on
    /// to auto-enable anything, so anyone publishing there opted in.
    pub fn should_warn_home_assistant_missing(&self) -> bool {
        self.home_assistant_missing() && self.user_opted_in
    }

    /// We are publishing but cannot establish whether anyone reads it -
    /// typically a UHC that is not running as a Home Assistant add-on, so
    /// there is no Supervisor to ask. Worth one quiet, non-accusatory line;
    /// never a warning.
    pub fn home_assistant_undetermined(&self) -> bool {
        self.is_connected() && !self.home_assistant_is_consuming() && !self.home_assistant_missing()
    }

    /// The broker is filled in and waiting, but publishing is off (#613).
    /// The one-click opt-in state an add-on user lands in.
    pub fn ready_to_opt_in(&self) -> bool {
        self.configured && !self.enabled && self.is_environment_managed()
    }

    /// `mqtt://host:port` for the configured broker, so an error can name
    /// the address it is about instead of leaving the user to guess.
    pub fn broker_address(&self) -> Option<String> {
        let host = self.host.as_ref()?;
        let scheme = if self.tls.unwrap_or(false) {
            "mqtts"
        } else {
            "mqtt"
        };
        Some(format!(
            "{scheme}://{host}:{}",
            self.port.unwrap_or_default()
        ))
    }

    /// One plain sentence explaining `last_error`, or `None` when there is
    /// nothing wrong to report (#607).
    ///
    /// The raw `rumqttc` text is accurate but unreadable ("I/O: failed to
    /// lookup address information: nodename nor servname provided, or not
    /// known"). Each branch below names the *fix*, because that is the
    /// whole reason the issue asked for the error to reach the user:
    /// "wrong password" and "wrong hostname" look identical otherwise.
    /// Anything unrecognised falls through verbatim rather than being
    /// flattened into a useless generic - an unknown failure the user can
    /// paste into a search beats a reassuring lie.
    pub fn connection_problem(&self) -> Option<String> {
        // A live connection supersedes whatever went wrong before it.
        if self.is_connected() {
            return None;
        }
        let error = self.last_error.as_ref()?;
        let lowered = error.to_lowercase();
        // Credentials are tested FIRST and deliberately: `rumqttc` renders a
        // rejected CONNACK as "Connection refused, return code
        // `NotAuthorized`", which also matches the dead-port branch below.
        // Matching that one first would tell a user with a wrong password to
        // go and check their port number.
        let explanation = if lowered.contains("not authorized")
            || lowered.contains("notauthorized")
            || lowered.contains("bad user name")
            || lowered.contains("badusername")
        {
            "The broker turned us away. Check the username and password."
        } else if lowered.contains("lookup address")
            || lowered.contains("nodename nor servname")
            || lowered.contains("name or service not known")
            || lowered.contains("no such host")
        {
            "That address could not be found. Check the broker's name for a typo."
        } else if lowered.contains("connection refused") {
            "Nothing answered there. Check the port, and that the broker is switched on."
        } else if lowered.contains("no route to host") || lowered.contains("network unreachable") {
            "That address could not be reached from here. Check they are on the same network."
        } else if lowered.contains("timed out") || lowered.contains("timeout") {
            "The broker did not answer in time."
        } else if lowered.contains("certificate") {
            "The secure connection was refused. Check the Use TLS setting matches the broker."
        } else if lowered.contains("tls") {
            // Almost always "Use TLS" ticked against a plain listener: the
            // broker hangs up on the handshake ("tls handshake eof"), which
            // on its own reads like a broken broker.
            "The secure (TLS) handshake failed — is TLS enabled on this broker? \
             Plain MQTT usually uses port 1883 without TLS."
        } else {
            return Some(error.clone());
        };
        Some(explanation.to_string())
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SpotifyAccount {
    pub id: String,
    pub display_name: Option<String>,
    pub email: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SpotifyAccountResponse {
    pub account: Option<SpotifyAccount>,
    #[serde(default)]
    pub configured: bool,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct AppleBridgeStatus {
    #[serde(default)]
    pub companions: Vec<AppleBridgeCompanionStatus>,
    pub paired: bool,
    #[serde(default)]
    pub live: bool,
    pub bridge_id: Option<String>,
    pub last_seen: Option<u64>,
    pub has_snapshot: bool,
    #[serde(default)]
    pub pending_pairings: Vec<AppleBridgePendingPairing>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppleBridgePendingPairing {
    pub bridge_id: String,
    pub pairing_code: String,
    pub expires_at: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppleBridgeCompanionStatus {
    pub bridge_id: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub paired: bool,
    #[serde(default)]
    pub live: bool,
    pub last_seen: u64,
    pub has_snapshot: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppleBridgePairingResponse {
    pub bridge_id: String,
    pub pairing_code: String,
    pub expires_at: u64,
}

// =============================================================================
// Zone Types
// =============================================================================

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Zone {
    pub zone_id: String,
    pub zone_name: String,
    pub source: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    pub dsp: Option<ZoneDsp>,
    /// Whether `/api/collections` implements this zone's provider (#531).
    /// `default`s to `false` so an older cached response (or a field this
    /// build predates) hides the browse panel rather than showing one that
    /// will refuse every call.
    #[serde(default)]
    pub browse_supported: bool,
    /// Which Library-page tabs this zone's provider serves (#573 defect 6):
    /// a subset of `["browse", "playlists", "favorites", "radio"]`, derived
    /// server-side from the capability matrix. `default`s to empty, which
    /// the Library page treats as "no information -- show every tab" so a
    /// response from a build predating this field degrades to the old
    /// behavior rather than hiding everything.
    #[serde(default)]
    pub library_tabs: Vec<String>,
    /// The playback device this zone is linked to (#774, alpha). Absent for unlinked zones.
    /// A linked zone's volume already is the device's; this adds power and input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<LinkedDeviceInfo>,
}

/// A zone's linked device, as `/zones` reports it.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct LinkedDeviceInfo {
    pub device_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub maturity: String,
    /// False when the device is not currently observed (offline, adapter disabled).
    #[serde(default = "default_true")]
    pub present: bool,
    /// `on`, `standby` or `unknown`.
    #[serde(default)]
    pub power: String,
    #[serde(default)]
    pub input: Option<String>,
    #[serde(default)]
    pub input_name: Option<String>,
    /// The link's input, when the user named one.
    #[serde(default)]
    pub source_id: Option<String>,
    /// Whether the device is on this link's input. `None` when either side is unknown.
    #[serde(default)]
    pub on_linked_input: Option<bool>,
    #[serde(default)]
    pub inputs: Vec<DeviceInputInfo>,
}

impl LinkedDeviceInfo {
    /// The name of the link's input, for "arrives on …" copy.
    pub fn source_label(&self) -> Option<String> {
        let source = self.source_id.as_deref()?;
        Some(
            self.inputs
                .iter()
                .find(|input| input.id == source)
                .map(|input| input.label().to_string())
                .unwrap_or_else(|| source.to_string()),
        )
    }
}

// =============================================================================
// Zone management types (`/api/zones/visibility`, `/api/zones/order`)
// =============================================================================

/// One row of the zone management list. Unlike [`Zone`], this includes zones the user has hidden —
/// the management view is the one place that must show them, or unhiding would be impossible.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ManagedZone {
    pub zone_id: String,
    /// The effective display name: the user's override when set, otherwise the provider's.
    pub zone_name: String,
    /// What Roon/LMS/etc. calls this zone, so a renamed zone can still be identified.
    #[serde(default)]
    pub provider_name: String,
    #[serde(default)]
    pub renamed: bool,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub hidden: bool,
}

impl ManagedZone {
    /// Name plus provider, for accessible labels. Zone names are not unique — the same room name on
    /// two providers is common in this product — so a bare name would produce two controls with
    /// identical accessible names and no way to tell them apart by ear.
    pub fn qualified_label(&self) -> String {
        format!("{} ({})", self.zone_name, source_label(&self.source))
    }
}

/// Provider ids as people know them, matching the Features table's spelling.
pub fn source_label(source: &str) -> &str {
    match source {
        "roon" => "Roon",
        "lms" => "LMS",
        "hqplayer" => "HQPlayer",
        "openhome" => "OpenHome",
        "upnp" => "UPnP",
        "musicassistant" => "Music Assistant",
        "spotify" => "Spotify",
        "applemusic" => "Apple Music",
        other => other,
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ManagedZonesResponse {
    pub zones: Vec<ManagedZone>,
}

/// `POST /api/zones/visibility`.
///
/// The zone request types are defined once and used by both sides: `src/app` serialises them and
/// `src/api` deserialises them in its handlers. `src/app` is not feature-gated, so the server
/// compiles this module too. Two parallel definitions would let a field name or an enum spelling
/// drift into a 422 that the UI has no way to explain.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ZoneVisibilityRequest {
    pub zone_id: String,
    pub hidden: bool,
}

/// `POST /api/zones/order`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ZoneOrderRequest {
    pub zone_id: String,
    /// Step one place — the up/down buttons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<MoveDirection>,
    /// Take the slot this zone currently occupies — a drag-and-drop drop.
    ///
    /// A target *zone* rather than an index: the client's row indices can go stale between render
    /// and drop if a zone appears or disappears, and a stale index would land the zone somewhere
    /// the user did not point at, silently. A stale zone id simply resolves to nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_zone_id: Option<String>,
}

impl ZoneOrderRequest {
    pub fn step(zone_id: String, direction: MoveDirection) -> Self {
        Self {
            zone_id,
            direction: Some(direction),
            target_zone_id: None,
        }
    }

    pub fn drop_onto(zone_id: String, target_zone_id: String) -> Self {
        Self {
            zone_id,
            direction: None,
            target_zone_id: Some(target_zone_id),
        }
    }
}

/// Which way a step-reorder moves a zone. Re-exported by `crate::zone_list` for the server side.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MoveDirection {
    Up,
    Down,
}

/// `POST /api/zones/name`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ZoneNameRequest {
    pub zone_id: String,
    /// `None`, empty, or whitespace-only clears the override and restores the provider's name — so
    /// there is always a way back without a separate "reset" endpoint.
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ZoneDsp {
    pub r#type: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ZonesResponse {
    pub zones: Vec<Zone>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct NowPlaying {
    pub line1: Option<String>,
    pub line2: Option<String>,
    pub line3: Option<String>,
    pub image_url: Option<String>,
    /// Image key for cache busting (changes when track changes)
    pub image_key: Option<String>,
    pub is_playing: bool,
    pub volume: Option<f32>,
    pub volume_type: Option<String>,
    #[serde(default)]
    pub volume_min: Option<f32>,
    #[serde(default)]
    pub volume_max: Option<f32>,
    /// Volume step size (e.g., 0.5 for Roon, 2.5 for LMS)
    pub volume_step: Option<f32>,
    pub is_previous_allowed: bool,
    pub is_next_allowed: bool,
    #[serde(default)]
    pub seek_position: Option<i64>,
    #[serde(default)]
    pub length: Option<u32>,
    #[serde(default)]
    pub is_play_allowed: bool,
    #[serde(default)]
    pub is_pause_allowed: bool,
}

// =============================================================================
// Collections / queue types (#507)
//
// These mirror the `hifi_collections`/`hifi_queue`/`hifi_play_ref` MCP tool
// wire shapes exactly, because `/api/collections`, `/api/queue` and
// `/api/play_ref` (src/api/browse.rs) forward those tools' own envelope
// verbatim -- see that module's doc comment for why. Only the fields this UI
// renders are modelled; unknown fields are ignored by serde's default
// behavior, so extra envelope fields (`scope`, `observed`, `params`, ...)
// deserialize away harmlessly.
// =============================================================================

/// One item from a `hifi_collections` page: either a folder (`location` set,
/// browse only) or a playable entry (`r#ref` set, usable with `/api/play_ref`).
/// `path` remains for non-web MCP clients that want a short-lived
/// continuation; the web Library always navigates with `location`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct CollectionItem {
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    /// Durable provider-neutral identity used in canonical Library URLs.
    #[serde(default)]
    pub location: Option<String>,
    #[serde(rename = "ref", default)]
    pub item_ref: Option<String>,
    /// Artwork URL, used verbatim as an `<img src>`. The server sends the
    /// complete same-origin path (`/api/collections/image?ref=...`) --
    /// #573 defect 2: the UI must never prepend anything to it (an earlier
    /// draft documented this as a bare ref and the UI double-prefixed it,
    /// 404ing every image).
    #[serde(default)]
    pub image: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct CollectionPage {
    #[serde(default)]
    pub items: Vec<CollectionItem>,
    #[serde(default)]
    pub breadcrumbs: Vec<CollectionBreadcrumb>,
    #[serde(default)]
    pub next_offset: Option<u32>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct CollectionBreadcrumb {
    pub title: String,
    pub location: String,
}

/// The `reason`-tagged refusal shape from `crate::mcp::envelope::Refusal`.
/// Every variant carries `detail`, which is all this UI shows.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct EnvelopeRefusal {
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub detail: String,
}

/// The envelope every `hifi_*` tool result carries
/// (`crate::mcp::envelope::Envelope`), as forwarded verbatim by
/// `src/api/browse.rs`. Generic over `data`'s shape.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Envelope<T> {
    #[serde(default)]
    pub outcome: String,
    #[serde(default)]
    pub data: Option<T>,
    #[serde(default)]
    pub refusal: Option<EnvelopeRefusal>,
}

impl<T> Envelope<T> {
    pub fn is_ok(&self) -> bool {
        matches!(self.outcome.as_str(), "ok" | "accepted")
    }

    /// A human-readable reason for a non-ok outcome, for display.
    pub fn error_detail(&self) -> String {
        self.refusal
            .as_ref()
            .map(|r| r.detail.clone())
            .filter(|detail| !detail.is_empty())
            .unwrap_or_else(|| format!("request did not succeed ({})", self.outcome))
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct CollectionsRequest {
    pub zone_id: String,
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<u32>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct QueueRequest {
    pub zone_id: String,
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_zone_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// Both fields come from the destination read, only after confirmation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_revision: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PlayRefRequest {
    #[serde(rename = "ref")]
    pub item_ref: String,
    pub zone_id: String,
    pub action: String,
}

/// `POST /api/collections`.
pub async fn fetch_collections(
    req: &CollectionsRequest,
) -> Result<Envelope<CollectionPage>, String> {
    post_json("/api/collections", req).await
}

/// `POST /api/queue` for destination reads and queue handoffs.
pub async fn post_queue_action(req: &QueueRequest) -> Result<Envelope<serde_json::Value>, String> {
    post_json("/api/queue", req).await
}

// =============================================================================
// Controller shortcuts: pins from the Library and per-controller button maps
// =============================================================================

/// What the bridge last did when a shortcut was pressed.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct LastPressInfo {
    pub ok: bool,
    pub code: String,
    pub message: String,
}

/// A pinned Library item.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ShortcutInfo {
    pub id: String,
    pub name: String,
    /// The item's own title when it was pinned, for telling two same-named shortcuts apart.
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub last_press: Option<LastPressInfo>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ShortcutsResponse {
    pub shortcuts: Vec<ShortcutInfo>,
    #[serde(default)]
    pub next_offset: Option<usize>,
}

/// `POST /api/shortcuts`.
#[derive(Clone, Debug, Serialize)]
pub struct PinShortcutRequest {
    #[serde(rename = "ref")]
    pub item_ref: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct PinShortcutResponse {
    pub shortcut: ShortcutInfo,
    #[serde(default)]
    pub already_pinned: bool,
}

/// Where a controller's buttons will play, and whether that is currently possible.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct PlaysOnInfo {
    #[serde(default)]
    pub zone_id: Option<String>,
    #[serde(default)]
    pub zone_name: Option<String>,
    /// `ok`, `none` (no zone yet) or `missing` (zone not currently discovered).
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub hidden_globally: bool,
    #[serde(default)]
    pub hidden_here: bool,
}

/// One button bound to a shortcut on one controller.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct BindingInfo {
    /// `<key>:<gesture>`, the key the map is stored under.
    pub event: String,
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub gesture: String,
    pub shortcut_id: String,
    #[serde(default)]
    pub shortcut_name: String,
    #[serde(default)]
    pub provider: String,
    /// `ok`, `untested`, `last_failed`, `no_zone`, `zone_missing` or `provider_mismatch`.
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub last_press: Option<LastPressInfo>,
}

/// A button event the controller reported recently, mapped or not.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct RecentEventInfo {
    pub event: String,
    #[serde(default)]
    pub code: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ControllerShortcutsResponse {
    #[serde(default)]
    pub plays_on: PlaysOnInfo,
    #[serde(default)]
    pub bindings: Vec<BindingInfo>,
    #[serde(default)]
    pub recent_events: Vec<RecentEventInfo>,
}

/// `PUT /api/controllers/{id}/shortcuts`: replaces the controller's whole map.
#[derive(Clone, Debug, Serialize)]
pub struct ControllerMapRequest {
    pub bindings: std::collections::BTreeMap<String, String>,
}

/// `POST /api/controllers/{id}/shortcuts/test`.
#[derive(Clone, Debug, Serialize)]
pub struct ControllerTestRequest {
    pub key: String,
    pub gesture: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct PressOutcomeInfo {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub message: String,
}

/// `PUT` JSON (client-side only).
pub async fn put_json<T: Serialize, R: for<'de> Deserialize<'de>>(
    url: &str,
    body: &T,
) -> Result<R, String> {
    request_json(url, "PUT", body).await
}

/// `PATCH` JSON (client-side only).
pub async fn patch_json<T: Serialize, R: for<'de> Deserialize<'de>>(
    url: &str,
    body: &T,
) -> Result<R, String> {
    request_json(url, "PATCH", body).await
}

/// `POST /api/play_ref`.
pub async fn post_play_ref(req: &PlayRefRequest) -> Result<Envelope<serde_json::Value>, String> {
    post_json("/api/play_ref", req).await
}

/// One `hifi_search` hit -- mirrors `crate::mcp::types::McpSearchResult`.
/// `item_ref` is `Some` only when the result has a durable-enough handle to
/// play later via `/api/play_ref`; a `None` ref is still worth showing (it
/// carries title/subtitle) but has no Play/Queue affordance.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct SearchResult {
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(rename = "ref", default)]
    pub item_ref: Option<String>,
    /// Short-lived browse-continuation ref (#566), present when this result
    /// is navigable. Retained for MCP compatibility; the web Library uses the
    /// durable `location` below.
    #[serde(default)]
    pub path: Option<String>,
    /// Durable collection location for navigable search hits.
    #[serde(default)]
    pub location: Option<String>,
    /// Artwork URL (#573 defect 10) -- same contract as
    /// `CollectionItem::image`: a complete same-origin path, used verbatim
    /// as an `<img src>`.
    #[serde(default)]
    pub image: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SearchRequest {
    pub query: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zone_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// `POST /api/search` -- the Library page's "Everywhere" results (#550), a
/// thin mirror of the `hifi_search` MCP tool (see `src/api/browse.rs`).
pub async fn fetch_search(req: &SearchRequest) -> Result<Envelope<Vec<SearchResult>>, String> {
    post_json("/api/search", req).await
}

// =============================================================================
// LMS Types
// =============================================================================

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct LmsConfig {
    pub configured: bool,
    pub connected: bool,
    pub host: Option<String>,
    pub port: Option<u16>,
    /// Whether CLI subscription is active (real-time events vs polling-only)
    #[serde(default)]
    pub cli_subscription_active: bool,
    /// Current poll interval in seconds (2s when CLI down, 30s when CLI up)
    #[serde(default)]
    pub poll_interval_secs: u64,
}

/// Wrapper for /lms/players response
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct LmsPlayersResponse {
    pub players: Vec<LmsPlayer>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct LmsPlayer {
    /// Player ID (MAC address) - API returns "playerid" field
    #[serde(alias = "playerid")]
    pub player_id: String,
    pub name: String,
    pub mode: String,
    /// Current track title - API returns "title" field
    #[serde(alias = "title")]
    pub current_title: Option<String>,
    pub artist: Option<String>,
    pub volume: i32,
}

// =============================================================================
// HQPlayer Types
// =============================================================================

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct HqpConfig {
    pub host: Option<String>,
    pub port: Option<u16>,
    pub web_port: Option<u16>,
    #[serde(default)]
    pub has_web_credentials: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct HqpPipeline {
    pub status: Option<HqpPipelineStatus>,
    pub volume: Option<HqpVolume>,
    pub settings: Option<HqpSettings>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct HqpPipelineStatus {
    pub state: Option<String>,
    pub mode: Option<String>,
    pub active_mode: Option<String>,
    pub active_filter: Option<String>,
    pub active_shaper: Option<String>,
    pub active_rate: Option<u64>,
    pub convolution: Option<bool>,
    pub invert: Option<bool>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct HqpVolume {
    pub value: Option<i32>,
    pub min: Option<i32>,
    pub max: Option<i32>,
    pub is_fixed: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct HqpSettings {
    pub mode: Option<HqpSettingOptions>,
    pub samplerate: Option<HqpSettingOptions>,
    pub filter1x: Option<HqpSettingOptions>,
    #[serde(rename = "filterNx")]
    pub filter_nx: Option<HqpSettingOptions>,
    pub shaper: Option<HqpSettingOptions>,
    #[serde(rename = "shaperLabel")]
    pub shaper_label: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct HqpSettingOptions {
    pub options: Vec<HqpOption>,
    pub selected: Option<HqpOption>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct HqpOption {
    pub value: String,
    pub label: Option<String>,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct HqpProfile {
    pub name: Option<String>,
    pub title: Option<String>,
    pub value: Option<String>,
    #[serde(default)]
    pub active: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct HqpProfilesResponse {
    pub profiles: Vec<HqpProfile>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct HqpMatrixProfile {
    pub index: u32,
    pub name: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct HqpMatrixProfilesResponse {
    pub profiles: Vec<HqpMatrixProfile>,
    pub current: Option<HqpMatrixProfile>,
    #[serde(default)]
    pub junk_filters: Vec<HqpNativeChoice>,
    #[serde(default)]
    pub junk_filters_supported: Option<bool>,
    pub junk_filter: Option<u32>,
    pub convolution: Option<bool>,
    pub adaptive_volume: Option<bool>,
    pub repeat: Option<u8>,
    pub random: Option<bool>,
    pub native_state: Option<HqpNativeState>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct HqpNativeChoice {
    pub index: u32,
    pub name: String,
    pub value: i32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct HqpNativeState {
    pub state: u8,
    pub mode: u8,
    pub filter: u32,
    pub filter1x: Option<u32>,
    pub filter_nx: Option<u32>,
    pub shaper: u32,
    pub rate: u32,
    pub volume: i32,
    pub active_mode: u8,
    pub active_rate: u32,
    pub invert: bool,
    pub convolution: bool,
    pub repeat: u8,
    pub random: bool,
    pub adaptive: bool,
    pub filter_20k: bool,
    pub matrix_profile: String,
}

// =============================================================================
// HQPlayer Output Routing (NAA / managed relay destination selection)
//
// Wire shape for GET /hqplayer/outputs, POST /hqplayer/outputs/command, GET
// /hqplayer/outputs/operation. Mirrors the backend's public
// `unified_hifi_control::adapters::hqplayer::outputs` types field-for-field; the
// server-side types are the authority, this is a frontend copy per that contract.
// `output_revision` is a mutation/configuration revision (bumped by route/select/stop
// changes); `aggregate_revision` is the broader telemetry revision and advances on
// streaming updates too — they are different counters and must not be conflated.
// =============================================================================

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum HqpOutputAvailability {
    Disabled,
    Available,
    Unavailable { reason: String, since: u64 },
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct HqpRelayConfigView {
    pub enabled: bool,
    pub adapter_name: String,
    pub virtual_device_id: String,
    pub bind: Option<String>,
    #[serde(default)]
    pub hqp_allow: Vec<String>,
    pub discovery_interface: Option<String>,
    /// UDP discovery port the relay answers on (and the scanner asks). Defaults to the backend's
    /// own default when absent on the wire (older/partial responses).
    #[serde(default = "default_discovery_port")]
    pub discovery_port: u16,
    /// Bound UDP address while the relay is actively advertising itself. `None` while
    /// `discovery_interface` is also `None` is normal (discovery not configured); `None` while
    /// `discovery_interface` IS configured means the responder failed to bind — a real listener
    /// failure the operator needs to see, not something to render as if discovery were simply
    /// off.
    #[serde(default)]
    pub discovery_responder: Option<String>,
}

fn default_discovery_port() -> u16 {
    43210
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct HqpEndpointRef {
    pub host: String,
    pub port: u16,
    pub device_id: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct HqpOutputRoute {
    pub route_id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub device_id: Option<String>,
    pub imported_from: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct HqpRelaySessionView {
    pub session_id: u64,
    pub route_id: String,
    pub route_generation: u64,
    pub state: String,
    pub peer: String,
    pub connected_at: u64,
    pub bytes_to_naa: u64,
    pub bytes_from_naa: u64,
    pub initialized: bool,
    pub started: bool,
    /// Current-stream audio-section payload bytes only, reset on each start. The only byte
    /// field that may back an "audio is flowing" claim, and only together with `started`,
    /// `state == "forwarding"`, and a `route_generation` matching the projection's current one.
    pub current_stream_audio_bytes: u64,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct HqpDiscoveredEndpoint {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub protocol: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct HqpDiscoveryObservation {
    pub scanned_at: u64,
    pub interface: String,
    pub duration_ms: u64,
    pub provenance: String,
    /// `[]` = scan completed and saw nothing. Self/other routers excluded.
    #[serde(default)]
    pub endpoints: Vec<HqpDiscoveredEndpoint>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct HqpDacDevice {
    pub id: String,
    pub description: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct HqpDacObservation {
    /// Endpoint identity is `host`+`port`, NOT the device id: identical device ids across
    /// different hosts must remain distinct entries.
    pub host: String,
    pub port: u16,
    pub observed_at: u64,
    pub session_id: u64,
    pub provenance: String,
    /// Whole-list replacement per endpoint. `[]` = that endpoint replied with zero outputs.
    /// An endpoint with no entry at all in the surrounding `Vec<HqpDacObservation>` is unknown
    /// (never enumerated through a relayed auth session) — a state this type cannot represent on
    /// its own; callers must check for absence in the outer vec, not just an empty `devices`.
    #[serde(default)]
    pub devices: Vec<HqpDacDevice>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct HqpNativeControlView {
    pub transport_state: Option<String>,
    pub track: Option<String>,
    pub position: Option<String>,
    pub position_restored: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct HqpOutputError {
    pub code: String,
    pub message: String,
    pub at: u64,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HqpOutputPhase {
    #[default]
    Admitted,
    Checking,
    Stopping,
    Committed,
    Connecting,
    Initialized,
    Resuming,
    Forwarding,
    Complete,
    Cancelled,
    Rejected,
    Failed,
    Partial,
    Indeterminate,
    /// Not one of the backend contract's known phases. Never deserialization-fails the whole
    /// projection over one unrecognized value; the UI renders this as an explicit "unknown"
    /// status rather than silently reading it as `Admitted`/"not switching".
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HqpOutputOutcome {
    Complete,
    Cancelled,
    Rejected,
    Failed,
    Partial,
    Indeterminate,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct HqpOutputEvidence {
    pub native_state_before: Option<String>,
    pub native_stop_verified: Option<bool>,
    pub session_id: Option<u64>,
    #[serde(default)]
    pub initialized: bool,
    #[serde(default)]
    pub started: bool,
    #[serde(default)]
    pub current_stream_audio_bytes: u64,
    pub native_state_after: Option<String>,
    pub position_restored: Option<bool>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct HqpImportConflict {
    pub route_id: String,
    pub reason: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct HqpImportPreview {
    pub preview_id: String,
    #[serde(default)]
    pub routes: Vec<HqpOutputRoute>,
    #[serde(default)]
    pub conflicts: Vec<HqpImportConflict>,
    pub ignored_selected_route_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct HqpSetupAttribute {
    pub name: String,
    pub value: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct HqpSetupChange {
    pub attribute: String,
    pub from: Option<String>,
    pub to: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct HqpSetupPreview {
    #[serde(default)]
    pub preserved_controls: usize,
    #[serde(default)]
    pub relay_option: Option<String>,
    pub preview_id: String,
    pub applicable: bool,
    pub blocker: Option<String>,
    #[serde(default)]
    pub current: Vec<HqpSetupAttribute>,
    #[serde(default)]
    pub changes: Vec<HqpSetupChange>,
    pub backup_sha256: String,
    pub proposed_sha256: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct HqpSetupTransaction {
    #[serde(default)]
    pub runtime_matches: Option<bool>,
    #[serde(default)]
    pub disk_matches: Option<bool>,
    pub step: String,
    pub uploaded: bool,
    pub daemon_response: Option<String>,
    pub readback_matches: Option<bool>,
    pub readback_sha256: Option<String>,
    pub settled_after_ms: Option<u64>,
    pub rollback_available: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct HqpOutputApplied {
    #[serde(default)]
    pub added: Vec<HqpOutputRoute>,
    #[serde(default)]
    pub skipped: Vec<HqpImportConflict>,
    pub ignored_selected_route_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HqpOutputResult {
    Discovery(HqpDiscoveryObservation),
    ImportPreview(HqpImportPreview),
    ImportApplied(HqpOutputApplied),
    SetupPreview(HqpSetupPreview),
    Setup(HqpSetupTransaction),
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct HqpOutputOperation {
    pub operation_id: String,
    pub correlation_id: Option<String>,
    pub request_fingerprint: String,
    pub zone_id: String,
    pub action: String,
    pub route_id: Option<String>,
    pub phase: HqpOutputPhase,
    pub outcome: Option<HqpOutputOutcome>,
    pub source_epoch: u64,
    pub output_revision_at_admission: u64,
    pub route_generation: Option<u64>,
    pub admitted_at: u64,
    pub updated_at: u64,
    pub detail: Option<String>,
    pub result: Option<HqpOutputResult>,
    pub evidence: HqpOutputEvidence,
}

impl HqpOutputOperation {
    /// The audio-claim rule from the backend contract: forwarding is only claimed when the
    /// operation's own evidence recorded a started, positive-byte-count native session. This
    /// evidence is already scoped to that operation's own `session_id`/`route_generation`, so no
    /// additional generation comparison is needed here — the scoping already happened server-side
    /// when the evidence was captured.
    pub fn confirms_audio(&self) -> bool {
        self.evidence.started && self.evidence.current_stream_audio_bytes > 0
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct HqpOutputProjection {
    pub zone_id: String,
    pub instance: String,
    pub source_epoch: u64,
    pub aggregate_revision: u64,
    pub output_revision: u64,
    pub route_generation: u64,
    pub availability: HqpOutputAvailabilityOrUnknown,
    pub relay: HqpRelayConfigView,
    #[serde(default)]
    pub routes: Vec<HqpOutputRoute>,
    pub selected_route_id: Option<String>,
    pub desired_destination: Option<HqpEndpointRef>,
    pub observed_forwarding_destination: Option<HqpEndpointRef>,
    /// Zone supplying the relay's effective metadata, not proof of audio or metadata delivery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata_source_zone_id: Option<String>,
    pub session: Option<HqpRelaySessionView>,
    /// `None` = never scanned / scan unavailable.
    pub discovery: Option<HqpDiscoveryObservation>,
    /// One entry per endpoint (host+port) ever observed through a relayed auth session. An
    /// endpoint with no entry here is unknown; do not default this to conjure a "no observation"
    /// entry — absence itself is the unknown signal.
    #[serde(default)]
    pub dac_observations: Vec<HqpDacObservation>,
    pub native: HqpNativeControlView,
    pub current_operation_id: Option<String>,
    #[serde(default)]
    pub operations: Vec<HqpOutputOperation>,
    pub last_error: Option<HqpOutputError>,
    pub observed_at: u64,
}

/// Wraps `HqpOutputAvailability` so a malformed/missing field decodes to an explicit "unknown"
/// state rather than silently defaulting to available or disabled. `HqpOutputProjection` does not
/// derive `Default` usefully otherwise, but nothing in the UI may construct one from `{}` and
/// treat it as a real projection — see `HqpOutputProjection::is_well_formed`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(untagged)]
pub enum HqpOutputAvailabilityOrUnknown {
    Known(HqpOutputAvailability),
    Unknown(serde_json::Value),
}

impl Default for HqpOutputAvailabilityOrUnknown {
    fn default() -> Self {
        Self::Unknown(serde_json::Value::Null)
    }
}

impl HqpOutputProjection {
    /// A malformed successful response (missing required identity/revision fields, or an
    /// unrecognized `availability` shape) must never be silently accepted as "available" or
    /// "empty" — see the DTO-review finding this guards against. Callers should check this before
    /// rendering routes/session state from a freshly-fetched projection.
    pub fn is_well_formed(&self) -> bool {
        !self.zone_id.is_empty()
            && !self.instance.is_empty()
            && matches!(self.availability, HqpOutputAvailabilityOrUnknown::Known(_))
    }

    pub fn availability(&self) -> Option<&HqpOutputAvailability> {
        match &self.availability {
            HqpOutputAvailabilityOrUnknown::Known(a) => Some(a),
            HqpOutputAvailabilityOrUnknown::Unknown(_) => None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct HqpOutputCommandReceipt {
    pub accepted: bool,
    pub operation: HqpOutputOperation,
    pub projection: HqpOutputProjection,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum HqpOutputAction {
    Discover,
    RouteAdd {
        name: String,
        host: String,
        port: Option<u16>,
        device_id: Option<String>,
    },
    RouteUpdate {
        route_id: String,
        name: String,
        host: String,
        port: Option<u16>,
        device_id: Option<String>,
    },
    RouteRemove {
        route_id: String,
    },
    Select {
        route_id: String,
    },
    Stop,
    ImportPreview {
        routes_json: String,
    },
    ImportApply {
        routes_json: String,
        preview_id: String,
    },
    RelayConfigure {
        enabled: bool,
        bind: Option<String>,
        hqp_allow: Vec<String>,
        discovery_interface: Option<String>,
        /// Defaults to the standard NAA port 43210 when omitted.
        discovery_port: Option<u16>,
        adapter_name: Option<String>,
    },
    SetupPreview,
    SetupApply {
        preview_id: String,
    },
    SetupReadback,
    SetupRollback,
}

impl HqpOutputAction {
    /// Mutations other than these require `expected_source_epoch` and
    /// `expected_output_revision` echoed from the last GET; a mismatch is refused server-side
    /// (409 STALE_EXPECTATION) before any relay I/O.
    pub fn requires_expectations(&self) -> bool {
        !matches!(
            self,
            Self::Discover
                | Self::Stop
                | Self::ImportPreview { .. }
                | Self::SetupPreview
                | Self::SetupReadback
        )
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct HqpOutputCommandRequest {
    pub zone_id: String,
    pub correlation_id: Option<String>,
    pub expected_source_epoch: Option<u64>,
    pub expected_output_revision: Option<u64>,
    #[serde(flatten)]
    pub action: HqpOutputAction,
}

// =============================================================================
// Knob Types
// =============================================================================

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct KnobDevicesResponse {
    pub knobs: Vec<KnobDevice>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct KnobDevice {
    pub knob_id: String,
    #[serde(default)]
    pub device_type: Option<String>,
    pub name: Option<String>,
    pub version: Option<String>,
    pub stable_version: Option<String>,
    pub last_seen: Option<String>,
    pub status: Option<KnobStatus>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct KnobStatus {
    pub battery_level: Option<i32>,
    pub battery_charging: Option<bool>,
    pub zone_id: Option<String>,
    pub ip: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct KnobConfigResponse {
    pub config: Option<KnobConfig>,
}

/// Power mode configuration for knob timeout-based state transitions
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct PowerModeConfig {
    pub enabled: bool,
    pub timeout_sec: u32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct KnobConfig {
    pub name: Option<String>,
    pub rotation_charging: Option<i32>,
    pub rotation_not_charging: Option<i32>,
    // Power modes when charging
    pub art_mode_charging: Option<PowerModeConfig>,
    pub dim_charging: Option<PowerModeConfig>,
    pub sleep_charging: Option<PowerModeConfig>,
    pub deep_sleep_charging: Option<PowerModeConfig>,
    // Power modes when on battery
    pub art_mode_battery: Option<PowerModeConfig>,
    pub dim_battery: Option<PowerModeConfig>,
    pub sleep_battery: Option<PowerModeConfig>,
    pub deep_sleep_battery: Option<PowerModeConfig>,
    // Advanced settings
    pub wifi_power_save_enabled: Option<bool>,
    pub cpu_freq_scaling_enabled: Option<bool>,
    /// Poll interval when playback stopped (seconds)
    pub sleep_poll_stopped_sec: Option<u32>,
    /// Volume step override (None/0 = use zone default)
    pub volume_step_override: Option<f64>,
    /// Zones this controller does not list, beyond the global hide list. `None` on save leaves
    /// the stored list alone; the server omits the field while it is empty.
    #[serde(default)]
    pub hidden_zone_ids: Option<Vec<String>>,
    // Device-specific settings (see `crate::device_settings`). Only keys the owner changed are
    // sent, so saving an unrelated field never imposes a guessed value on the controller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_ip: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brightness: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound_volume: Option<i64>,
}

/// Partial update asking a controller to install the firmware waiting on the bridge.
#[derive(Clone, Debug, Serialize)]
pub struct FirmwareUpdateAction {
    firmware_update: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    from_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_version: Option<String>,
}

impl FirmwareUpdateAction {
    pub fn install() -> Self {
        Self {
            firmware_update: "install",
            from_version: None,
            to_version: None,
        }
    }

    pub fn move_to_stable(from_version: String, to_version: String) -> Self {
        Self {
            firmware_update: "move_to_stable",
            from_version: Some(from_version),
            to_version: Some(to_version),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct FirmwareVersion {
    pub version: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct FetchFirmwareResponse {
    pub message: Option<String>,
    pub error: Option<String>,
}

// =============================================================================
// Playback devices (#774, alpha): GET /devices and the mismatch-report routes
// =============================================================================

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct DeviceInputInfo {
    pub id: String,
    #[serde(default)]
    pub name: String,
    /// Some devices know an input has nothing connected; `true` when unknown.
    #[serde(default = "default_true")]
    pub available: bool,
}

fn default_true() -> bool {
    true
}

impl DeviceInputInfo {
    /// The user-visible name, falling back to the protocol code.
    pub fn label(&self) -> &str {
        if self.name.is_empty() {
            &self.id
        } else {
            &self.name
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct DeviceVolumeInfo {
    /// `decibel`, `percentage`, `linear`, `steps` or `unknown`.
    #[serde(default)]
    pub scale: String,
    #[serde(default)]
    pub value: Option<f32>,
    #[serde(default)]
    pub is_muted: Option<bool>,
    #[serde(default)]
    pub min: f32,
    /// The device's own maximum (its MVMAX, max_volume…) or the protocol's full scale.
    #[serde(default)]
    pub hardware_max: Option<f32>,
    /// The user's optional limit, in the same units. It can only lower `hardware_max`.
    #[serde(default)]
    pub ceiling: Option<f32>,
    #[serde(default)]
    pub step: f32,
}

impl DeviceVolumeInfo {
    /// The maximum a level is clamped to: the lower of the device's own and the user's.
    pub fn effective_max(&self) -> Option<f32> {
        match (self.hardware_max, self.ceiling) {
            (Some(max), Some(ceiling)) => Some(max.min(ceiling)),
            (Some(max), None) => Some(max),
            (None, ceiling) => ceiling,
        }
    }

    /// The unit suffix for this scale: `dB`, `%`, or nothing.
    pub fn unit(&self) -> &'static str {
        match self.scale.as_str() {
            "decibel" => " dB",
            "percentage" => "%",
            _ => "",
        }
    }

    /// A level in this scale, as the device would show it.
    pub fn format(&self, value: f32) -> String {
        match self.scale.as_str() {
            "decibel" => format!("{value:.1} dB"),
            "percentage" => format!("{value:.0}%"),
            "linear" => format!("{value:.2}"),
            _ => format!("{value:.0}"),
        }
    }
}

/// One capability claim: whether it is supported and what the claim rests on.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct DeviceCapabilityInfo {
    #[serde(default)]
    pub supported: bool,
    /// `hardware-verified` or `implementation-derived`.
    #[serde(default)]
    pub evidence: String,
    #[serde(default)]
    pub detail: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct DeviceCapabilitiesInfo {
    #[serde(default)]
    pub observe: DeviceCapabilityInfo,
    #[serde(default)]
    pub volume: DeviceCapabilityInfo,
    #[serde(default)]
    pub mute: DeviceCapabilityInfo,
    #[serde(default)]
    pub power: DeviceCapabilityInfo,
    #[serde(default)]
    pub input_select: DeviceCapabilityInfo,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct DeviceConnectionInfo {
    /// `push`, `polling` or `none`.
    #[serde(default)]
    pub control_channel: String,
    #[serde(default)]
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct DeviceInfo {
    pub device_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub vendor: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub host: String,
    /// `on`, `standby` or `unknown`.
    #[serde(default)]
    pub power: String,
    #[serde(default)]
    pub input: Option<String>,
    #[serde(default)]
    pub inputs: Vec<DeviceInputInfo>,
    #[serde(default)]
    pub volume: DeviceVolumeInfo,
    #[serde(default)]
    pub capabilities: DeviceCapabilitiesInfo,
    #[serde(default)]
    pub connection: DeviceConnectionInfo,
    /// `mdns`, `ssdp`, `manual`, `homeassistant`…
    #[serde(default)]
    pub discovery: String,
    #[serde(default)]
    pub maturity: String,
    #[serde(default)]
    pub linked_zone_ids: Vec<String>,
}

impl DeviceInfo {
    /// `Vendor Model`, without repeating a vendor the model name already carries.
    pub fn vendor_model(&self) -> String {
        if self
            .model
            .to_lowercase()
            .starts_with(&self.vendor.to_lowercase())
        {
            self.model.clone()
        } else {
            format!("{} {}", self.vendor, self.model)
        }
    }

    /// The current input's user-visible name, falling back to its protocol code.
    pub fn input_label(&self) -> Option<String> {
        let current = self.input.as_deref()?;
        Some(
            self.inputs
                .iter()
                .find(|input| input.id == current && !input.name.is_empty())
                .map(|input| input.name.clone())
                .unwrap_or_else(|| current.to_string()),
        )
    }

    /// The volume as `value unit`, in the device's own scale, or `None` until read.
    pub fn volume_label(&self) -> Option<String> {
        let value = self.volume.value?;
        let text = match self.volume.scale.as_str() {
            "decibel" => format!("{value:.1} dB"),
            "percentage" => format!("{value:.0}%"),
            "linear" => format!("{value:.2} (linear)"),
            "steps" => format!("{value:.0} (steps)"),
            _ => format!("{value}"),
        };
        Some(if self.volume.is_muted == Some(true) {
            format!("{text}, muted")
        } else {
            text
        })
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct DeviceLinkInfo {
    pub zone_id: String,
    #[serde(default)]
    pub zone_name: Option<String>,
    /// False when the provider is not currently publishing the zone.
    #[serde(default = "default_true")]
    pub zone_present: bool,
    pub device_id: String,
    #[serde(default = "default_true")]
    pub device_present: bool,
    /// The device input this zone arrives on, when the user named one. Data only: nothing
    /// switches to it automatically.
    #[serde(default)]
    pub source_id: Option<String>,
}

/// Whether `device-links.json` can be written (a parse failure never overwrites it).
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct LinkStoreInfo {
    #[serde(default = "default_true")]
    pub writable: bool,
    #[serde(default)]
    pub detail: Option<String>,
}

impl Default for LinkStoreInfo {
    fn default() -> Self {
        Self {
            writable: true,
            detail: None,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct DeviceInventory {
    #[serde(default)]
    pub devices: Vec<DeviceInfo>,
    #[serde(default)]
    pub links: Vec<DeviceLinkInfo>,
    #[serde(default)]
    pub link_store: LinkStoreInfo,
    #[serde(default)]
    pub mismatch_recording: bool,
    #[serde(default)]
    pub mismatch_counts: std::collections::HashMap<String, usize>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct ReportSectionInfo {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub lines: Vec<String>,
    #[serde(default)]
    pub included_by_default: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct MismatchReportInfo {
    pub title: String,
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default)]
    pub sections: Vec<ReportSectionInfo>,
    #[serde(default)]
    pub redactions: Vec<String>,
    #[serde(default)]
    pub anomaly_count: usize,
    #[serde(default)]
    pub evidence: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct MismatchPreview {
    pub report: MismatchReportInfo,
    #[serde(default)]
    pub included_sections: Vec<String>,
    #[serde(default)]
    pub markdown: String,
    #[serde(default)]
    pub issue_url: String,
    #[serde(default)]
    pub omitted_from_link: Vec<String>,
    #[serde(default)]
    pub search_url: String,
    #[serde(default)]
    pub bundle_url: String,
    #[serde(default)]
    pub note: String,
}

/// `GET /devices/{id}/report`. `include` is `None` for the server's defaults, or the exact
/// section ids to include (an empty slice means none).
pub async fn fetch_device_report(
    device_id: &str,
    include: Option<&[String]>,
) -> Result<MismatchPreview, String> {
    let url = match include {
        Some(ids) => format!("/devices/{device_id}/report?include={}", ids.join(",")),
        None => format!("/devices/{device_id}/report"),
    };
    fetch_json(&url).await
}

/// `POST /devices/link`: the zone's volume becomes the device's from here on.
pub async fn link_device(
    zone_id: &str,
    device_id: &str,
    source_id: Option<&str>,
) -> Result<(), String> {
    #[derive(Serialize)]
    struct Body<'a> {
        zone_id: &'a str,
        device_id: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        source_id: Option<&'a str>,
    }
    post_json_no_response(
        "/devices/link",
        &Body {
            zone_id,
            device_id,
            source_id: source_id.filter(|s| !s.is_empty()),
        },
    )
    .await
}

/// `POST /devices/unlink`: the zone goes back to its provider's own volume (if any).
pub async fn unlink_device(zone_id: &str) -> Result<(), String> {
    post_json_no_response(
        "/devices/unlink",
        &serde_json::json!({ "zone_id": zone_id }),
    )
    .await
}

/// `POST /devices/ceiling`: an optional user maximum in the device's own units; `None` clears it.
pub async fn set_device_ceiling(device_id: &str, ceiling: Option<f32>) -> Result<(), String> {
    post_json_no_response(
        "/devices/ceiling",
        &serde_json::json!({ "device_id": device_id, "ceiling": ceiling }),
    )
    .await
}

/// The server's report of one device command (`POST /devices/control`).
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct DeviceCommandResult {
    /// `confirmed`, or `confirmed_different` when the device applied its own limit.
    #[serde(default)]
    pub confirmation: String,
    #[serde(default)]
    pub sent_volume: Option<f32>,
    /// True when the request was above the maximum and was lowered to it.
    #[serde(default)]
    pub clamped: bool,
    #[serde(default)]
    pub observed: DeviceInfo,
}

/// `POST /devices/control` on a device. `action` is one of `power_on`, `power_off`,
/// `power_toggle`, `select_input` (value: input id), `volume_set` (value: level),
/// `volume_up`/`volume_down` (value: optional magnitude), `mute`, `unmute`.
pub async fn control_device(
    device_id: &str,
    action: &str,
    value: Option<serde_json::Value>,
) -> Result<DeviceCommandResult, String> {
    #[derive(Deserialize)]
    struct Envelope {
        #[serde(default)]
        result: DeviceCommandResult,
    }
    let mut body = serde_json::json!({ "device_id": device_id, "action": action });
    if let Some(value) = value {
        body["value"] = value;
    }
    post_json::<_, Envelope>("/devices/control", &body)
        .await
        .map(|envelope| envelope.result)
}

// =============================================================================
// Client-side fetch helpers (for use in effects/resources)
// =============================================================================

/// Fetch JSON from a URL (client-side only)
#[cfg(target_arch = "wasm32")]
pub async fn fetch_json<T: for<'de> Deserialize<'de>>(url: &str) -> Result<T, String> {
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{Request, RequestInit, Response};

    let window = web_sys::window().ok_or("No window")?;
    let opts = RequestInit::new();
    opts.set_method("GET");

    // Ingress/subpath deployments (#581): every fetch flows through this
    // helper and its POST siblings below, so this is the one place request
    // URLs pick up the runtime base path. Identity in direct mode.
    let url = crate::app::base_path::href(url);
    let request = Request::new_with_str_and_init(&url, &opts).map_err(|e| format!("{:?}", e))?;

    let resp_value = JsFuture::from(window.fetch_with_request(&request))
        .await
        .map_err(|e| format!("{:?}", e))?;

    let resp: Response = resp_value.dyn_into().map_err(|_| "Not a Response")?;

    if !resp.ok() {
        return Err(response_error(resp).await);
    }

    let json = JsFuture::from(resp.json().map_err(|e| format!("{:?}", e))?)
        .await
        .map_err(|e| format!("{:?}", e))?;

    serde_wasm_bindgen::from_value(json).map_err(|e| format!("{:?}", e))
}

/// SSR stub - returns error (should not be called during SSR)
#[cfg(not(target_arch = "wasm32"))]
pub async fn fetch_json<T: for<'de> Deserialize<'de>>(_url: &str) -> Result<T, String> {
    Err("fetch_json is only available in browser".to_string())
}

/// POST JSON to a URL (client-side only)
#[cfg(target_arch = "wasm32")]
async fn request_json<T: Serialize, R: for<'de> Deserialize<'de>>(
    url: &str,
    method: &str,
    body: &T,
) -> Result<R, String> {
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{Headers, Request, RequestInit, Response};

    let window = web_sys::window().ok_or("No window")?;

    let headers = Headers::new().map_err(|e| format!("{:?}", e))?;
    headers
        .set("Content-Type", "application/json")
        .map_err(|e| format!("{:?}", e))?;
    // Attach the double-submit CSRF token from a completed bootstrap (#570).
    // The server's controller-auth middleware requires this header on every
    // non-GET/HEAD request once a session cookie exists -- see
    // `csrf_matches` in `src/api/controller_auth.rs`. Before bootstrap (or
    // when controller auth is off entirely) there is no token to attach and
    // the header is simply omitted.
    if let Some(token) = crate::app::controller_auth::current_csrf_token() {
        headers
            .set("x-uhc-csrf-token", &token)
            .map_err(|e| format!("{:?}", e))?;
    }

    let body_str = serde_json::to_string(body).map_err(|e| e.to_string())?;

    let opts = RequestInit::new();
    opts.set_method(method);
    opts.set_headers(&headers);
    opts.set_body(&wasm_bindgen::JsValue::from_str(&body_str));

    // See the base-path comment in `fetch_json` (#581).
    let url = crate::app::base_path::href(url);
    let request = Request::new_with_str_and_init(&url, &opts).map_err(|e| format!("{:?}", e))?;

    let resp_value = JsFuture::from(window.fetch_with_request(&request))
        .await
        .map_err(|e| format!("{:?}", e))?;

    let resp: Response = resp_value.dyn_into().map_err(|_| "Not a Response")?;

    if !resp.ok() {
        return Err(response_error(resp).await);
    }

    let json = JsFuture::from(resp.json().map_err(|e| format!("{:?}", e))?)
        .await
        .map_err(|e| format!("{:?}", e))?;

    serde_wasm_bindgen::from_value(json).map_err(|e| format!("{:?}", e))
}

/// SSR stub - returns error (should not be called during SSR)
#[cfg(not(target_arch = "wasm32"))]
async fn request_json<T: Serialize, R: for<'de> Deserialize<'de>>(
    _url: &str,
    _method: &str,
    _body: &T,
) -> Result<R, String> {
    Err("post_json is only available in browser".to_string())
}

pub async fn post_json<T: Serialize, R: for<'de> Deserialize<'de>>(
    url: &str,
    body: &T,
) -> Result<R, String> {
    request_json(url, "POST", body).await
}

pub async fn delete_json<R: for<'de> Deserialize<'de>>(url: &str) -> Result<R, String> {
    request_json(url, "DELETE", &serde_json::json!({})).await
}

/// POST JSON without expecting response body
#[cfg(target_arch = "wasm32")]
pub async fn post_json_no_response<T: Serialize>(url: &str, body: &T) -> Result<(), String> {
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{Headers, Request, RequestInit, Response};

    let window = web_sys::window().ok_or("No window")?;

    let headers = Headers::new().map_err(|e| format!("{:?}", e))?;
    headers
        .set("Content-Type", "application/json")
        .map_err(|e| format!("{:?}", e))?;
    // See the matching comment in `post_json` above (#570).
    if let Some(token) = crate::app::controller_auth::current_csrf_token() {
        headers
            .set("x-uhc-csrf-token", &token)
            .map_err(|e| format!("{:?}", e))?;
    }

    let body_str = serde_json::to_string(body).map_err(|e| e.to_string())?;

    let opts = RequestInit::new();
    opts.set_method("POST");
    opts.set_headers(&headers);
    opts.set_body(&wasm_bindgen::JsValue::from_str(&body_str));

    // See the base-path comment in `fetch_json` (#581).
    let url = crate::app::base_path::href(url);
    let request = Request::new_with_str_and_init(&url, &opts).map_err(|e| format!("{:?}", e))?;

    let resp_value = JsFuture::from(window.fetch_with_request(&request))
        .await
        .map_err(|e| format!("{:?}", e))?;

    let resp: Response = resp_value.dyn_into().map_err(|_| "Not a Response")?;
    if !resp.ok() {
        return Err(response_error(resp).await);
    }

    Ok(())
}

#[cfg(target_arch = "wasm32")]
async fn response_error(resp: web_sys::Response) -> String {
    use wasm_bindgen_futures::JsFuture;

    let status = resp.status();
    let body = match resp.text() {
        Ok(text) => JsFuture::from(text)
            .await
            .ok()
            .and_then(|value| value.as_string())
            .unwrap_or_default(),
        Err(_) => String::new(),
    };
    let detail = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|json| {
            json.get("error")
                .and_then(|value| value.as_str())
                .map(ToOwned::to_owned)
        })
        .filter(|message| !message.is_empty())
        .unwrap_or_else(|| {
            if body.is_empty() {
                "Request failed".to_string()
            } else {
                body
            }
        });
    // Route every fetch helper's controller-auth 401 into the bootstrap
    // prompt instead of leaving the caller to render this raw string
    // (#570). This is the single interception point: `fetch_json`,
    // `post_json`, and `post_json_no_response` all funnel their non-ok
    // responses through here.
    if status == 401 && detail == CONTROLLER_UNAUTHORIZED_MESSAGE {
        crate::app::controller_auth::open_bootstrap_prompt();
    }
    format!("HTTP {status}: {detail}")
}

/// SSR stub - returns error (should not be called during SSR)
#[cfg(not(target_arch = "wasm32"))]
pub async fn post_json_no_response<T: Serialize>(_url: &str, _body: &T) -> Result<(), String> {
    Err("post_json_no_response is only available in browser".to_string())
}

#[cfg(test)]
mod roon_connection_tests {
    use super::{CapabilitySettings, RoonStatus};
    use serde_json::json;

    #[test]
    fn an_explicit_session_command_cannot_include_a_server_override() {
        assert!(serde_json::from_value::<CapabilitySettings>(json!({
            "roon_connection": {
                "action": "use_while_waiting", "session_id": "pending", "server": "other"
            }
        }))
        .is_err());
    }

    #[test]
    fn older_roon_responses_do_not_imply_permission_or_a_session() {
        let status: RoonStatus = serde_json::from_value(json!({"connected": true})).unwrap();
        assert!(status.direct.is_none());
        let settings: CapabilitySettings =
            serde_json::from_value(json!({"roon_native_writes": true})).unwrap();
        assert_eq!(
            serde_json::to_value(settings).unwrap(),
            json!({"roon_native_writes": true})
        );
    }
}

#[cfg(test)]
mod mqtt_status_tests {
    use super::MqttStatusResponse;

    fn retrying(last_error: &str) -> MqttStatusResponse {
        MqttStatusResponse {
            configured: true,
            enabled: true,
            // The #607 shape: the task is alive, the broker is not there.
            running: true,
            connection: "connecting".to_string(),
            last_error: Some(last_error.to_string()),
            host: Some("core-mosquitto".to_string()),
            port: Some(1883),
            tls: Some(false),
            ..MqttStatusResponse::default()
        }
    }

    #[test]
    fn running_alone_is_never_read_as_connected() {
        let status = retrying("I/O: failed to lookup address information");
        assert!(status.running);
        assert!(!status.is_connected());
        assert!(status.is_connecting());
    }

    #[test]
    fn an_unknown_host_is_explained_as_a_typo_to_check() {
        let status = retrying(
            "I/O: failed to lookup address information: nodename nor servname provided, or not known",
        );
        assert_eq!(
            status.connection_problem().as_deref(),
            Some("That address could not be found. Check the broker's name for a typo.")
        );
    }

    #[test]
    fn rejected_credentials_are_explained_as_credentials() {
        let status = retrying("Connection refused, return code `NotAuthorized`");
        // Deliberately not the "nothing answered there" branch: the raw
        // text contains "refused" too, and telling the user to check the
        // port when the password is wrong sends them the wrong way.
        assert_eq!(
            status.connection_problem().as_deref(),
            Some("The broker turned us away. Check the username and password.")
        );
    }

    #[test]
    fn a_dead_port_is_explained_as_a_port_or_a_stopped_broker() {
        let status = retrying("I/O: Connection refused (os error 61)");
        assert_eq!(
            status.connection_problem().as_deref(),
            Some("Nothing answered there. Check the port, and that the broker is switched on.")
        );
    }

    #[test]
    fn an_unrecognised_failure_is_passed_through_rather_than_swallowed() {
        let status = retrying("Mqtt state: Invalid state for a given operation");
        assert_eq!(
            status.connection_problem().as_deref(),
            Some("Mqtt state: Invalid state for a given operation")
        );
    }

    /// "Use TLS" ticked against a plain listener on 1883 - the case the
    /// raw "tls handshake eof" never explained.
    #[test]
    fn a_tls_handshake_failure_points_at_the_tls_setting_and_port() {
        let mut status = retrying(
            "TLS: I/O: tls handshake eof — is TLS enabled on this broker? Plain MQTT usually uses port 1883 without TLS",
        );
        status.tls = Some(true);
        assert_eq!(
            status.connection_problem().as_deref(),
            Some(
                "The secure (TLS) handshake failed — is TLS enabled on this broker? \
                 Plain MQTT usually uses port 1883 without TLS."
            )
        );
    }

    #[test]
    fn a_rejected_certificate_is_still_explained_as_a_certificate_problem() {
        let mut status = retrying("TLS: Web Pki: invalid peer certificate: UnknownIssuer");
        status.tls = Some(true);
        assert_eq!(
            status.connection_problem().as_deref(),
            Some(
                "The secure connection was refused. Check the Use TLS setting matches the broker."
            )
        );
    }

    #[test]
    fn a_connected_publisher_reports_no_problem() {
        let mut status = retrying("I/O: Connection refused (os error 61)");
        status.connection = "connected".to_string();
        status.last_error = None;
        assert!(status.is_connected());
        assert_eq!(status.connection_problem(), None);
    }

    /// A server that predates #607 sends no `connection` field. Absent
    /// evidence of a connection must not read as one.
    #[test]
    fn a_status_without_the_field_is_not_treated_as_connected() {
        let status: MqttStatusResponse = serde_json::from_str(
            r#"{"configured":true,"enabled":true,"running":true,"host":"a","port":1883,
                "tls":false,"base_topic":"unified-hifi","discovery_prefix":"homeassistant",
                "has_username":false,"has_password":false}"#,
        )
        .expect("deserialize");
        assert!(status.running);
        assert!(!status.is_connected());
        assert_eq!(status.connection_problem(), None);
    }

    #[test]
    fn the_broker_address_names_the_scheme_and_port() {
        let mut status = retrying("boom");
        assert_eq!(
            status.broker_address().as_deref(),
            Some("mqtt://core-mosquitto:1883")
        );
        status.tls = Some(true);
        status.port = Some(8883);
        assert_eq!(
            status.broker_address().as_deref(),
            Some("mqtts://core-mosquitto:8883")
        );
    }
}

/// Fixture-driven checks for the `/hqplayer/outputs*` wire shape, against the backend's
/// published contract (`unified_hifi_control::adapters::hqplayer::outputs`). The GET fixture below
/// is the contract's own worked wire example verbatim, so this is a genuine contract regression
/// test, not a self-consistency check: if the backend's serialization drifts from that example,
/// this fails.
#[cfg(test)]
mod hqp_output_contract_tests {
    use super::{
        HqpOutputAction, HqpOutputAvailability, HqpOutputAvailabilityOrUnknown,
        HqpOutputCommandRequest, HqpOutputProjection,
    };

    /// Verbatim from the backend contract's GET wire example (available, forwarding session).
    const AVAILABLE_FORWARDING_PROJECTION: &str = r#"{"zone_id":"hqplayer:living","instance":"living","source_epoch":3,"aggregate_revision":418,
 "output_revision":12,"route_generation":7,"availability":"available",
 "relay":{"enabled":true,"adapter_name":"HiPhi Router","virtual_device_id":"hiphi:router",
          "bind":"127.0.0.1:43210","hqp_allow":[],"discovery_interface":null},
 "routes":[{"route_id":"9a1c","name":"Chosen NAA","host":"192.0.2.30","port":43210,"device_id":"hw:CARD=A,DEV=0","imported_from":null}],
 "selected_route_id":"9a1c",
 "desired_destination":{"host":"192.0.2.30","port":43210,"device_id":"hw:CARD=A,DEV=0"},
 "observed_forwarding_destination":{"host":"192.0.2.30","port":43210,"device_id":"hw:CARD=A,DEV=0"},
 "session":{"session_id":4,"route_id":"9a1c","route_generation":7,"state":"forwarding","peer":"127.0.0.1:50122",
            "connected_at":1789390000,"bytes_to_naa":880212,"bytes_from_naa":4096,"initialized":true,"started":true,"current_stream_audio_bytes":819200},
 "discovery":null,
 "dac_observations":[{"host":"192.0.2.30","port":43210,"observed_at":1789389990,"session_id":4,"provenance":"relayed-getdevices",
                      "devices":[{"id":"hw:CARD=A,DEV=0","description":"DAC A"}]}],
 "native":{"transport_state":"2","track":"3","position":"41","position_restored":true},
 "current_operation_id":null,
 "operations":[{"operation_id":"op-17","correlation_id":"ui-8f2","request_fingerprint":"fp","zone_id":"hqplayer:living","action":"select",
   "route_id":"9a1c","phase":"complete","outcome":"complete","source_epoch":3,"output_revision_at_admission":11,"route_generation":7,
   "admitted_at":1789389980,"updated_at":1789389986,"detail":null,
   "evidence":{"native_state_before":"2","native_stop_verified":true,"session_id":4,"initialized":true,"started":true,
               "current_stream_audio_bytes":819200,"native_state_after":"2","position_restored":true}}],
 "last_error":null,"observed_at":1789390001}"#;

    /// Verbatim shape for the unavailable child case: last observation retained, session absent.
    const UNAVAILABLE_PROJECTION: &str = r#"{"zone_id":"hqplayer:living","instance":"living","source_epoch":3,"aggregate_revision":420,
 "output_revision":12,"route_generation":7,
 "availability":{"unavailable":{"reason":"relay listener exited: bind refused","since":1789390100}},
 "relay":{"enabled":true,"adapter_name":"HiPhi Router","virtual_device_id":"hiphi:router",
          "bind":"127.0.0.1:43210","hqp_allow":[],"discovery_interface":null},
 "routes":[{"route_id":"9a1c","name":"Chosen NAA","host":"192.0.2.30","port":43210,"device_id":"hw:CARD=A,DEV=0","imported_from":null}],
 "selected_route_id":"9a1c",
 "desired_destination":{"host":"192.0.2.30","port":43210,"device_id":"hw:CARD=A,DEV=0"},
 "observed_forwarding_destination":null,
 "session":null,
 "discovery":null,
 "dac_observations":[{"host":"192.0.2.30","port":43210,"observed_at":1789389990,"session_id":4,"provenance":"relayed-getdevices",
                      "devices":[{"id":"hw:CARD=A,DEV=0","description":"DAC A"}]}],
 "native":{"transport_state":null,"track":null,"position":null,"position_restored":null},
 "current_operation_id":null,"operations":[],
 "last_error":null,"observed_at":1789390101}"#;

    #[test]
    fn the_contracts_own_wire_example_deserializes_and_confirms_audio() {
        let projection: HqpOutputProjection =
            serde_json::from_str(AVAILABLE_FORWARDING_PROJECTION).unwrap();
        assert!(projection.is_well_formed());
        assert_eq!(
            projection.availability(),
            Some(&HqpOutputAvailability::Available)
        );
        assert_eq!(projection.output_revision, 12);
        assert_eq!(projection.aggregate_revision, 418);
        assert_ne!(
            projection.output_revision, projection.aggregate_revision,
            "these are different counters in the same fixture; a test that conflated them \
             would not catch a real regression"
        );

        let session = projection.session.as_ref().expect("session present");
        assert_eq!(session.state, "forwarding");
        assert_eq!(session.route_generation, projection.route_generation);
        assert!(session.started);
        assert!(session.current_stream_audio_bytes > 0);

        let op = &projection.operations[0];
        assert!(
            op.confirms_audio(),
            "the fixture's completed select operation recorded started + positive bytes"
        );
    }

    #[test]
    fn unavailable_projection_retains_last_observation_and_reports_no_session() {
        let projection: HqpOutputProjection = serde_json::from_str(UNAVAILABLE_PROJECTION).unwrap();
        assert!(projection.is_well_formed());
        match projection.availability() {
            Some(HqpOutputAvailability::Unavailable { reason, since }) => {
                assert_eq!(reason, "relay listener exited: bind refused");
                assert_eq!(*since, 1789390100);
            }
            other => panic!("expected Unavailable, got {other:?}"),
        }
        assert!(
            !projection.routes.is_empty(),
            "unavailable must retain the last observed routes, not report an empty inventory"
        );
        assert!(
            projection.session.is_none(),
            "no session should be claimed while the relay is unavailable"
        );
    }

    #[test]
    fn an_empty_response_body_fails_to_deserialize_rather_than_being_silently_accepted() {
        // `zone_id`, `instance`, the revision counters, `availability`, `relay`, `native` and
        // `observed_at` are all required (no `Option`, no `#[serde(default)]`) precisely so a
        // malformed or empty `{}` body cannot be parsed at all, let alone accepted as an
        // "available, empty inventory" projection.
        let result: Result<HqpOutputProjection, _> = serde_json::from_str("{}");
        assert!(
            result.is_err(),
            "an empty body must fail to deserialize, not silently produce a permissive default"
        );
    }

    #[test]
    fn is_well_formed_rejects_an_unrecognized_availability_shape() {
        // Every other required field is present and valid; only `availability` is garbled (not
        // one of "disabled"/"available"/{"unavailable":{...}}). This must still parse (so the UI
        // can render *something*) but must not be read as a real, actionable projection.
        let body = r#"{"zone_id":"hqplayer:living","instance":"living","source_epoch":1,
 "aggregate_revision":1,"output_revision":1,"route_generation":1,"availability":"garbage",
 "relay":{"enabled":false,"adapter_name":"x","virtual_device_id":"x","bind":null,"hqp_allow":[],"discovery_interface":null},
 "native":{"transport_state":null,"track":null,"position":null,"position_restored":null},
 "observed_at":1}"#;
        let projection: HqpOutputProjection = serde_json::from_str(body).unwrap();
        assert!(
            !projection.is_well_formed(),
            "an unrecognized availability shape must not be treated as a real projection"
        );
        assert_eq!(projection.availability(), None);
    }

    #[test]
    fn unknown_endpoint_absence_is_distinct_from_an_observed_empty_device_list() {
        let projection: HqpOutputProjection =
            serde_json::from_str(AVAILABLE_FORWARDING_PROJECTION).unwrap();
        // The fixture's only dac_observations entry is for 192.0.2.30:43210. A different
        // endpoint (e.g. a route the operator just added) has no entry at all here, which is the
        // "unknown" state — never enumerated — distinct from an entry with `devices: []`.
        let known_endpoint = projection
            .dac_observations
            .iter()
            .find(|obs| obs.host == "192.0.2.30" && obs.port == 43210);
        assert!(known_endpoint.is_some());
        assert!(!known_endpoint.unwrap().devices.is_empty());

        let unknown_endpoint = projection
            .dac_observations
            .iter()
            .find(|obs| obs.host == "10.0.0.9" && obs.port == 43210);
        assert!(
            unknown_endpoint.is_none(),
            "an endpoint that was never relay-authenticated must have no entry at all"
        );
    }

    #[test]
    fn select_command_requires_both_epoch_and_revision_expectations() {
        let command = HqpOutputCommandRequest {
            zone_id: "hqplayer:living".to_string(),
            correlation_id: Some("ui-8f3".to_string()),
            expected_source_epoch: Some(3),
            expected_output_revision: Some(12),
            action: HqpOutputAction::Select {
                route_id: "b77e".to_string(),
            },
        };
        assert!(command.action.requires_expectations());
        let json = serde_json::to_value(&command).unwrap();
        assert_eq!(json["action"], "select");
        assert_eq!(json["zone_id"], "hqplayer:living");
        assert_eq!(json["route_id"], "b77e");
        assert_eq!(json["expected_source_epoch"], 3);
        assert_eq!(json["expected_output_revision"], 12);
    }

    #[test]
    fn stop_and_discover_do_not_require_expectations_and_carry_no_route_target() {
        assert!(!HqpOutputAction::Stop.requires_expectations());
        assert!(!HqpOutputAction::Discover.requires_expectations());

        let command = HqpOutputCommandRequest {
            zone_id: "hqplayer:living".to_string(),
            correlation_id: Some("ui-8f4".to_string()),
            expected_source_epoch: None,
            expected_output_revision: None,
            action: HqpOutputAction::Stop,
        };
        let json = serde_json::to_value(&command).unwrap();
        assert_eq!(json["action"], "stop");
        assert_eq!(json["zone_id"], "hqplayer:living");
        assert!(
            json.get("route_id").is_none(),
            "a stop payload that could carry a stale route_id is exactly the kind of shape bug \
             that could reintroduce a native-controller race"
        );
    }

    #[test]
    fn availability_or_unknown_defaults_to_unknown_not_available() {
        assert_eq!(
            super::HqpOutputAvailabilityOrUnknown::default(),
            HqpOutputAvailabilityOrUnknown::Unknown(serde_json::Value::Null)
        );
    }
}
