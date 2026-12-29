//! MCP contract test harness (issue #394).
//!
//! Pins the MCP surface exactly as it is today so later PRs in epic #392 can be
//! shown to be additive rather than merely claimed to be.
//!
//! # What is pinned, and how
//!
//! Two layers, deliberately:
//!
//! 1. **Wire-level snapshots** driven through the real Axum `/mcp` route via
//!    `tower::ServiceExt::oneshot`. These capture the bytes an MCP client
//!    actually receives for `server/discover` and `tools/list`, including the
//!    settings-based HQPlayer tool filtering. They exercise `create_mcp_extension`,
//!    the streamable-HTTP transport, and the `ServerHandler` impl — i.e. every
//!    layer a refactor could disturb. Committed fixtures:
//!      - `tests/fixtures/mcp_tools.json`      (`tools/list`, HQPlayer enabled)
//!      - `tests/fixtures/mcp_discover.json` (discovery result)
//!
//! 2. **In-process assertions** over `unified_hifi_control::mcp` for things a
//!    snapshot cannot express: JSON Schema structural validity, the documented
//!    parameter inventory, the no-orphan-field guardrail, and zone routing.
//!
//! # Regenerating fixtures
//!
//! ```sh
//! UPDATE_MCP_FIXTURES=1 cargo test --test mcp_contract
//! ```
//!
//! Regenerate only when the change to the MCP surface is intended and approved.
//! A fixture diff on an "additive only" PR is a bug report, not a chore.

mod mock_servers;
#[path = "mock_servers/roon_native/queue.rs"]
mod queue_peer;
#[path = "mcp_contract/queue_simulation.rs"]
mod queue_simulation;
#[path = "mock_servers/roon_native.rs"]
mod roon_native;

use axum::{
    body::Body,
    extract::State,
    http::{header, HeaderMap, Method, Request},
    response::IntoResponse,
    routing::{delete, get, post},
    Json, Router,
};
use serde_json::{json, Value};
use std::time::Duration;
use std::{
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

use unified_hifi_control::adapters::hqplayer::{HqpInstanceManager, HqpZoneLinkService};
use unified_hifi_control::adapters::lms::{
    create_lms_adapters_with_runtime, LmsAdapter, LmsRuntimeBridge,
};
use unified_hifi_control::adapters::musicassistant::{MusicAssistantAdapter, MusicAssistantConfig};
use unified_hifi_control::adapters::openhome::OpenHomeAdapter;
use unified_hifi_control::adapters::roon::RoonAdapter;
use unified_hifi_control::adapters::upnp::UPnPAdapter;
use unified_hifi_control::adapters::Startable;
use unified_hifi_control::aggregator::ZoneAggregator;
use unified_hifi_control::api::AppState;
use unified_hifi_control::bus::create_bus;
use unified_hifi_control::bus::runtime::build_runtime;
use unified_hifi_control::coordinator::AdapterCoordinator;
use unified_hifi_control::knobs::KnobStore;
use unified_hifi_control::mcp;
use unified_hifi_control::mcp::refs::RefTarget;
use unified_hifi_control::mcp::types::{
    McpHqpOptions, McpHqpSelection, McpPipelineStatus, McpPlayResult, McpSearchResult,
};

use mock_servers::{MockHqpServer, MockLmsServer, MockOpenHomeDevice, MockUpnpRenderer};

// =============================================================================
// Fixture plumbing
// =============================================================================

const MCP_SESSION_ID_HEADER: &str = "mcp-session-id";

/// Exact current protocol used on every request; obsolete versions are refused.
const SERVER_PROTOCOL_VERSION: &str = "2026-07-28";

fn fixture_path(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

/// Compare `actual` against a committed fixture, or rewrite the fixture when
/// `UPDATE_MCP_FIXTURES=1`.
fn assert_matches_fixture(name: &str, actual: &Value) {
    let path = fixture_path(name);
    let rendered = format!(
        "{}\n",
        serde_json::to_string_pretty(actual).expect("fixture value must serialize")
    );

    if std::env::var("UPDATE_MCP_FIXTURES").as_deref() == Ok("1") {
        std::fs::create_dir_all(path.parent().expect("fixture dir")).expect("create fixture dir");
        std::fs::write(&path, &rendered).expect("write fixture");
        eprintln!("updated fixture: {}", path.display());
        return;
    }

    let expected = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "missing fixture {}: {e}\n\
             Generate it with: UPDATE_MCP_FIXTURES=1 cargo test --test mcp_contract",
            path.display()
        )
    });

    if expected != rendered {
        // Point at the first differing line; a 400-line JSON diff is unreadable.
        let first_diff = expected
            .lines()
            .zip(rendered.lines())
            .enumerate()
            .find(|(_, (a, b))| a != b)
            .map(|(i, (a, b))| format!("line {}:\n  fixture: {a}\n  actual:  {b}", i + 1))
            .unwrap_or_else(|| "line counts differ".to_string());

        panic!(
            "MCP contract drift in {}\n\n{first_diff}\n\n\
             The MCP surface changed. If that was intentional AND approved, regenerate with:\n\
             \x20 UPDATE_MCP_FIXTURES=1 cargo test --test mcp_contract\n\
             Otherwise this is the bug: epic #392 is additive-only.",
            path.display()
        );
    }
}

/// Scoped env var override. `std::env::set_var` is process-global, so every
/// test that uses this must be `#[serial_test::serial(uhc_config_dir)]`.
struct EnvGuard {
    key: &'static str,
    previous: Option<String>,
}

impl EnvGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let previous = std::env::var(key).ok();
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(v) => std::env::set_var(self.key, v),
            None => std::env::remove_var(self.key),
        }
    }
}

/// A config dir containing exactly the app settings we want, so
/// `load_app_settings()` is deterministic instead of reading the developer's
/// real `~/.config`.
struct SettingsFixture {
    _dir: tempfile::TempDir,
    _guard: EnvGuard,
}

impl SettingsFixture {
    fn with_hqplayer(enabled: bool) -> Self {
        Self::new(enabled, &[])
    }

    /// Settings with a populated per-zone hide list, for the MCP visibility contract.
    fn with_hidden_zones(hidden: &[&str]) -> Self {
        Self::new(true, hidden)
    }

    fn new(enabled: bool, hidden_zones: &[&str]) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let settings = json!({
            "hide_knobs_page": false,
            "hide_hqp_page": false,
            "hide_lms_page": false,
            "hidden_zones": hidden_zones,
            "adapters": {
                "roon": true,
                "upnp": true,
                "openhome": true,
                "lms": true,
                "hqplayer": enabled,
            }
        });
        std::fs::write(
            dir.path().join("app-settings.json"),
            serde_json::to_vec_pretty(&settings).expect("serialize settings"),
        )
        .expect("write settings");

        let guard = EnvGuard::set("UHC_CONFIG_DIR", &dir.path().to_string_lossy());
        Self {
            _dir: dir,
            _guard: guard,
        }
    }
}

// =============================================================================
// Test app
// =============================================================================

/// Disconnected adapters, no network. Overridable so mock-server round-trip
/// tests can substitute a configured adapter.
struct TestApp {
    router: Router,
}

async fn build_state(lms: Option<Arc<LmsAdapter>>) -> AppState {
    build_state_with_bus(create_bus(), lms, None).await
}

async fn build_state_with_bus(
    bus: unified_hifi_control::bus::SharedBus,
    lms: Option<Arc<LmsAdapter>>,
    roon: Option<Arc<RoonAdapter>>,
) -> AppState {
    let roon = roon.unwrap_or_else(|| Arc::new(RoonAdapter::new_disconnected(bus.clone())));
    let aggregator = Arc::new(ZoneAggregator::new(bus.clone()));
    state_with_aggregator(bus, lms, roon, aggregator).await
}

async fn state_with_aggregator(
    bus: unified_hifi_control::bus::SharedBus,
    lms: Option<Arc<LmsAdapter>>,
    roon: Arc<RoonAdapter>,
    aggregator: Arc<ZoneAggregator>,
) -> AppState {
    let coordinator = Arc::new(AdapterCoordinator::new(bus.clone()));
    let hqp_instances = Arc::new(HqpInstanceManager::new_with_native_sink(
        bus.clone(),
        aggregator.clone(),
    ));
    let hqplayer = hqp_instances.get_default().await;
    let hqp_zone_links = Arc::new(HqpZoneLinkService::new(hqp_instances.clone()));
    let lms = lms.unwrap_or_else(|| Arc::new(LmsAdapter::new(bus.clone())));
    let openhome = Arc::new(OpenHomeAdapter::new(bus.clone()));
    let upnp = Arc::new(UPnPAdapter::new(bus.clone()));
    let startable_adapters: Vec<Arc<dyn Startable>> =
        vec![roon.clone(), lms.clone(), openhome.clone(), upnp.clone()];

    let state = AppState::new(
        roon.clone(),
        hqplayer,
        hqp_instances,
        hqp_zone_links,
        lms.clone(),
        openhome,
        upnp,
        KnobStore::new(),
        bus,
        aggregator,
        coordinator,
        startable_adapters,
        Instant::now(),
        CancellationToken::new(),
    );
    // Mirror main.rs's unconditional content-library registration
    // (#513/#515): `hifi_zone_group` (#517) dispatches
    // multiroom_status/set_members/ungroup, and `hifi_collections` (#531)
    // dispatches collections_browse/collections_playlists, to Roon and LMS
    // through `AdapterRegistry::library_content` exactly like Music
    // Assistant, so the test harness must expose the same registry entries
    // production wiring does (see `tests/adapter_boundary_lint.rs`).
    state.adapter_registry.register_library("roon", roon).await;
    state.adapter_registry.register_library("lms", lms).await;
    state
}

impl TestApp {
    async fn new() -> Self {
        Self::with_state(build_state(None).await)
    }

    fn with_state(state: AppState) -> Self {
        // The MCP routes and the HTTP mirror for music-action parity.
        let router = Router::new()
            .route(
                "/roon/status",
                get(unified_hifi_control::api::roon_status_handler),
            )
            .route(
                "/api/settings",
                get(unified_hifi_control::api::api_settings_get_handler)
                    .post(unified_hifi_control::api::api_settings_post_handler),
            )
            .route(
                "/api/queue",
                post(unified_hifi_control::api::browse::queue_handler),
            )
            .route(
                "/api/album",
                post(unified_hifi_control::api::browse::album_handler),
            )
            .route(
                "/api/artist",
                post(unified_hifi_control::api::browse::artist_handler),
            )
            .route(
                "/api/favorites",
                post(unified_hifi_control::api::browse::favorites_handler),
            )
            .route(
                "/api/library",
                post(unified_hifi_control::api::browse::library_handler),
            )
            .route(
                "/api/listen_later",
                post(unified_hifi_control::api::browse::listen_later_handler),
            )
            .route(
                "/api/playlist",
                post(unified_hifi_control::api::browse::playlist_handler),
            )
            .route(
                "/api/profiles",
                post(unified_hifi_control::api::browse::profiles_handler),
            )
            .route("/mcp", get(mcp::handle_mcp_get))
            .route("/mcp", post(mcp::handle_mcp_post))
            .route("/mcp", delete(mcp::handle_mcp_delete))
            .layer(mcp::create_mcp_extension(state.clone()))
            .with_state(state);

        Self { router }
    }

    /// Issue a bare GET or DELETE to `/mcp`, as MCP clients do to open the SSE
    /// stream and to tear a session down.
    async fn request(
        &self,
        method: Method,
        session_id: Option<&str>,
    ) -> (axum::http::StatusCode, axum::http::HeaderMap) {
        let mut builder = Request::builder()
            .method(method)
            .uri("/mcp")
            .header(header::ACCEPT, "application/json, text/event-stream");
        if let Some(sid) = session_id {
            builder = builder.header(MCP_SESSION_ID_HEADER, sid);
        }
        let response = self
            .router
            .clone()
            .oneshot(builder.body(Body::empty()).expect("build request"))
            .await
            .expect("mcp route must respond");

        (response.status(), response.headers().clone())
    }

    /// POST a JSON-RPC message to `/mcp` and return `(response headers, parsed result)`.
    ///
    /// `enable_json_response` is false in `create_mcp_extension`, so responses
    /// arrive SSE-framed; the `data:` payload is the JSON-RPC envelope.
    async fn post(&self, mut payload: Value) -> (axum::http::HeaderMap, Option<Value>) {
        let version = payload
            .pointer("/params/_meta/io.modelcontextprotocol~1protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or(SERVER_PROTOCOL_VERSION)
            .to_string();
        let method = payload["method"].as_str().unwrap().to_string();
        let params = payload
            .as_object_mut()
            .unwrap()
            .entry("params")
            .or_insert_with(|| json!({}));
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": version,
            "io.modelcontextprotocol/clientCapabilities": {}
        });
        let mut builder = Request::builder()
            .method(Method::POST)
            .uri("/mcp")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream");
        builder = builder
            .header("MCP-Protocol-Version", &version)
            .header("Mcp-Method", &method);
        if let Some(target) = payload
            .pointer("/params/name")
            .or_else(|| payload.pointer("/params/uri"))
            .and_then(Value::as_str)
        {
            builder = builder.header("Mcp-Name", target);
        }
        let request = builder
            .body(Body::from(payload.to_string()))
            .expect("build request");

        let response = self
            .router
            .clone()
            .oneshot(request)
            .await
            .expect("mcp route must respond");

        let headers = response.headers().clone();
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .expect("read mcp body");
        let body = String::from_utf8_lossy(&body).to_string();

        (headers, parse_sse_json(&body))
    }

    /// Discover the current stateless protocol; there is no initialize handshake.
    async fn discover(&self) -> Value {
        self.discover_with_protocol(SERVER_PROTOCOL_VERSION).await
    }

    async fn discover_with_protocol(&self, protocol_version: &str) -> Value {
        let (headers, response) = self
            .post(json!({
                "jsonrpc": "2.0", "id": 1, "method": "server/discover",
                "params": {"_meta": {"io.modelcontextprotocol/protocolVersion": protocol_version}}
            }))
            .await;
        assert!(
            headers.get(MCP_SESSION_ID_HEADER).is_none(),
            "stateless responses must not mint a session"
        );
        let response = response.expect("server/discover response");
        response["result"].clone()
    }

    /// `tools/list` without a handshake.
    async fn list_tools(&self) -> Value {
        let (_, response) = self
            .post(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }))
            .await;
        let response = response.expect("tools/list must return a JSON-RPC response");
        response
            .get("result")
            .cloned()
            .unwrap_or_else(|| panic!("tools/list returned no result: {response}"))
    }

    /// `tools/call` without a handshake. Returns the `result` object.
    async fn call_tool(&self, name: &str, arguments: Value) -> Value {
        let (_, response) = self
            .post(json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": name, "arguments": arguments }
            }))
            .await;
        let response = response.expect("tools/call must return a JSON-RPC response");
        response
            .get("result")
            .cloned()
            .unwrap_or_else(|| panic!("tools/call {name} returned no result: {response}"))
    }

    /// `resources/list` without a handshake. Returns the `result`
    /// object.
    async fn list_resources(&self) -> Value {
        let (_, response) = self
            .post(json!({ "jsonrpc": "2.0", "id": 20, "method": "resources/list", "params": {} }))
            .await;
        let response = response.expect("resources/list must return a JSON-RPC response");
        response
            .get("result")
            .cloned()
            .unwrap_or_else(|| panic!("resources/list returned no result: {response}"))
    }

    /// `resources/read` without a handshake. Returns the full
    /// JSON-RPC response (not just `result`), so a caller can inspect `error`
    /// for the unknown/stale-uri cases without a separate code path.
    async fn read_resource(&self, uri: &str) -> Value {
        let (_, response) = self
            .post(json!({
                "jsonrpc": "2.0", "id": 21, "method": "resources/read",
                "params": { "uri": uri }
            }))
            .await;
        response.expect("resources/read must return a JSON-RPC response")
    }
}

/// Extract the first `data:` payload from an SSE body, or parse the body as
/// plain JSON if the transport ever switches to `enable_json_response`.
fn parse_sse_json(body: &str) -> Option<Value> {
    for line in body.lines() {
        if let Some(data) = line.strip_prefix("data:") {
            return serde_json::from_str(data.trim()).ok();
        }
    }
    serde_json::from_str(body).ok()
}

/// The concatenated text content of a `tools/call` result.
fn result_text(result: &Value) -> String {
    result
        .get("content")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

// =============================================================================
// 1. tools/list snapshot
// =============================================================================

/// Each tool's contract — description, input schema, annotation hints — pinned
/// against the committed fixture.
///
/// # Why the fixture is keyed by tool name rather than being the raw array
///
/// Epic #392 is additive-only, so the guardrail has to distinguish two things
/// that a positional array conflates:
///
/// - a tool was **added** — permitted, and should read as a purely additive diff
/// - an existing tool's description or schema **changed** — forbidden, and should
///   read as a loud modification
///
/// Keyed by name, adding a tool adds one key and leaves every existing key byte
/// identical. As an array, appending a tool is also additive, but #399 and #400
/// land in parallel by the epic's own plan and each appends one — so whichever
/// merges second would face a conflict plus a mandatory regeneration, which is
/// exactly how reflexive `UPDATE_MCP_FIXTURES=1` becomes a habit.
///
/// Advertised **order** is pinned separately, in
/// [`tools_list_order_is_pinned`], so order and content fail independently.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn music_actions_require_a_visible_target() {
    let _settings = SettingsFixture::with_hqplayer(false);
    let app = TestApp::new().await;
    let result = app
        .call_tool(
            "hifi_album",
            serde_json::json!({"zone_id":"roon:missing","action":"versions","ref":"opaque"}),
        )
        .await;
    assert_eq!(
        result["structuredContent"]["outcome"], "invalid",
        "{result}"
    );
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn native_permission_survives_settings_roundtrip() {
    use unified_hifi_control::api::AppSettings;
    let settings: AppSettings =
        serde_json::from_value(json!({"capabilities":{"roon_native_writes":true}})).unwrap();
    assert_eq!(
        serde_json::to_value(settings).unwrap()["capabilities"]["roon_native_writes"],
        true
    );
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn tools_list_matches_fixture() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    let result = app.list_tools().await;
    let tools = result
        .get("tools")
        .and_then(Value::as_array)
        .expect("tools/list result must contain a tools array");

    assert_eq!(
        tools.len(),
        32,
        "expected 32 tools with HQPlayer enabled, got {}: {:?}",
        tools.len(),
        tool_names(tools)
    );

    let mut by_name = serde_json::Map::new();
    for tool in tools {
        let name = tool
            .get("name")
            .and_then(Value::as_str)
            .expect("every tool must have a name")
            .to_string();
        // The name is the key, so drop it from the value: otherwise renaming a
        // tool would show up as one added key and one removed key with identical
        // bodies, which reads as additive when it is not.
        let mut body = tool.clone();
        body.as_object_mut()
            .expect("tool must be an object")
            .remove("name");
        assert!(
            by_name.insert(name.clone(), body).is_none(),
            "duplicate tool name in tools/list: {name}"
        );
    }

    let spotify = &by_name["hifi_spotify"];
    let description = spotify["description"].as_str().unwrap();
    assert!(description.contains("Extended Quota"));
    assert!(description.contains("UHC_SPOTIFY_QUOTA_MODE=extended"));
    let extended = spotify["inputSchema"]["properties"]["action"]["description"]
        .as_str()
        .unwrap()
        .split_once("extended mode:")
        .expect("Spotify must distinguish extended-only actions")
        .1;
    let contract: Value =
        serde_json::from_str(include_str!("fixtures/spotify/web_api_2026_contract.json")).unwrap();
    for action in contract["removed_development_mode_browse_actions"]
        .as_array()
        .unwrap()
    {
        let action = action.as_str().unwrap();
        assert!(
            extended.split([',', '.']).any(|s| s.trim() == action),
            "{action}"
        );
    }

    assert_matches_fixture("mcp_tools.json", &Value::Object(by_name));
}

/// The order `tools/list` advertises, pinned separately from tool content.
///
/// Order is part of the wire payload and models do weight earlier tools, so it is
/// worth pinning — but a reordering and a description change are different bugs
/// and should not fail the same assertion.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn tools_list_order_is_pinned() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    let result = app.list_tools().await;
    let tools = result
        .get("tools")
        .and_then(Value::as_array)
        .expect("tools array");

    assert_eq!(
        tool_names(tools),
        vec![
            "hifi_zones",
            "hifi_now_playing",
            "hifi_control",
            "hifi_search",
            "hifi_play",
            "hifi_status",
            "hifi_hqplayer_status",
            "hifi_hqplayer_profiles",
            "hifi_hqplayer_load_profile",
            "hifi_hqplayer_set_pipeline",
            // Appended by #398. Every line above it is untouched, which is what
            // makes the diff additive.
            "hifi_capabilities",
            // Appended by #396.
            "hifi_play_ref",
            "hifi_queue",
            "hifi_spotify",
            "hifi_apple_music",
            "hifi_collections",
            "hifi_zone_group",
            "hifi_hqplayer_outputs",
            "hifi_hqplayer_output_control",
            "hifi_music_details",
            "hifi_devices",
            "hifi_listening_history",
            "hifi_album",
            "hifi_artist",
            "hifi_library",
            "hifi_favorites",
            "hifi_listen_later",
            "hifi_playlist",
            "hifi_profiles",
            "hifi_zone_metadata",
            "hifi_roon_connection",
            "hifi_admin",
        ],
        "tools/list order follows the tool_box! list in src/mcp/tools/mod.rs. \
         APPEND new tools rather than inserting, so this assertion grows by one \
         line instead of shifting."
    );
}

fn tool_names(tools: &[Value]) -> Vec<String> {
    tools
        .iter()
        .filter_map(|t| t.get("name").and_then(Value::as_str))
        .map(str::to_string)
        .collect()
}

/// The settings-based HQPlayer filter in `handle_list_tools_request` is part of
/// the contract: with the adapter disabled, the four `hifi_hqplayer_*` tools
/// must not be advertised, and nothing else may change.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn hqplayer_tools_filtered_when_adapter_disabled() {
    let _settings = SettingsFixture::with_hqplayer(false);
    let app = TestApp::new().await;

    let result = app.list_tools().await;
    let tools = result
        .get("tools")
        .and_then(Value::as_array)
        .expect("tools array");
    let names = tool_names(tools);

    assert_eq!(
        names,
        vec![
            "hifi_zones",
            "hifi_now_playing",
            "hifi_control",
            "hifi_search",
            "hifi_play",
            "hifi_status",
            "hifi_capabilities",
            "hifi_play_ref",
            "hifi_queue",
            "hifi_spotify",
            "hifi_apple_music",
            "hifi_collections",
            "hifi_zone_group",
            "hifi_music_details",
            "hifi_devices",
            "hifi_listening_history",
            "hifi_album",
            "hifi_artist",
            "hifi_library",
            "hifi_favorites",
            "hifi_listen_later",
            "hifi_playlist",
            "hifi_profiles",
            "hifi_zone_metadata",
            "hifi_roon_connection",
            "hifi_admin",
        ],
        "HQPlayer disabled must yield exactly the non-HQPlayer tools, in order"
    );
}

// =============================================================================
// 2. Discovery snapshot
// =============================================================================

/// The discovery result — server info, declared capabilities, instructions,
/// and protocol version — must match the committed fixture.
///
/// `serverInfo.version` comes from `CARGO_PKG_VERSION`, which release builds
/// inject from the git tag, so it is redacted in the fixture and asserted
/// separately.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn discover_result_matches_fixture() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    let mut result = app.discover().await;

    let version = result
        .pointer("/_meta/io.modelcontextprotocol~1serverInfo/version")
        .and_then(Value::as_str)
        .expect("serverInfo.version must be present")
        .to_string();
    assert_eq!(
        version,
        env!("CARGO_PKG_VERSION"),
        "serverInfo.version must be the crate version"
    );
    *result
        .pointer_mut("/_meta/io.modelcontextprotocol~1serverInfo/version")
        .expect("serverInfo.version") = json!("<CARGO_PKG_VERSION>");

    assert_matches_fixture("mcp_discover.json", &result);
}

/// Pin the current protocol and the capabilities production advertises.
#[test]
fn declared_protocol_version_and_capabilities_are_pinned() {
    let details = mcp::server_details();

    assert_eq!(
        rust_mcp_sdk::schema::LATEST_PROTOCOL_VERSION,
        SERVER_PROTOCOL_VERSION
    );

    // Capabilities gate request dispatch in the SDK, so the declared set decides
    // which methods are reachable at all.
    assert!(
        details.capabilities.tools.is_some(),
        "tools capability must be declared"
    );

    // #397: `resources` is now declared, but only the sub-features actually
    // implemented. `listChanged` is wired off the aggregator's own zone-discovery
    // bus events on explicit subscription streams, without event replay. `subscribe` is deliberately omitted —
    // resource-content subscriptions are not implemented, so advertising it would
    // oblige honoring something this server cannot.
    let resources = details
        .capabilities
        .resources
        .as_ref()
        .expect("#397 must declare a resources capability");
    assert_eq!(
        resources.list_changed,
        Some(true),
        "listChanged must be advertised: it is implemented"
    );
    assert_eq!(
        resources.subscribe, None,
        "subscribe must not be advertised: the SDK cannot honor it (no registry, no replay)"
    );
    assert!(
        details.capabilities.prompts.is_none(),
        "no prompts capability is declared today"
    );
    assert!(
        details.capabilities.logging.is_none(),
        "no logging capability is declared today"
    );

    assert_eq!(details.server_info.version, env!("CARGO_PKG_VERSION"));
}

/// Older wire protocols are rejected rather than silently negotiated.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn old_protocol_versions_are_rejected() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;
    for version in ["2024-11-05", "2025-11-25"] {
        let (_, response) = app
            .post(json!({"jsonrpc":"2.0","id":1,"method":"server/discover",
            "params":{"_meta":{"io.modelcontextprotocol/protocolVersion":version}}}))
            .await;
        assert!(response.unwrap().get("error").is_some());
    }
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn stateless_transport_rejects_missing_metadata_and_mismatched_headers() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;
    for (method_header, version_header, meta) in [
        ("tools/list", SERVER_PROTOCOL_VERSION, json!({})),
        (
            "tools/call",
            SERVER_PROTOCOL_VERSION,
            json!({
                "io.modelcontextprotocol/protocolVersion": SERVER_PROTOCOL_VERSION,
                "io.modelcontextprotocol/clientCapabilities": {}
            }),
        ),
        (
            "tools/list",
            "2025-11-25",
            json!({
                "io.modelcontextprotocol/protocolVersion": SERVER_PROTOCOL_VERSION,
                "io.modelcontextprotocol/clientCapabilities": {}
            }),
        ),
    ] {
        let response = app.router.clone().oneshot(Request::builder()
            .method(Method::POST).uri("/mcp")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .header("MCP-Protocol-Version", version_header)
            .header("Mcp-Method", method_header)
            .body(Body::from(json!({"jsonrpc":"2.0","id":99,"method":"tools/list","params":{"_meta":meta}}).to_string()))
            .unwrap()).await.unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::BAD_REQUEST);
    }
}

// =============================================================================
// 3. Input schemas are valid JSON Schema, and document every parameter
// =============================================================================

/// Every parameter each tool accepts, in declaration order, paired with whether
/// it is required. Encoded here rather than derived so that adding, renaming, or
/// changing the optionality of a parameter is a visible edit to this table.
const EXPECTED_TOOL_PARAMS: &[(&str, &[(&str, bool)])] = &[
    ("hifi_zones", &[]),
    // #774 (alpha): playback devices. Only `action` is required; each action
    // names its own required subset and refuses with the parameter it lacks.
    (
        "hifi_devices",
        &[
            ("action", true),
            ("device_id", false),
            ("zone_id", false),
            ("source_id", false),
            ("command", false),
            ("value", false),
            ("input", false),
            ("muted", false),
            ("ceiling", false),
            ("enabled", false),
            ("sections", false),
        ],
    ),
    (
        "hifi_now_playing",
        &[("zone_id", true), ("extended", false)],
    ),
    (
        "hifi_album",
        &[
            ("zone_id", true),
            ("action", true),
            ("ref", false),
            ("profile_id", false),
            ("title", false),
            ("artist", false),
            ("service", false),
            ("language", false),
            ("include_hidden", false),
        ],
    ),
    (
        "hifi_artist",
        &[
            ("zone_id", true),
            ("action", true),
            ("ref", true),
            ("profile_id", false),
        ],
    ),
    (
        "hifi_library",
        &[
            ("zone_id", true),
            ("action", true),
            ("profile_id", false),
            ("ref", false),
            ("terms", false),
            ("title", false),
            ("album", false),
            ("album_artist", false),
            ("filters", false),
            ("sort", false),
            ("offset", false),
            ("limit", false),
        ],
    ),
    (
        "hifi_favorites",
        &[
            ("zone_id", true),
            ("action", true),
            ("profile_id", true),
            ("ref", false),
            ("offset", false),
            ("limit", false),
        ],
    ),
    (
        "hifi_listen_later",
        &[
            ("zone_id", true),
            ("action", true),
            ("profile_id", true),
            ("ref", false),
            ("offset", false),
            ("limit", false),
            ("filter", false),
            ("language", false),
        ],
    ),
    ("hifi_profiles", &[("zone_id", true)]),
    (
        "hifi_playlist",
        &[
            ("zone_id", true),
            ("action", true),
            ("profile_id", false),
            ("playlist_ref", false),
            ("kind", false),
            ("offset", false),
            ("limit", false),
            ("titles", false),
            ("max_tracks", false),
            ("name", false),
            ("track_refs", false),
            ("album_refs", false),
            ("count", false),
            ("items", false),
            ("placement", false),
            ("relative", false),
            ("focus", false),
            ("change", false),
        ],
    ),
    (
        "hifi_zone_metadata",
        &[("zone_id", true), ("action", true), ("metadata", false)],
    ),
    (
        "hifi_listening_history",
        &[
            ("zone_id", false),
            ("provider", false),
            ("start_date", false),
            ("end_date", false),
            ("start_time", false),
            ("end_time", false),
            ("weekdays", false),
            ("timezone", false),
            ("genre", false),
            ("album", false),
            ("artist", false),
            ("recording", false),
            ("group_by", false),
            ("limit", false),
        ],
    ),
    (
        "hifi_music_details",
        &[("zone_id", true), ("language", true)],
    ),
    // #398. Optional: omitting it reports every zone and every provider.
    ("hifi_capabilities", &[("zone_id", false)]),
    (
        "hifi_control",
        &[
            ("zone_id", true),
            ("action", true),
            ("value", false),
            ("seconds", false),
            ("minutes", false),
            ("mode", false),
            ("enabled", false),
        ],
    ),
    (
        "hifi_search",
        &[
            ("query", true),
            ("zone_id", false),
            ("source", false),
            ("profile_id", false),
            ("mode", false),
        ],
    ),
    (
        "hifi_play",
        &[
            ("query", true),
            ("zone_id", true),
            ("source", false),
            ("action", false),
        ],
    ),
    ("hifi_status", &[]),
    (
        "hifi_admin",
        &[
            ("action", true),
            ("setting", false),
            ("enabled", false),
            ("confirm", false),
            ("profile_id", false),
        ],
    ),
    (
        "hifi_roon_connection",
        &[("action", true), ("session_id", false)],
    ),
    ("hifi_hqplayer_status", &[("zone_id", false)]),
    ("hifi_hqplayer_profiles", &[("zone_id", false)]),
    (
        "hifi_hqplayer_load_profile",
        &[("profile", true), ("zone_id", false)],
    ),
    (
        "hifi_hqplayer_set_pipeline",
        &[("setting", true), ("value", true), ("zone_id", false)],
    ),
    // #396. `ref` is required; `zone_id` is required (must match the ref's
    // provider); `action` is optional and defaults to "play".
    (
        "hifi_play_ref",
        &[
            ("ref", true),
            ("zone_id", true),
            ("action", false),
            ("profile_id", false),
            ("kind", false),
            ("album_ref", false),
        ],
    ),
    (
        "hifi_queue",
        &[
            ("zone_id", true),
            ("action", true),
            ("item_id", false),
            ("position", false),
            ("target_zone_id", false),
            ("offset", false),
            ("limit", false),
            ("queue_ref", false),
            ("queue_revision", false),
            ("queue_item_id", false),
            ("queue_item_ids", false),
            ("placement", false),
            ("anchor_item_id", false),
        ],
    ),
    (
        "hifi_spotify",
        &[
            ("action", true),
            ("playlist_id", false),
            ("category_id", false),
            ("name", false),
            ("description", false),
            ("uri", false),
            ("track_id", false),
            ("public", false),
            ("limit", false),
        ],
    ),
    (
        "hifi_apple_music",
        &[
            ("action", true),
            ("id", false),
            ("query", false),
            ("uri", false),
            ("zone_id", false),
            ("name", false),
            ("description", false),
            ("confirm", false),
            ("idempotency_key", false),
            ("limit", false),
            ("offset", false),
            ("items", false),
            ("precondition", false),
            ("signal", false),
            ("rating", false),
            ("reason", false),
            ("source", false),
        ],
    ),
    (
        "hifi_collections",
        &[
            ("zone_id", true),
            ("action", true),
            ("path", false),
            ("location", false),
            ("media_type", false),
            ("service", false),
            ("section", false),
            ("item_ref", false),
            ("profile_id", false),
            ("limit", false),
            ("offset", false),
        ],
    ),
    (
        "hifi_zone_group",
        &[
            ("action", true),
            ("zone_id", false),
            ("leader_zone_id", false),
            ("member_zone_ids", false),
            ("confirm", false),
        ],
    ),
    (
        "hifi_hqplayer_outputs",
        &[("zone_id", true), ("operation_id", false)],
    ),
    (
        "hifi_hqplayer_output_control",
        &[
            ("zone_id", true),
            ("action", true),
            ("correlation_id", false),
            ("expected_source_epoch", false),
            ("expected_output_revision", false),
            ("route_id", false),
            ("name", false),
            ("host", false),
            ("port", false),
            ("device_id", false),
            ("routes_json", false),
            ("preview_id", false),
            ("enabled", false),
            ("bind", false),
            ("hqp_allow", false),
            ("discovery_interface", false),
            ("discovery_port", false),
            ("adapter_name", false),
        ],
    ),
];

/// Keep discovery affordable for clients that send the whole catalog to a model.
/// Budget the typed domains separately so nested smart-playlist filters
/// cannot hide regressions in the original catalog or vice versa.
#[test]
fn tool_catalog_stays_within_the_discovery_budget() {
    let tools = mcp::tools::list_tools(true);
    // Budget the nested DJ schema independently so adding its typed fields
    // doesn't give unrelated tools more room to grow.
    let library = tools.iter().find(|t| t.name == "hifi_library").unwrap();
    let wire = serde_json::to_value(library).unwrap();
    let filters = &wire["inputSchema"]["properties"]["filters"];
    assert!(filters.is_object());
    let filter_bytes = serde_json::to_vec(filters).unwrap().len();
    assert!(
        filter_bytes <= 1800,
        "library filters: {filter_bytes} bytes exceeds 1800"
    );
    // Keep the existing playback catalog's ceiling independent of server administration.
    let (admin, playback): (Vec<_>, Vec<_>) = tools.iter().partition(|t| t.name == "hifi_admin");
    let (domains, base): (Vec<_>, Vec<_>) = playback.into_iter().partition(|t| {
        matches!(
            t.name.as_str(),
            "hifi_album"
                | "hifi_artist"
                | "hifi_favorites"
                | "hifi_library"
                | "hifi_listen_later"
                | "hifi_profiles"
                | "hifi_playlist"
        )
    });
    for (group, tools, budget) in [
        ("base with room notes and Roon connection", base, 23_350),
        ("new music domains", domains, 17_000 + filter_bytes),
        ("server administration", admin, 815),
    ] {
        let bytes = serde_json::to_vec(&tools).unwrap().len();
        assert!(bytes <= budget, "{group}: {bytes} bytes exceeds {budget}");
    }
}

#[test]
fn zone_metadata_advertises_a_string_valued_object() {
    let tool = mcp::tools::list_tools(false)
        .into_iter()
        .find(|tool| tool.name == "hifi_zone_metadata")
        .expect("room metadata is available without HQPlayer");
    let wire = serde_json::to_value(tool).unwrap();
    let metadata = &wire["inputSchema"]["properties"]["metadata"];
    assert!(
        metadata["type"] == "object"
            || metadata["type"]
                .as_array()
                .is_some_and(|types| types.contains(&json!("object"))),
        "metadata must take a JSON object: {metadata}"
    );
    assert_eq!(metadata["additionalProperties"]["type"], "string");
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn zone_metadata_reads_replaces_and_clears_exact_offline_zones() {
    let _settings = SettingsFixture::with_hqplayer(false);
    let app = TestApp::new().await;

    // Neither zone is in the live aggregator; matching raw IDs do not make them
    // the same room. Each successful call returns only its own stored object.
    for (zone_id, action, metadata, outcome) in [
        ("roon:room", "read", json!({}), "ok"),
        (
            "roon:room",
            "replace",
            json!({"equipment": "speakers", "custom note": "draft"}),
            "accepted",
        ),
        ("lms:room", "read", json!({}), "ok"),
        (
            "lms:room",
            "replace",
            json!({"listening": "near-field"}),
            "accepted",
        ),
        (
            "roon:room",
            "replace",
            json!({"treatment": "curtains"}),
            "accepted",
        ),
        ("roon:room", "read", json!({"treatment": "curtains"}), "ok"),
        ("roon:room", "replace", json!({}), "accepted"),
        ("roon:room", "read", json!({}), "ok"),
        ("lms:room", "read", json!({"listening": "near-field"}), "ok"),
    ] {
        let mut args = json!({"zone_id": zone_id, "action": action});
        if action == "replace" {
            args["metadata"] = metadata.clone();
        }
        let result = app.call_tool("hifi_zone_metadata", args).await;
        let env = &result["structuredContent"];
        let payload = json!({"zone_id": zone_id, "metadata": metadata});
        assert_ne!(result["isError"], true, "{result}");
        assert_eq!(env["outcome"], outcome, "{result}");
        assert_eq!(env["operation"], action);
        assert_eq!(env["scope"]["zone_id"], zone_id);
        assert!(env["params"].get("metadata").is_none());
        assert_eq!(env["data"], payload);
        assert_eq!(
            serde_json::from_str::<Value>(&result_text(&result)).unwrap(),
            payload
        );
    }
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn zone_metadata_rejects_invalid_requests_without_erasing_notes() {
    let _settings = SettingsFixture::with_hqplayer(false);
    let app = TestApp::new().await;
    let zone_id = "roon:room";
    const NOTE: &str = "private room note";
    let at_limit = json!({"x": "é".repeat(2044)});
    assert_eq!(serde_json::to_vec(&at_limit).unwrap().len(), 4096);
    let result = app
        .call_tool(
            "hifi_zone_metadata",
            json!({"zone_id": zone_id, "action": "replace", "metadata": at_limit}),
        )
        .await;
    assert_eq!(
        result["structuredContent"]["outcome"], "accepted",
        "{result}"
    );

    for args in [
        json!({"action": "read"}),
        json!({"zone_id": zone_id}),
        json!({"zone_id": "room", "action": "read"}),
        json!({"zone_id": "roon:", "action": "read"}),
        json!({"zone_id": "other:room", "action": "replace", "metadata": {}}),
        json!({"zone_id": zone_id, "action": "merge", "metadata": {}}),
        json!({"zone_id": zone_id, "action": "replace"}),
        json!({"zone_id": zone_id, "action": "replace", "metadata": null}),
        json!({"zone_id": zone_id, "action": "replace", "metadata": [NOTE]}),
        json!({"zone_id": zone_id, "action": "replace", "metadata": NOTE}),
        json!({"zone_id": zone_id, "action": "replace", "metadata": {"x": 42}}),
        json!({"zone_id": zone_id, "action": "replace", "metadata": {"x": {"note": NOTE}}}),
        json!({"zone_id": zone_id, "action": "replace", "metadata": {"": NOTE}}),
        json!({"zone_id": zone_id, "action": "replace", "metadata": {" padded ": NOTE}}),
        json!({"zone_id": zone_id, "action": "replace", "metadata": {"x": "é".repeat(2045)}}),
    ] {
        let result = app.call_tool("hifi_zone_metadata", args).await;
        let env = &result["structuredContent"];
        assert_eq!(result["isError"], true, "{result}");
        assert_eq!(env["outcome"], "invalid", "{result}");
        assert_eq!(env["refusal"]["reason"], "invalid_parameter", "{result}");
        assert!(env.get("data").is_none());
        assert!(!result.to_string().contains(NOTE), "{result}");
    }

    let result = app
        .call_tool(
            "hifi_zone_metadata",
            json!({"zone_id": zone_id, "action": "read"}),
        )
        .await;
    assert_eq!(result["structuredContent"]["data"]["metadata"], at_limit);
}

#[test]
fn apple_music_precondition_is_an_object_and_preserves_companion_fields() {
    use unified_hifi_control::mcp::tools::HifiAppleMusicTool;

    let precondition = json!({
        "playlist_version": 3,
        "owner_revision": {"owner": "companion-a", "revision": "opaque"}
    });
    let args: HifiAppleMusicTool = serde_json::from_value(json!({
        "action": "playlist_update",
        "precondition": precondition
    }))
    .expect("existing companion precondition object must be accepted");
    assert_eq!(
        serde_json::to_value(args).unwrap()["precondition"],
        precondition
    );
    for invalid in [json!("version-3"), json!(3), json!([]), json!(true)] {
        assert!(
            serde_json::from_value::<HifiAppleMusicTool>(json!({
                "action": "playlist_update", "precondition": invalid
            }))
            .is_err(),
            "precondition must be an object, got {invalid}"
        );
    }
    for args in [
        json!({"action": "library"}),
        json!({"action": "library", "precondition": null}),
    ] {
        assert!(serde_json::from_value::<HifiAppleMusicTool>(args)
            .unwrap()
            .precondition
            .is_none());
    }
    let schema = HifiAppleMusicTool::json_schema();
    let spec = &schema["properties"]["precondition"];
    assert_eq!(spec["type"], json!(["object", "null"]));
    assert_eq!(spec["properties"]["playlist_version"]["type"], "integer");
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn every_input_schema_is_structurally_valid_json_schema() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;
    let result = app.list_tools().await;
    let tools = result
        .get("tools")
        .and_then(Value::as_array)
        .expect("tools array");

    for tool in tools {
        let name = tool
            .get("name")
            .and_then(Value::as_str)
            .expect("tool must have a name");
        let schema = tool
            .get("inputSchema")
            .unwrap_or_else(|| panic!("{name}: missing inputSchema"));

        assert_eq!(
            schema.get("type").and_then(Value::as_str),
            Some("object"),
            "{name}: inputSchema.type must be \"object\""
        );

        let properties = schema
            .get("properties")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();

        for (prop, spec) in &properties {
            let spec = spec
                .as_object()
                .unwrap_or_else(|| panic!("{name}.{prop}: property spec must be an object"));
            // A property is well-formed if it constrains its value somehow.
            assert!(
                spec.contains_key("type")
                    || spec.contains_key("anyOf")
                    || spec.contains_key("oneOf")
                    || spec.contains_key("allOf")
                    || spec.contains_key("$ref")
                    || spec.contains_key("enum"),
                "{name}.{prop}: property must declare type/enum/$ref/anyOf/oneOf/allOf, got {spec:?}"
            );
            // A made-up type such as the SDK's fallback "unknown" can make
            // Gemini reject the entire catalog, even for unrelated tools (#830).
            if let Some(kind) = spec.get("type") {
                const JSON_SCHEMA_TYPES: &[&str] = &[
                    "null", "boolean", "object", "array", "number", "integer", "string",
                ];
                let kinds = match kind {
                    Value::String(_) => vec![kind],
                    Value::Array(kinds) => kinds.iter().collect(),
                    _ => panic!("{name}.{prop}: invalid JSON Schema type {kind}"),
                };
                for kind in kinds {
                    assert!(
                        kind.as_str()
                            .is_some_and(|kind| JSON_SCHEMA_TYPES.contains(&kind)),
                        "{name}.{prop}: unrecognized JSON Schema type {kind}"
                    );
                }
            }
            // Descriptions are what the model reads to fill the parameter in.
            assert!(
                spec.get("description")
                    .and_then(Value::as_str)
                    .is_some_and(|d| !d.trim().is_empty()),
                "{name}.{prop}: every parameter must carry a non-empty description"
            );
        }

        let required: Vec<&str> = schema
            .get("required")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        for req in &required {
            assert!(
                properties.contains_key(*req),
                "{name}: required lists \"{req}\" which is not in properties"
            );
        }

        // Every documented parameter appears, with the documented optionality.
        let expected = EXPECTED_TOOL_PARAMS
            .iter()
            .find(|(t, _)| *t == name)
            .map(|(_, params)| *params)
            .unwrap_or_else(|| {
                panic!("{name}: not listed in EXPECTED_TOOL_PARAMS — add it deliberately")
            });

        let mut actual: Vec<&str> = properties.keys().map(String::as_str).collect();
        actual.sort_unstable();
        let mut expected_names: Vec<&str> = expected.iter().map(|(p, _)| *p).collect();
        expected_names.sort_unstable();
        assert_eq!(
            actual, expected_names,
            "{name}: input schema properties drifted from the documented parameter list"
        );

        for (param, is_required) in expected {
            assert_eq!(
                required.contains(param),
                *is_required,
                "{name}.{param}: required-ness drifted (schema required = {required:?})"
            );
        }
    }
}

/// Tool descriptions are documentation the model reads (AGENTS.md). An empty or
/// missing description makes a tool unusable.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn every_tool_has_a_nonempty_description() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;
    let result = app.list_tools().await;
    let tools = result
        .get("tools")
        .and_then(Value::as_array)
        .expect("tools array");

    for tool in tools {
        let name = tool.get("name").and_then(Value::as_str).unwrap_or("<?>");
        assert!(
            tool.get("description")
                .and_then(Value::as_str)
                .is_some_and(|d| !d.trim().is_empty()),
            "{name}: tool description must be non-empty"
        );
    }
}

// =============================================================================
// 3b. Stateless transport and removed legacy methods
// =============================================================================

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn obsolete_session_headers_do_not_create_state() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;
    let response = app
        .router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/mcp")
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ACCEPT, "application/json, text/event-stream")
                .header("MCP-Protocol-Version", SERVER_PROTOCOL_VERSION)
                .header("Mcp-Method", "tools/list")
                .header(MCP_SESSION_ID_HEADER, "obsolete-session")
                .body(Body::from(
                    json!({"jsonrpc":"2.0","id":99,"method":"tools/list","params":{"_meta":{
            "io.modelcontextprotocol/protocolVersion":SERVER_PROTOCOL_VERSION,
            "io.modelcontextprotocol/clientCapabilities":{}}}})
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    assert!(response.headers().get(MCP_SESSION_ID_HEADER).is_none());
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn get_and_delete_are_not_supported_by_stateless_http() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;
    for method in [Method::GET, Method::DELETE, Method::PATCH] {
        for session in [None, Some("obsolete-session")] {
            assert_eq!(
                app.request(method.clone(), session).await.0,
                axum::http::StatusCode::METHOD_NOT_ALLOWED
            );
        }
    }
}

// =============================================================================
// 4. Capabilities gate: what the server refuses today
// =============================================================================

/// Before #397, `create_mcp_extension` declared only `tools`, and rust-mcp-sdk
/// 0.8.3 gates request dispatch on the *declared* capability before any handler
/// runs (`ServerCapabilities::can_handle_request`, which rejects all five
/// resource methods when `resources.is_none()`). #397 declares `resources`, so
/// the same three methods that used to be refused with a capability error now
/// dispatch to real handlers.
///
/// This is the visible diff #397's PR body calls out: refusal -> success, on the
/// same three methods `tests/mcp_contract.rs` pinned in FOUNDATION (#394). The
/// SDK gate keys only on the *presence* of `resources`; it never inspects
/// `subscribe` or `listChanged`, which is why `resources/templates/list`
/// dispatches too even though no template is ever advertised — see
/// `crate::mcp::resources` for why live enumeration was chosen over templates.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn resource_methods_dispatch_now_that_resources_is_declared() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;
    let init = app.discover().await;

    // Precondition: the declared capability set contains both tools and
    // resources.
    assert!(
        init.pointer("/capabilities/tools").is_some(),
        "tools capability must be declared: {init}"
    );
    assert!(
        init.pointer("/capabilities/resources").is_some(),
        "#397 must declare a resources capability: {init}"
    );

    let (_, list_response) = app
        .post(json!({ "jsonrpc": "2.0", "id": 10, "method": "resources/list", "params": {} }))
        .await;
    let list_response = list_response.expect("resources/list must return a JSON-RPC response");
    assert!(
        list_response.get("error").is_none(),
        "resources/list must no longer be refused: {list_response}"
    );
    assert!(
        list_response
            .pointer("/result/resources")
            .and_then(Value::as_array)
            .is_some(),
        "resources/list must return a resources array: {list_response}"
    );

    let (_, read_response) = app
        .post(json!({
            "jsonrpc": "2.0", "id": 11, "method": "resources/read",
            "params": { "uri": "hifi://zones" }
        }))
        .await;
    let read_response = read_response.expect("resources/read must return a JSON-RPC response");
    assert!(
        read_response.get("error").is_none(),
        "resources/read on a known uri must no longer be refused: {read_response}"
    );
    assert!(
        read_response
            .pointer("/result/contents")
            .and_then(Value::as_array)
            .is_some(),
        "resources/read must return contents: {read_response}"
    );

    // No templates are advertised (#397 chose live enumeration over templates),
    // so this returns an empty list rather than the SDK's generic refusal.
    let (_, templates_response) = app
        .post(json!({ "jsonrpc": "2.0", "id": 12, "method": "resources/templates/list", "params": {} }),
        )
        .await;
    let templates_response =
        templates_response.expect("resources/templates/list must return a JSON-RPC response");
    assert_eq!(
        templates_response.pointer("/result/resourceTemplates"),
        Some(&json!([])),
        "no resource templates are implemented, so this must be an empty list, not an \
         error: {templates_response}"
    );
}

/// `subscribe` is declared absent, and the SDK's own default handler (a plain
/// `method_not_found`) is what actually answers a client that tries anyway —
/// UHC does not claim to implement something the SDK cannot honor (no
/// subscription registry, no replay).
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn resources_subscribe_is_not_advertised_and_not_implemented() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;
    let init = app.discover().await;

    assert!(
        init.pointer("/capabilities/resources/subscribe").is_none(),
        "subscribe must not be advertised: {init}"
    );

    let (_, response) = app
        .post(json!({
            "jsonrpc": "2.0", "id": 13, "method": "resources/subscribe",
            "params": { "uri": "hifi://zones" }
        }))
        .await;
    let response = response.expect("resources/subscribe must return a JSON-RPC response");
    let error = response
        .get("error")
        .unwrap_or_else(|| panic!("resources/subscribe must be refused, got: {response}"));
    assert_eq!(
        error.get("code").and_then(Value::as_i64),
        Some(-32601),
        "expected a plain method-not-found, not a capability-gate error: {error}"
    );
}

// =============================================================================
// 5. Every dispatch arm, and the lookup tables tools/list cannot see
// =============================================================================
//
// `handle_call_tool_request` is one match with ten arms and three pure lookup
// tables inside it. None of that is visible in tools/list: inverting the sign of
// `volume_down`, or dropping the `filternx` alias, would leave every snapshot in
// this file green. So each arm is reached and its observable output pinned.
//
// Adapters are disconnected here on purpose. Error text is contract too: an MCP
// client reads these strings and decides what to do next, and they are exactly
// what a careless move of a match arm garbles.

/// A zone id no adapter knows, but which routes to Roon by today's rules.
const UNKNOWN_ROON_ZONE: &str = "roon:does-not-exist";

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn hifi_zones_returns_an_empty_array_with_no_zones() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    let text = result_text(&app.call_tool("hifi_zones", json!({})).await);
    assert_eq!(text, "[]", "hifi_zones must return a JSON array");
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn hifi_now_playing_reports_unknown_zones_by_id() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    let text = result_text(
        &app.call_tool("hifi_now_playing", json!({ "zone_id": UNKNOWN_ROON_ZONE }))
            .await,
    );
    assert_eq!(
        text,
        format!("Error: Zone not found: {UNKNOWN_ROON_ZONE}"),
        "the refusal must name the zone so a client can correct itself"
    );
}

/// `hifi_status` is one of only two tools whose full payload is deterministic
/// with no backend, so its shape is pinned exactly.
///
/// It is built with a `serde_json::json!` literal rather than a struct. That is
/// deliberate: `serde_json` without `preserve_order` serializes maps as
/// `BTreeMap` (alphabetical), while a struct serializes in declaration order.
/// Converting this response to a typed struct would reorder the keys in the text
/// a client receives, so the ordering is asserted as well as the content.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn hifi_status_shape_is_pinned() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    let text = result_text(&app.call_tool("hifi_status", json!({})).await);
    let parsed: Value = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("hifi_status must return JSON: {e}\n{text}"));

    assert_eq!(
        parsed,
        json!({
            "roon": { "connected": false, "core_name": null },
            "hqplayer": { "connected": false, "host": null }
        }),
        "hifi_status payload drifted"
    );
    assert!(
        text.find("\"hqplayer\"").unwrap_or(usize::MAX) < text.find("\"roon\"").unwrap_or(0),
        "hifi_status keys must stay alphabetical (BTreeMap order); a typed struct \
         would reorder them and change the text clients receive:\n{text}"
    );
}

async fn save_admin_permission(app: &TestApp, enabled: bool) {
    let mut settings = unified_hifi_control::api::load_app_settings();
    settings.capabilities = serde_json::from_value(json!({"mcp_admin":enabled})).unwrap();
    let response = app
        .router
        .clone()
        .oneshot(
            Request::post("/api/settings")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&settings).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap()["ok"], true);
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn admin_requires_current_opt_in_and_never_returns_arbitrary_input() {
    let _settings = SettingsFixture::with_hidden_zones(&["roon:private-room"]);
    let app = TestApp::new().await;
    let change =
        json!({"action":"set","setting":"roon_native_writes","enabled":true,"confirm":true});
    let assert_denied = async || {
        for args in [json!({"action":"settings_read"}), change.clone()] {
            let denied = app.call_tool("hifi_admin", args).await;
            assert_eq!(denied["isError"], true, "{denied}");
            assert!(result_text(&denied).contains("Settings"), "{denied}");
            assert!(denied["structuredContent"].get("data").is_none());
        }
    };
    assert_denied().await;
    save_admin_permission(&app, true).await;
    for args in [
        json!({"action":"set","setting":"mcp_admin","enabled":true,"confirm":true}),
        json!({"action":"set","setting":"roon_native_writes","enabled":true}),
        json!({"action":"set","setting":"roon_native_writes","enabled":true,"confirm":false}),
        json!({"action":"set","setting":"roon_native_writes","confirm":true}),
        json!({"action":"set","setting":"roon_native_writes","enabled":"private-key","confirm":true}),
        json!({"action":"set","setting":"private-key","enabled":true,"confirm":true}),
        json!({"action":"settings_read","private-key":"secret"}),
        json!({"action":"settings_read","setting":"roon","enabled":false,"confirm":true}),
        json!({"action":"private-key"}),
    ] {
        let reply = app.call_tool("hifi_admin", args).await;
        assert_eq!(reply["structuredContent"]["outcome"], "invalid", "{reply}");
        assert!(!reply.to_string().contains("private-key"));
    }
    let reply = app
        .call_tool(
            "hifi_admin",
            json!({"action":"set","setting":"spotify","enabled":true,"confirm":true}),
        )
        .await;
    assert_eq!(reply["structuredContent"]["outcome"], "accepted", "{reply}");
    assert!(!reply.to_string().contains("private-room"));
    save_admin_permission(&app, false).await;
    assert_denied().await;
    let stored = unified_hifi_control::api::load_app_settings();
    assert!(stored.adapters.spotify);
    assert!(!stored.capabilities.roon_native_writes_enabled());
    assert_eq!(stored.hidden_zone_ids(), ["roon:private-room"]);
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn admin_history_import_needs_consent_and_never_guesses_a_profile() {
    let _settings = SettingsFixture::with_hqplayer(false);
    let app = TestApp::new().await;
    let select = json!({"action":"set","setting":"roon_history","enabled":true,"profile_id":"3344","confirm":true});
    let denied = app.call_tool("hifi_admin", select.clone()).await;
    assert!(result_text(&denied).contains("Settings"), "{denied}");
    save_admin_permission(&app, true).await;
    for args in [
        json!({"action":"set","setting":"roon_history","enabled":true,"confirm":true}),
        json!({"action":"set","setting":"roon_history","enabled":true,"profile_id":"3344"}),
        json!({"action":"set","setting":"roon_history","enabled":true,"profile_id":"not-a-profile","confirm":true}),
        json!({"action":"set","setting":"roon_history","enabled":false,"profile_id":"3344","confirm":true}),
        json!({"action":"set","setting":"roon_native_writes","enabled":true,"profile_id":"3344","confirm":true}),
        json!({"action":"settings_read","profile_id":"3344"}),
    ] {
        let refused = app.call_tool("hifi_admin", args).await;
        assert_eq!(
            refused["structuredContent"]["outcome"], "invalid",
            "{refused}"
        );
    }
    let refused = app.call_tool("hifi_admin", select).await;
    assert_eq!(refused["isError"], true, "no paired session: {refused}");
    let settings = app
        .call_tool("hifi_admin", json!({"action":"settings_read"}))
        .await;
    assert!(settings["structuredContent"]["data"]
        .as_array()
        .unwrap()
        .contains(&json!({"setting":"roon_history","enabled":false})));
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn admin_changes_one_switch_at_a_time_and_refreshes_live_permissions_and_tools() {
    let _settings = SettingsFixture::with_hidden_zones(&["roon:private-room"]);
    let app = TestApp::new().await;
    save_admin_permission(&app, true).await;
    let read = async || {
        let reply = app
            .call_tool("hifi_admin", json!({"action":"settings_read"}))
            .await;
        assert_eq!(reply["structuredContent"]["outcome"], "ok", "{reply}");
        assert!(!reply.to_string().contains("private-room"));
        reply["structuredContent"]["data"].clone()
    };
    let mut expected = read().await;
    let adapters =
        serde_json::to_value(unified_hifi_control::api::load_app_settings().adapters).unwrap();
    for (key, enabled) in adapters.as_object().unwrap() {
        assert!(expected
            .as_array()
            .unwrap()
            .contains(&json!({"setting":key,"enabled":enabled})));
    }
    assert_eq!(
        expected.as_array().unwrap().len(),
        adapters.as_object().unwrap().len() + 3
    );
    for (setting, enabled) in [
        ("roon_direct", true),
        ("roon_native_writes", true),
        ("hqplayer", false),
        ("hqplayer", true),
        ("roon_native_writes", false),
        ("roon_direct", false),
    ] {
        let reply = app
            .call_tool(
                "hifi_admin",
                json!({
                    "action":"set","setting":setting,"enabled":enabled,"confirm":true
                }),
            )
            .await;
        assert_eq!(reply["structuredContent"]["outcome"], "accepted", "{reply}");
        let row = expected
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|s| s["setting"] == setting)
            .unwrap();
        row["enabled"] = json!(enabled);
        assert_eq!(reply["structuredContent"]["data"], expected);
        assert_eq!(read().await, expected);
        match setting {
            "hqplayer" => {
                assert_eq!(
                    unified_hifi_control::api::load_app_settings().hide_hqp_page,
                    !enabled
                );
                let tools = app.list_tools().await;
                assert_eq!(
                    tools["tools"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|t| t["name"] == "hifi_hqplayer_status"),
                    enabled
                );
            }
            "roon_native_writes" => assert_eq!(
                unified_hifi_control::api::load_app_settings()
                    .capabilities
                    .roon_native_writes_enabled(),
                enabled
            ),
            _ => {}
        }
    }
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn roon_connection_rejects_unscoped_changes_and_permission_overrides() {
    let _settings = SettingsFixture::with_hqplayer(false);
    let app = TestApp::new().await;
    for args in [
        json!({}),
        json!({"action": "enable", "session_id": "s"}),
        json!({"action": "start"}),
        json!({"action": "stop"}),
        json!({"action": "use_while_waiting"}),
        json!({"action": "start", "session_id": "  "}),
        json!({"action": "stop", "session_id": 42}),
        json!({"action": "status", "session_id": "s"}),
        json!({"action": "status", "session_id": null}),
        json!({"action": "start", "session_id": "s", "server": "untrusted"}),
        json!({"action": "start", "session_id": "s", "enabled": true}),
        json!({"action": "use_while_waiting", "session_id": "s", "roon_native_writes": true}),
    ] {
        let result = app.call_tool("hifi_roon_connection", args.clone()).await;
        let env = &result["structuredContent"];
        assert_eq!(result["isError"], true, "{args}: {result}");
        assert_eq!(
            env["refusal"]["reason"], "invalid_parameter",
            "{args}: {result}"
        );
        assert!(env.get("data").is_none(), "{args}: {result}");
    }
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn roon_connection_never_claims_a_session_without_direct_support() {
    let _settings = SettingsFixture::with_hqplayer(false);
    let app = TestApp::new().await;
    for args in [
        json!({"action": "status"}),
        json!({"action": "start", "session_id": "stale"}),
        json!({"action": "use_while_waiting", "session_id": "stale"}),
        json!({"action": "stop", "session_id": "stale"}),
    ] {
        let result = app.call_tool("hifi_roon_connection", args.clone()).await;
        let env = &result["structuredContent"];
        assert_eq!(result["isError"], true, "{args}: {result}");
        assert_eq!(env["scope"]["provider"], "roon", "{args}: {result}");
        assert_eq!(
            env["refusal"]["reason"], "backend_error",
            "{args}: {result}"
        );
        assert!(env.get("data").is_none(), "{args}: {result}");
    }
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn hifi_hqplayer_status_shape_is_pinned() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    let text = result_text(&app.call_tool("hifi_hqplayer_status", json!({})).await);
    let parsed: Value = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("hifi_hqplayer_status must return JSON: {e}\n{text}"));

    assert_eq!(
        parsed,
        json!({
            "connected": false,
            "host": null,
            "active_profile": null,
            "pipeline": null,
            "options": null,
            "options_unavailable_reason": null
        }),
        "hifi_hqplayer_status payload drifted"
    );
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn hifi_hqplayer_profiles_surfaces_a_fresh_read_failure() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    let text = result_text(&app.call_tool("hifi_hqplayer_profiles", json!({})).await);
    assert_eq!(
        text, "Error: Failed to list profiles: Web credentials not configured",
        "an empty cache must not masquerade as an authoritative empty profile list"
    );
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn hifi_hqplayer_load_profile_reports_failure_prefix() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    let text = result_text(
        &app.call_tool(
            "hifi_hqplayer_load_profile",
            json!({ "profile": "4x-Sinc-L" }),
        )
        .await,
    );
    assert!(
        text.starts_with("Error: Failed to load profile: "),
        "unexpected load_profile failure text: {text:?}"
    );
}

/// The HQPlayer setting alias table (`filter1x|filter_1x`,
/// `filterNx|filter_nx|filternx`, `shaper|dither`, `rate|samplerate`, `mode`) is
/// a pure lookup inside one match arm, invisible to `tools/list`. Dropping an
/// alias while moving the arm turns a documented input into "Unknown setting" —
/// the AGENTS.md "no broken tools" failure, with a green snapshot suite. Every
/// alias is therefore checked individually.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn hqplayer_set_pipeline_alias_table_is_pinned() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    // Recognised aliases reach the adapter, which is disconnected, so they fail
    // with the per-setting failure prefix rather than "Unknown setting".
    for setting in [
        "mode",
        "filter1x",
        "filter_1x",
        "filterNx",
        "filter_nx",
        "filternx",
        "shaper",
        "dither",
    ] {
        let text = result_text(
            &app.call_tool(
                "hifi_hqplayer_set_pipeline",
                json!({ "setting": setting, "value": "poly-sinc-gauss-long" }),
            )
            .await,
        );
        assert!(
            text.starts_with(&format!("Error: Failed to set {setting}: ")),
            "alias {setting:?} must be recognised and reach the adapter, got {text:?}"
        );
    }

    // `rate` and `samplerate` are the only settings that parse their value.
    for setting in ["rate", "samplerate"] {
        let text = result_text(
            &app.call_tool(
                "hifi_hqplayer_set_pipeline",
                json!({ "setting": setting, "value": "96000" }),
            )
            .await,
        );
        assert!(
            text.starts_with(&format!("Error: Failed to set {setting}: ")),
            "alias {setting:?} must be recognised, got {text:?}"
        );

        let text = result_text(
            &app.call_tool(
                "hifi_hqplayer_set_pipeline",
                json!({ "setting": setting, "value": "not-a-number" }),
            )
            .await,
        );
        assert_eq!(
            text, "Error: Invalid rate value (expected Hz like 48000, 96000)",
            "{setting:?} must reject a non-numeric rate before reaching the adapter"
        );
    }

    // Anything else is refused, and the refusal lists the valid settings.
    let text = result_text(
        &app.call_tool(
            "hifi_hqplayer_set_pipeline",
            json!({ "setting": "oversampling", "value": "8x" }),
        )
        .await,
    );
    assert_eq!(
        text,
        "Error: Unknown setting: oversampling. Valid: mode, samplerate, filter1x, filterNx, shaper, dither, junk_filter, matrix_profile, convolution, adaptive_volume, repeat, random",
        "the refusal must enumerate the valid settings"
    );
}

/// `hifi_control`'s volume handling: the required-value rule for `volume_set`,
/// the defaulted delta for `volume_up`/`volume_down`, and the fact that volume
/// uses a different routing rule from transport. The exact backend command each
/// action produces is pinned by the LMS mock round-trip below.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn hifi_control_volume_argument_handling_is_pinned() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    // volume_set with no value is refused before any routing happens.
    let text = result_text(
        &app.call_tool(
            "hifi_control",
            json!({ "zone_id": UNKNOWN_ROON_ZONE, "action": "volume_set" }),
        )
        .await,
    );
    assert_eq!(
        text, "Error: volume_set requires a value (0-100, or dB for HQPlayer)",
        "volume_set without a value must be refused with its documented range"
    );

    // volume_up / volume_down do not require a value; they default the delta and
    // reach the volume path (Roon here), not the transport path.
    for action in ["volume_up", "volume_down"] {
        let text = result_text(
            &app.call_tool(
                "hifi_control",
                json!({ "zone_id": UNKNOWN_ROON_ZONE, "action": action }),
            )
            .await,
        );
        assert_eq!(
            text, "Error: Volume error: Not connected to Roon",
            "{action} must default its delta and reach the Roon volume path"
        );
    }
}

/// `hifi_control action=seek` (#740): Roon routes to the Roon runtime, a bad or
/// missing position is an `invalid_parameter` refusal naming `value`, and every
/// provider without a wired seek refuses citing the `seek` capability rather than
/// "unknown action".
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn hifi_control_seek_routes_roon_and_refuses_the_rest_by_capability() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    // Roon: reaches the Roon runtime dispatch (no Core in this harness, so that
    // is where it stops), not the unknown-action refusal.
    let text = result_text(
        &app.call_tool(
            "hifi_control",
            json!({ "zone_id": UNKNOWN_ROON_ZONE, "action": "seek", "value": 42 }),
        )
        .await,
    );
    assert_eq!(
        text, "Error: Control error: Not connected to Roon",
        "seek on a Roon zone must reach the Roon runtime dispatch"
    );

    // A missing or negative position is refused, naming `value`.
    for args in [
        json!({ "zone_id": UNKNOWN_ROON_ZONE, "action": "seek" }),
        json!({ "zone_id": UNKNOWN_ROON_ZONE, "action": "seek", "value": -1 }),
    ] {
        let result = app.call_tool("hifi_control", args.clone()).await;
        let env = &result["structuredContent"];
        assert_eq!(env["outcome"], "invalid", "{args}: {result}");
        assert_eq!(env["refusal"]["reason"], "invalid_parameter", "{args}");
        assert_eq!(env["refusal"]["parameter"], "value", "{args}");
        assert_eq!(env["operation"], "seek", "{args}");
    }

    // Providers without a wired seek name the capability.
    for zone_id in [
        "openhome:abc",
        "upnp:abc",
        "spotify:abc",
        "musicassistant:abc",
        "applemusic:abc",
    ] {
        let result = app
            .call_tool(
                "hifi_control",
                json!({ "zone_id": zone_id, "action": "seek", "value": 10 }),
            )
            .await;
        let env = &result["structuredContent"];
        assert_eq!(env["outcome"], "unsupported", "{zone_id}: {result}");
        assert_eq!(env["refusal"]["reason"], "not_implemented", "{zone_id}");
        assert_eq!(env["refusal"]["operation"], "seek", "{zone_id}");
        assert_eq!(env["refusal"]["tracked_by"], "#795", "{zone_id}");
    }

    // HQPlayer keeps its own seek path (an unknown instance is refused by that
    // path, not by the capability gate or the unknown-action refusal).
    let result = app
        .call_tool(
            "hifi_control",
            json!({ "zone_id": "hqplayer:nope", "action": "seek", "value": 10 }),
        )
        .await;
    assert_ne!(
        result["structuredContent"]["refusal"]["reason"], "not_implemented",
        "{result}"
    );
    assert_ne!(result["structuredContent"]["operation"], "unknown_action");
}

/// `hifi_play` refuses `action='radio'` for LMS before touching the network. The
/// exact wording is contract: the model is expected to read it and retry with a
/// supported action.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn hifi_play_refuses_radio_for_lms() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    let text = result_text(
        &app.call_tool(
            "hifi_play",
            json!({
                "query": "Kind of Blue",
                "zone_id": "lms:aa:bb:cc:dd:ee:ff",
                "action": "radio"
            }),
        )
        .await,
    );
    assert_eq!(
        text, "Error: Radio mode not supported for LMS. Use 'play' or 'queue'.",
        "the refusal must name the supported actions"
    );
}

/// A Spotify ref queued through the generic play-by-ref tool must not touch
/// the Apple-only listening-plan store. This catches accidental copy/paste of
/// the Apple queue bookkeeping into the Spotify branch (#483).
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn spotify_play_ref_queue_does_not_write_apple_listening_plan() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let state = build_state(None).await;
    let token = state
        .mcp_refs
        .mint(RefTarget::Spotify {
            uri: "spotify:track:test".to_string(),
            title: "Test track".to_string(),
        })
        .await;
    let app = TestApp::with_state(state.clone());
    let result = app
        .call_tool(
            "hifi_play_ref",
            json!({"ref": token, "zone_id": "spotify:test", "action": "queue"}),
        )
        .await;
    let text = result_text(&result);
    assert!(
        !text.contains("listening plan"),
        "Spotify queueing must not fail through the Apple-only listening plan: {text}"
    );
    assert!(
        state.listening_plans.get("spotify:test").await.is_none(),
        "Apple listening-plan store must not contain a Spotify zone"
    );
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn hifi_search_and_hifi_play_report_errors_with_their_own_prefixes() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    let text = result_text(
        &app.call_tool("hifi_search", json!({ "query": "Eagles" }))
            .await,
    );
    assert_eq!(
        text, "Error: Search error: Browse service not available - not connected to Roon",
        "hifi_search must prefix failures with 'Search error'"
    );

    let text = result_text(
        &app.call_tool(
            "hifi_play",
            json!({ "query": "Eagles", "zone_id": UNKNOWN_ROON_ZONE }),
        )
        .await,
    );
    assert_eq!(
        text, "Error: Play error: Browse service not available - not connected to Roon",
        "hifi_play must prefix failures with 'Play error'"
    );
}

// =============================================================================
// 6. Zone-prefix routing
// =============================================================================
//
// Each adapter refuses an unknown id with its own distinctive wording, so the
// error text identifies which adapter a call actually reached. That makes routing
// observable end to end, without mocks and without reading the source.

/// Transport routing: every recognised prefix reaches its own adapter, and
/// nothing else reaches any adapter.
///
/// **Behavior change (#398).** #394's version of this test pinned the Roon
/// default it froze: a bare id and `sonos:abc` both expected `"Not connected to
/// Roon"`, with a note that a green run meant "unchanged, never correct". Both now
/// expect a refusal that names the zone id, and `hqplayer:` — which used to land
/// in the same Roon default, for a zone type `hifi_zones` actually returns — now
/// names HQPlayer.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn transport_routing_reaches_each_adapter_and_refuses_the_rest() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    let cases: &[(&str, &str, &str)] = &[
        ("lms:aa:bb:cc:dd:ee:ff", "not configured", "explicit lms:"),
        (
            "openhome:abc",
            "Device not found: abc",
            "explicit openhome:",
        ),
        ("upnp:abc", "Renderer not found: abc", "explicit upnp:"),
        ("roon:abc", "Not connected to Roon", "explicit roon:"),
        // #398. Each names the fault instead of Roon's adapter.
        (
            "1601a5d4bare",
            "has no provider prefix",
            "bare id -> refused",
        ),
        ("sonos:abc", "names no adapter", "unknown prefix -> refused"),
        (
            "hqplayer:desktop",
            "HQPlayer instance 'desktop' is not configured",
            "hqplayer: -> dispatched through the managed instance runtime",
        ),
    ];

    for (zone_id, expected_fragment, label) in cases {
        let text = result_text(
            &app.call_tool(
                "hifi_control",
                json!({ "zone_id": zone_id, "action": "play" }),
            )
            .await,
        );
        assert!(
            text.contains(expected_fragment),
            "{label} ({zone_id}): expected the error to contain {expected_fragment:?}; \
             got {text:?}"
        );
    }
}

/// Volume routing is still a *different* rule from transport routing, but the
/// difference has moved.
///
/// **Behavior change (#398).** It used to be that OpenHome and UPnP reached their
/// own adapters for transport and were refused for volume. Now volume reaches all
/// four, and the surviving asymmetry is that the *library* rule is narrower than
/// either — asserted in `library_routing_reaches_roon_and_lms_only`.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn volume_routing_differs_from_transport_routing() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    let volume_reaches_an_adapter: &[(&str, &str)] = &[
        ("lms:aa:bb:cc:dd:ee:ff", "not configured"),
        ("roon:abc", "Not connected to Roon"),
        // #398 wired these two.
        ("openhome:abc", "Device not found: abc"),
        ("upnp:abc", "Renderer not found: abc"),
    ];
    for (zone_id, expected_fragment) in volume_reaches_an_adapter {
        let text = result_text(
            &app.call_tool(
                "hifi_control",
                json!({ "zone_id": zone_id, "action": "volume_set", "value": 30 }),
            )
            .await,
        );
        assert!(
            text.contains(expected_fragment),
            "{zone_id}: volume must reach its own adapter; got {text:?}"
        );
    }

    // What volume refuses is now exactly what transport refuses: ids UHC cannot
    // place. HQPlayer is dispatched through its instance runtime as well.
    for (zone_id, expected_fragment) in [
        ("1601a5d4bare", "has no provider prefix"),
        ("sonos:abc", "names no adapter"),
        (
            "hqplayer:desktop",
            "HQPlayer instance 'desktop' is not configured",
        ),
    ] {
        let text = result_text(
            &app.call_tool(
                "hifi_control",
                json!({ "zone_id": zone_id, "action": "volume_set", "value": 30 }),
            )
            .await,
        );
        assert!(
            text.contains(expected_fragment),
            "{zone_id}: volume must be refused by name, not silently routed; got {text:?}"
        );
    }
}

/// Search and play route on `roon:` and `lms:`. Everything else is refused;
/// HQPlayer remains content-unwired even though its transport route is live.
///
/// **Behavior change (#398).** `openhome:`, `upnp:`, `hqplayer:` and unplaceable
/// ids all reached Roon's library before — searching a library those zones cannot
/// play from, then failing inside Roon, so a model learned that Roon was broken
/// rather than that the zone has no library.
///
/// An absent `zone_id` still routes to Roon, and that is asserted here as well as
/// in its own test, because this is the test a reader checks for the routing rule.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn library_routing_reaches_roon_and_lms_only() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    // Roon's browse-backed paths word their refusal differently from transport's,
    // so match case-insensitively on the part that names the adapter.
    let roon = "not connected to roon";

    // hifi_search's zone_id is optional. Absent -> Roon. Unchanged by #398.
    let text = result_text(&app.call_tool("hifi_search", json!({ "query": "q" })).await);
    assert!(
        text.to_lowercase().contains(roon),
        "an absent zone_id must route search to Roon; got {text:?}"
    );

    for (zone_id, expected_fragment) in [
        ("lms:aa:bb:cc:dd:ee:ff", "not configured"),
        ("roon:abc", roon),
        // #398: refused, each naming its own reason rather than Roon's failure.
        ("openhome:abc", "have no library path from mcp"),
        ("upnp:abc", "have no library path from mcp"),
        ("hqplayer:desktop", "have no library path from mcp"),
        ("1601a5d4bare", "has no provider prefix"),
        ("sonos:abc", "names no adapter"),
    ] {
        for tool in ["hifi_search", "hifi_play"] {
            let text = result_text(
                &app.call_tool(tool, json!({ "query": "q", "zone_id": zone_id }))
                    .await,
            );
            assert!(
                text.to_lowercase().contains(expected_fragment),
                "{tool} {zone_id}: expected {expected_fragment:?}, got {text:?}"
            );
        }
    }
}

// =============================================================================
// 7. Round-trips against tests/mock_servers/
// =============================================================================

#[derive(Clone, Default)]
struct MusicAssistantMcpMock {
    requests: Arc<Mutex<Vec<Value>>>,
}

async fn musicassistant_mcp_handler(
    State(mock): State<MusicAssistantMcpMock>,
    headers: HeaderMap,
    Json(request): Json<Value>,
) -> impl IntoResponse {
    assert_eq!(
        headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok()),
        Some("Bearer integration-test-token"),
        "all MA library calls must use the configured bearer token"
    );
    mock.requests
        .lock()
        .expect("mock request lock")
        .push(request.clone());
    let response = match request["command"].as_str() {
        Some("players/all") => json!([
            {"player_id":"living-room", "name":"Living Room", "available":true, "supported_features":["set_members"], "group_members":["living-room", "kitchen"]},
            {"player_id":"kitchen", "name":"Kitchen", "available":true, "active_group":"living-room"}
        ]),
        Some("music/search") => json!({
            "tracks": [{
                "name": "So What",
                "uri": "library://track/42",
                "artists": [{"name": "Miles Davis"}]
            }]
        }),
        Some("music/browse") => json!([
            // #549: no image_url -- a folder-shaped row honestly has no art.
            {"name": "Jazz", "path": "library://jazz"},
            {"name": "So What", "uri": "library://track/42", "artists": [{"name": "Miles Davis"}], "image_url": "https://example.invalid/so-what.jpg"}
        ]),
        Some("music/playlists/library_items") => json!([
            // #549: no image_url -- exercises the absent-honestly path for playlists too.
            {"name": "Sunday Morning", "uri": "library://playlist/7"}
        ]),
        Some("music/tracks/library_items") => json!([
            {"name": "My Favorite Track", "uri": "library://track/99", "artists": [{"name": "Nina Simone"}], "image_url": "https://example.invalid/favorite-track.jpg"}
        ]),
        Some("music/radio/library_items") => json!([
            {"name": "My Favorite Station", "uri": "library://radio/13"}
        ]),
        Some("player_queues/get_active_queue") => json!({
            // This deliberately differs from the child player id: MCP must
            // retain MA's active-queue resolution across every operation.
            "queue_id": "living-room-group",
            "repeat_mode": "one",
            "shuffle_enabled": true
        }),
        Some("player_queues/get") => json!({
            "queue_id": "living-room-group",
            "display_name": "Living Room",
            "items": 2,
            "current_index": 0
        }),
        Some("player_queues/items") => json!([
            {"queue_item_id": "q1", "name": "So What", "uri": "library://track/42"},
            {"queue_item_id": "q2", "name": "Freddie Freeloader", "uri": "library://track/43"}
        ]),
        Some("player_queues/play_media")
        | Some("player_queues/repeat")
        | Some("player_queues/shuffle")
        | Some("player_queues/play_index")
        | Some("player_queues/move_item")
        | Some("player_queues/delete_item")
        | Some("player_queues/clear")
        | Some("player_queues/transfer") => json!({"ok": true}),
        Some("players/cmd/set_members") | Some("players/cmd/ungroup_many") => json!({"ok": true}),
        command => panic!("unexpected Music Assistant command: {command:?}"),
    };
    Json(response)
}

/// Configured Music Assistant adapter + real MCP transport + deterministic MA
/// command mock. It intentionally does not start the poller: the assertions
/// exercise catalog and queue calls through the existing MCP tools only.
async fn musicassistant_mcp_app() -> (TestApp, MusicAssistantMcpMock, tokio::task::JoinHandle<()>) {
    let mock = MusicAssistantMcpMock::default();
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("MA mock bind");
    let port = listener.local_addr().expect("MA mock addr").port();
    let server = tokio::spawn({
        let mock = mock.clone();
        async move {
            axum::serve(
                listener,
                Router::new()
                    .route("/api", post(musicassistant_mcp_handler))
                    .with_state(mock),
            )
            .await
            .expect("MA mock serve");
        }
    });

    let bus = create_bus();
    let state = build_state_with_bus(bus.clone(), None, None).await;
    let adapter = Arc::new(
        MusicAssistantAdapter::new(
            bus,
            MusicAssistantConfig {
                host: "127.0.0.1".to_string(),
                port,
                token: "integration-test-token".to_string(),
                tls: false,
                allow_insecure_http: true,
            },
        )
        .expect("configured MA adapter"),
    );
    state.adapter_registry.register(adapter.clone()).await;
    state
        .adapter_registry
        .register_library("musicassistant", adapter)
        .await;
    (TestApp::with_state(state), mock, server)
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn configured_musicassistant_mcp_catalog_refs_and_queue_use_documented_commands() {
    let (app, mock, server) = musicassistant_mcp_app().await;
    let zone_id = "musicassistant:group-child";

    let search = app
        .call_tool(
            "hifi_search",
            json!({"query": "so what", "zone_id": zone_id}),
        )
        .await;
    assert_eq!(search["structuredContent"]["outcome"], "ok");
    let search_results: Vec<Value> =
        serde_json::from_str(&result_text(&search)).expect("hifi_search result JSON");
    assert_eq!(search_results[0]["title"], "So What");
    let reference = search_results[0]["ref"]
        .as_str()
        .expect("MA result must mint an opaque ref")
        .to_string();

    let play = app
        .call_tool("hifi_play", json!({"query": "so what", "zone_id": zone_id}))
        .await;
    assert_eq!(play["structuredContent"]["outcome"], "accepted");
    assert_eq!(result_text(&play), "Music Assistant item started");

    let ref_play = app
        .call_tool(
            "hifi_play_ref",
            json!({"ref": reference, "zone_id": zone_id}),
        )
        .await;
    assert_eq!(ref_play["structuredContent"]["outcome"], "accepted");
    assert_eq!(result_text(&ref_play), "Music Assistant item started");

    let ref_queue = app
        .call_tool(
            "hifi_play_ref",
            json!({"ref": search_results[0]["ref"], "zone_id": zone_id, "action": "queue"}),
        )
        .await;
    assert_eq!(ref_queue["structuredContent"]["outcome"], "accepted");
    assert_eq!(result_text(&ref_queue), "Queued So What on Music Assistant");

    for action in [
        "repeat_off",
        "repeat_track",
        "repeat_context",
        "shuffle_on",
        "shuffle_off",
    ] {
        let control = app
            .call_tool(
                "hifi_control",
                json!({"zone_id": zone_id, "action": action}),
            )
            .await;
        assert_eq!(
            control["structuredContent"]["outcome"], "accepted",
            "Music Assistant action {action} must route through the existing control schema"
        );
    }

    let queue = app
        .call_tool("hifi_queue", json!({"zone_id": zone_id}))
        .await;
    assert_eq!(queue["structuredContent"]["outcome"], "ok");
    let queue_value: Value = serde_json::from_str(&result_text(&queue)).expect("queue result JSON");
    assert_eq!(queue_value["queue"]["queue_id"], "living-room-group");
    assert_eq!(queue_value["items"][1]["uri"], "library://track/43");

    let requests = mock.requests.lock().expect("mock request lock").clone();
    assert_eq!(
        requests
            .iter()
            .map(|request| request["command"].as_str().expect("MA command"))
            .collect::<Vec<_>>(),
        [
            "music/search",
            "music/search",
            "player_queues/get_active_queue",
            "player_queues/play_media",
            "player_queues/get_active_queue",
            "player_queues/play_media",
            "player_queues/get_active_queue",
            "player_queues/play_media",
            "player_queues/get_active_queue",
            "player_queues/repeat",
            "player_queues/get_active_queue",
            "player_queues/repeat",
            "player_queues/get_active_queue",
            "player_queues/repeat",
            "player_queues/get_active_queue",
            "player_queues/shuffle",
            "player_queues/get_active_queue",
            "player_queues/shuffle",
            "player_queues/get_active_queue",
            "player_queues/get",
            "player_queues/items",
        ]
    );
    assert_eq!(
        requests[0]["args"],
        json!({"search_query": "so what", "limit": 10})
    );
    for index in [2, 4, 6, 8, 10, 12, 14, 16, 18] {
        assert_eq!(requests[index]["args"], json!({"player_id": "group-child"}));
    }
    assert_eq!(
        requests[3]["args"],
        json!({"queue_id": "living-room-group", "media": "library://track/42", "option": "play"})
    );
    assert_eq!(
        requests[5]["args"],
        json!({"queue_id": "living-room-group", "media": "library://track/42", "option": "play"})
    );
    assert_eq!(
        requests[7]["args"],
        json!({"queue_id": "living-room-group", "media": "library://track/42", "option": "add"})
    );
    assert_eq!(
        requests[9]["args"],
        json!({"queue_id": "living-room-group", "repeat_mode": "off"})
    );
    assert_eq!(
        requests[11]["args"],
        json!({"queue_id": "living-room-group", "repeat_mode": "one"})
    );
    assert_eq!(
        requests[13]["args"],
        json!({"queue_id": "living-room-group", "repeat_mode": "all"})
    );
    assert_eq!(
        requests[15]["args"],
        json!({"queue_id": "living-room-group", "shuffle_enabled": true})
    );
    assert_eq!(
        requests[17]["args"],
        json!({"queue_id": "living-room-group", "shuffle_enabled": false})
    );
    assert_eq!(
        requests[19]["args"],
        json!({"queue_id": "living-room-group"})
    );
    assert_eq!(
        requests[20]["args"],
        json!({"queue_id": "living-room-group", "limit": 100, "offset": 0})
    );

    server.abort();
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn musicassistant_queue_mutations_use_documented_wire_commands() {
    let (app, mock, server) = musicassistant_mcp_app().await;
    let zone_id = "musicassistant:group-child";
    for args in [
        json!({"zone_id": zone_id, "action": "jump", "item_id": "q2"}),
        json!({"zone_id": zone_id, "action": "reorder", "item_id": "q2", "position": 0}),
        json!({"zone_id": zone_id, "action": "remove", "item_id": "q2"}),
        json!({"zone_id": zone_id, "action": "clear"}),
        json!({"zone_id": zone_id, "action": "transfer", "target_zone_id": "musicassistant:group-child-2"}),
    ] {
        assert_eq!(
            app.call_tool("hifi_queue", args).await["structuredContent"]["outcome"],
            "accepted"
        );
    }
    let requests = mock.requests.lock().expect("requests").clone();
    let mutation_args: Vec<_> = requests
        .iter()
        .filter_map(|request| match request["command"].as_str()? {
            "player_queues/play_index"
            | "player_queues/move_item"
            | "player_queues/delete_item"
            | "player_queues/clear"
            | "player_queues/transfer" => Some((
                request["command"].as_str().unwrap(),
                request["args"].clone(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        mutation_args,
        vec![
            (
                "player_queues/play_index",
                json!({"queue_id":"living-room-group", "index":"q2"})
            ),
            (
                "player_queues/move_item",
                json!({"queue_id":"living-room-group", "queue_item_id":"q2", "pos_shift":-1})
            ),
            (
                "player_queues/delete_item",
                json!({"queue_id":"living-room-group", "item_id_or_index":"q2"})
            ),
            (
                "player_queues/clear",
                json!({"queue_id":"living-room-group"})
            ),
            (
                "player_queues/transfer",
                json!({"source_queue_id":"living-room-group", "target_queue_id":"living-room-group"})
            ),
        ]
    );
    server.abort();
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn musicassistant_zone_group_requires_confirmation_and_uses_fresh_ma_status() {
    let (app, mock, server) = musicassistant_mcp_app().await;
    let status = app
        .call_tool("hifi_zone_group", json!({"action":"status"}))
        .await;
    assert_eq!(status["structuredContent"]["outcome"], "ok");
    assert_eq!(
        status["structuredContent"]["scope"],
        serde_json::Value::Null
    );
    let denied = app.call_tool("hifi_zone_group", json!({"action":"join", "leader_zone_id":"musicassistant:living-room", "member_zone_ids":["musicassistant:kitchen"]})).await;
    assert_eq!(denied["structuredContent"]["outcome"], "invalid");
    let joined = app.call_tool("hifi_zone_group", json!({"action":"join", "leader_zone_id":"musicassistant:living-room", "member_zone_ids":["musicassistant:kitchen"], "confirm":true})).await;
    assert_eq!(joined["structuredContent"]["outcome"], "accepted");
    let left = app
        .call_tool(
            "hifi_zone_group",
            json!({"action":"leave", "member_zone_ids":["musicassistant:kitchen"], "confirm":true}),
        )
        .await;
    assert_eq!(left["structuredContent"]["outcome"], "accepted");
    let requests = mock.requests.lock().expect("requests").clone();
    assert!(requests
        .iter()
        .any(|r| r["command"] == "players/cmd/set_members"
            && r["args"]
                == json!({"target_player":"living-room","player_ids_to_add":["kitchen"]})));
    assert!(requests
        .iter()
        .any(|r| r["command"] == "players/cmd/ungroup_many"
            && r["args"] == json!({"player_ids":["kitchen"]})));
    server.abort();
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn musicassistant_zone_group_refuses_invalid_inputs_before_ma_calls() {
    let (app, mock, server) = musicassistant_mcp_app().await;
    for args in [
        json!({"action":"join", "leader_zone_id":"musicassistant:living-room", "member_zone_ids":[], "confirm":true}),
        json!({"action":"leave", "member_zone_ids":[], "confirm":true}),
        json!({"action":"join", "leader_zone_id":"roon:living-room", "member_zone_ids":["musicassistant:kitchen"], "confirm":true}),
        json!({"action":"join", "leader_zone_id":"musicassistant:living-room", "member_zone_ids":["roon:kitchen"], "confirm":true}),
        json!({"action":"join", "leader_zone_id":"musicassistant:living-room", "member_zone_ids":["musicassistant:kitchen"]}),
    ] {
        assert_eq!(
            app.call_tool("hifi_zone_group", args).await["structuredContent"]["outcome"],
            "invalid"
        );
    }
    assert!(mock.requests.lock().expect("requests").is_empty());
    server.abort();
}

/// Cross-provider grouping is refused for every pairing among the three
/// multiroom-capable providers (#517's acceptance criterion), not just the
/// musicassistant/roon pair the original single-provider tests happened to
/// cover. Nothing here needs a live backend: every case is refused by zone-id
/// classification before any adapter is called.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn zone_group_refuses_every_cross_provider_pairing() {
    let app = TestApp::new().await;
    for args in [
        // join: leader and member disagree, for every ordered pairing.
        json!({"action":"join", "leader_zone_id":"roon:a", "member_zone_ids":["lms:b"], "confirm":true}),
        json!({"action":"join", "leader_zone_id":"lms:a", "member_zone_ids":["roon:b"], "confirm":true}),
        json!({"action":"join", "leader_zone_id":"roon:a", "member_zone_ids":["musicassistant:b"], "confirm":true}),
        json!({"action":"join", "leader_zone_id":"musicassistant:a", "member_zone_ids":["lms:b"], "confirm":true}),
        // join: a mix of matching and mismatching members must still refuse.
        json!({"action":"join", "leader_zone_id":"roon:a", "member_zone_ids":["roon:b", "lms:c"], "confirm":true}),
        // join: a leader from a provider that does not implement grouping at all.
        json!({"action":"join", "leader_zone_id":"openhome:a", "member_zone_ids":["openhome:b"], "confirm":true}),
        // leave: members from two different multiroom providers.
        json!({"action":"leave", "member_zone_ids":["roon:a", "lms:b"], "confirm":true}),
        json!({"action":"leave", "member_zone_ids":["lms:a", "musicassistant:b"], "confirm":true}),
        // leave: a provider that does not implement grouping at all.
        json!({"action":"leave", "member_zone_ids":["upnp:a"], "confirm":true}),
        // status: a zone_id from a provider that does not implement grouping.
        json!({"action":"status", "zone_id":"upnp:a"}),
    ] {
        let result = app.call_tool("hifi_zone_group", args.clone()).await;
        assert_eq!(
            result["structuredContent"]["outcome"], "invalid",
            "{args} must be refused as invalid: {result}"
        );
        assert_eq!(
            result["structuredContent"]["refusal"]["reason"], "invalid_parameter",
            "{args}: {result}"
        );
    }
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn sleep_timer_requires_explicit_whole_minutes_and_a_known_zone() {
    let _settings = SettingsFixture::with_hqplayer(false);
    let app = TestApp::new().await;
    for minutes in [Value::Null, json!(-1), json!(1.5), json!(721)] {
        let mut args = json!({"zone_id":"roon:af","action":"set_sleep_timer"});
        if !minutes.is_null() {
            args["minutes"] = minutes;
        }
        let result = app.call_tool("hifi_control", args).await;
        assert_eq!(
            result["structuredContent"]["outcome"], "invalid",
            "{result}"
        );
        assert_eq!(
            result["structuredContent"]["refusal"]["parameter"], "minutes",
            "{result}"
        );
    }
    for zone in ["lms:af", "roon:af"] {
        for action in ["sleep_timer", "set_sleep_timer"] {
            let mut args = json!({"zone_id":zone,"action":action});
            if action == "set_sleep_timer" {
                args["minutes"] = json!(45);
            }
            let result = app.call_tool("hifi_control", args).await;
            assert_eq!(result["isError"], true, "{result}");
            assert_ne!(
                result["structuredContent"]["refusal"]["reason"], "unknown_action",
                "{result}"
            );
        }
    }
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn dj_discovery_refuses_unsupported_or_invalid_queries_before_browsing() {
    let _settings = SettingsFixture::with_hqplayer(false);
    let app = TestApp::new().await;
    for (zone, action, mut args, outcome) in [
        (
            "roon:af",
            "albums",
            json!({"filters":{"year_min":1970,"year_max":1969}}),
            "invalid",
        ),
        (
            "roon:af",
            "tracks",
            json!({"filters":{"play_count_max":0,"play_count_min":1}}),
            "invalid",
        ),
        (
            "roon:af",
            "albums",
            json!({"filters":{"genres":[]}}),
            "invalid",
        ),
        (
            "roon:af",
            "tracks",
            json!({"filters":{"source":"unknown"}}),
            "invalid",
        ),
        ("roon:af", "add", json!({"sort":"random"}), "invalid"),
        (
            "roon:af",
            "albums",
            json!({"filters":{"genre":["Jazz"]}}),
            "invalid",
        ),
        (
            "roon:af",
            "tracks",
            json!({"filters":{"genres":["Jazz"]}}),
            "unsupported",
        ),
        (
            "roon:af",
            "albums",
            json!({"filters":{"favorite":false}}),
            "unsupported",
        ),
        (
            "lms:af",
            "tracks",
            json!({"filters":{"labels":["Blue Note"]}}),
            "unsupported",
        ),
        ("lms:af", "albums", json!({"sort":"invalid"}), "invalid"),
    ] {
        args["zone_id"] = json!(zone);
        args["action"] = json!(action);
        let result = app.call_tool("hifi_library", args.clone()).await;
        assert_eq!(
            result["structuredContent"]["outcome"], outcome,
            "{args}: {result}"
        );
        assert_eq!(result["isError"], true);
    }
    for seconds in [Value::Null, json!(31), json!(-1), json!(2.5)] {
        let result = app
            .call_tool(
                "hifi_control",
                json!({"action":"set_crossfade","zone_id":"roon:af","seconds":seconds}),
            )
            .await;
        assert_eq!(
            result["structuredContent"]["outcome"], "invalid",
            "{result}"
        );
    }
}

/// Use different zone IDs on the two wire protocols so stale ownership is visible.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn roon_connection_hands_playback_to_the_extension_and_keeps_direct_library_access() {
    use unified_hifi_control::adapters::roon::{supplemental::NativeConfig, RoonRuntimeBridge};
    let _settings = SettingsFixture::with_hqplayer(false);
    let core = mock_servers::FakeRoonCore::start().await;
    let approval = core.hold_registration().await;
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bus = create_bus();
    let aggregate = Arc::new(ZoneAggregator::new(bus.clone()));
    let runtime = build_runtime(aggregate.clone(), 8, 8);
    let actor = tokio::spawn(runtime.projection_actor.run());
    let bridge = Arc::new(RoonRuntimeBridge::new(
        runtime.projection_ingress,
        runtime.commands.clone(),
    ));
    let roon = Arc::new(RoonAdapter::new_configured_with_runtime(
        bus.clone(),
        "http://test.invalid".into(),
        KnobStore::new(),
        Some(bridge),
    ));
    let pin =
        NativeConfig::new(core.core_id().await, socket.local_addr().unwrap(), [17; 16]).unwrap();
    let worker = roon.server_supplemental_worker(Some(pin), false).unwrap();
    let state = state_with_aggregator(bus, None, roon.clone(), aggregate.clone())
        .await
        .with_reliable_commands(runtime.commands);
    let app = TestApp::with_state(state);
    worker.start().await.unwrap();
    let runner = roon.clone();
    let (ip, port) = (core.ip(), core.port());
    let extension = tokio::spawn(async move {
        runner
            .run_event_loop_against_core_for_tests(ip, &port)
            .await
    });
    let http = async |path: &str, body: Option<Value>| {
        let request = Request::builder()
            .uri(path)
            .method(if body.is_some() {
                Method::POST
            } else {
                Method::GET
            })
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.unwrap_or_default().to_string()))
            .unwrap();
        let response = app.router.clone().oneshot(request).await.unwrap();
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        serde_json::from_slice::<Value>(&bytes).unwrap()
    };
    let change = async |action: &str, session: &Value| {
        app.call_tool(
            "hifi_roon_connection",
            json!({"action":action,"session_id":session}),
        )
        .await
    };
    let wait = async |expected: &str| {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let status = http("/roon/status", None).await;
                if status["direct"]["state"] == expected {
                    break status;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("never saw {expected}"))
    };
    let peer = async || {
        let (stream, _) = tokio::time::timeout(Duration::from_secs(5), socket.accept())
            .await
            .unwrap()
            .unwrap();
        tokio::spawn(roon_native::serve(stream))
    };
    let disabled = wait("disabled").await;
    assert!(disabled["direct"].get("session_id").is_none());
    assert_eq!(change("start", &json!("old")).await["isError"], true);
    let enabled = http(
        "/api/settings",
        Some(json!({
            "adapters":{"roon":true,"lms":true,"upnp":true,"openhome":true,"hqplayer":false},
            "capabilities":{"roon_direct":true,"roon_native_writes":true}
        })),
    )
    .await;
    assert_eq!(enabled["ok"], true, "{enabled}");
    let waiting = wait("available").await;
    let id = &waiting["direct"]["session_id"];
    assert_eq!(change("start", id).await["isError"], true);
    assert_eq!(
        change("use_while_waiting", id).await["structuredContent"]["outcome"],
        "accepted"
    );
    let pending = peer().await;
    let direct = wait("ready").await;
    assert_eq!(direct["connected"], false);
    assert_eq!(direct["direct"]["temporary"], true);
    assert_eq!(direct["direct"]["writes_enabled"], false);
    assert_eq!(change("stop", id).await["isError"], true);
    let caps = capability_payload(
        &app.call_tool("hifi_capabilities", json!({"zone_id":"roon:af"}))
            .await,
    );
    let actions = &caps["zones"][0]["music_actions"];
    assert!(actions["hifi_control"]
        .as_array()
        .unwrap()
        .contains(&json!("pause")));
    assert!(!actions["hifi_favorites"]
        .as_array()
        .unwrap()
        .contains(&json!("add")));
    for action in ["sleep_timer", "set_sleep_timer"] {
        assert!(
            actions["hifi_control"]
                .as_array()
                .unwrap()
                .contains(&json!(action)),
            "{actions}"
        );
    }
    let room = &caps["zones"][0];
    assert_eq!(
        room["playback_settings"]["sleep_timer"],
        json!({"read":true,"write":true,"max_minutes":720})
    );
    assert_eq!(
        room["playback_settings"]["crossfade"],
        json!({"read":true,"write":false,"max_seconds":30})
    );
    for (key, action, field) in [
        ("library_filters", "albums", "genres"),
        ("library_filters", "tracks", "play_count_max"),
        ("library_sorts", "albums", "random"),
    ] {
        assert!(
            room[key][action]
                .as_array()
                .unwrap()
                .contains(&json!(field)),
            "{room}"
        );
    }
    let fade = app
        .call_tool(
            "hifi_control",
            json!({"zone_id":"roon:af","action":"crossfade"}),
        )
        .await;
    assert_eq!(
        fade["structuredContent"]["data"]["crossfade"],
        json!({"on":false,"seconds":0}),
        "{fade}"
    );
    let denied = app
        .call_tool(
            "hifi_control",
            json!({"zone_id":"roon:af","action":"set_crossfade","seconds":5}),
        )
        .await;
    assert_eq!(
        denied["structuredContent"]["outcome"], "unsupported",
        "{denied}"
    );
    let timer = async |minutes: Option<u16>| {
        let args = match minutes {
            None => json!({"zone_id":"roon:af","action":"sleep_timer"}),
            Some(n) => json!({"zone_id":"roon:af","action":"set_sleep_timer","minutes":n}),
        };
        let result = app.call_tool("hifi_control", args).await;
        let env = &result["structuredContent"];
        assert_eq!(env["scope"]["zone_id"], "roon:af", "{result}");
        if let Some(n) = minutes {
            assert_eq!(env["outcome"], "accepted", "{result}");
            assert_eq!(env["params"]["minutes"], n, "{result}");
            assert_eq!(env["data"]["status"], "confirmed", "{result}");
        } else {
            assert_eq!(env["outcome"], "ok", "{result}");
        }
        env["data"]["sleep"].clone()
    };
    assert_eq!(timer(None).await["on"], false);
    for ends in ["2026-10-23T18:53:47.764Z", "2026-10-23T18:53:48.764Z"] {
        let armed = timer(Some(45)).await;
        assert_eq!(armed, json!({"on":true,"minutes":45,"ends":ends}));
        assert_eq!(timer(None).await, armed);
    }
    let off = timer(Some(0)).await;
    assert_eq!(off, json!({"on":false,"minutes":45,"ends":null}));
    assert_eq!(timer(None).await, off);
    let pause = app
        .call_tool(
            "hifi_control",
            json!({"action":"pause","zone_id":"roon:af"}),
        )
        .await;
    assert_eq!(pause["structuredContent"]["outcome"], "accepted", "{pause}");
    assert!(core
        .requests_named("com.roonlabs.transport:2/control")
        .await
        .is_empty());
    let now = chrono::Utc::now().timestamp() as u64;
    let history_peer = async || {
        let (stream, _) = tokio::time::timeout(Duration::from_secs(5), socket.accept())
            .await
            .unwrap()
            .unwrap();
        tokio::spawn(roon_native::serve_history(stream, now))
    };
    approval.notify_one();
    let paired = history_peer().await;
    assert_eq!(pending.await.unwrap(), 1);
    let official = wait("ready").await;
    assert_eq!(official["connected"], true);
    assert_eq!(official["direct"]["temporary"], false);
    assert_eq!(official["direct"]["writes_enabled"], true);
    assert!(aggregate.get_zone("roon:af").await.is_none());
    assert_eq!(
        change("stop", &direct["direct"]["session_id"]).await["isError"],
        true
    );
    let zone = "roon:zone_fake_1";
    tokio::time::timeout(Duration::from_secs(5), async {
        while aggregate.get_zone(zone).await.is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let paired_caps = capability_payload(
        &app.call_tool("hifi_capabilities", json!({"zone_id":zone}))
            .await,
    );
    assert_eq!(
        paired_caps["zones"][0]["playback_settings"]["crossfade"]["write"],
        true
    );
    let profile = http("/api/profiles", Some(json!({"zone_id":zone}))).await;
    let profiles = profile["data"]["profiles"].as_array().unwrap();
    assert!(profiles.contains(&json!({"id":"1122","name":"Sam"})));
    assert!(profiles.contains(&json!({"id":"3344","name":"Alex"})));
    for mut args in [
        json!({"action":"play"}),
        json!({"action":"repeat_track"}),
        json!({"action":"set_shuffle","enabled":true}),
        json!({"action":"set_auto_radio","enabled":true}),
    ] {
        args["zone_id"] = json!(zone);
        let result = app.call_tool("hifi_control", args).await;
        assert_eq!(
            result["structuredContent"]["outcome"], "accepted",
            "{result}"
        );
    }
    let status = app
        .call_tool("hifi_control", json!({"zone_id":zone,"action":"status"}))
        .await;
    assert_eq!(
        status["structuredContent"]["data"]["settings"]["loop"], "loop_one",
        "{status}"
    );
    let queue = http("/api/queue", Some(json!({"zone_id":zone}))).await;
    assert_eq!(queue["outcome"], "ok", "{queue}");
    assert_eq!(
        core.requests_named("com.roonlabs.transport:2/subscribe_queue")
            .await
            .len(),
        1
    );
    assert_eq!(
        core.requests_named("com.roonlabs.transport:2/control")
            .await
            .len(),
        1
    );
    assert_eq!(
        core.requests_named("com.roonlabs.transport:2/change_settings")
            .await
            .len(),
        3
    );
    // Profile reads are a paired, read-only operation. No history query may
    // ride the command socket, and selecting Alex must never import Sam.
    save_admin_permission(&app, true).await;
    let set = async |args: Value| app.call_tool("hifi_admin", args).await;
    let writes_off =
        set(json!({"action":"set","setting":"roon_native_writes","enabled":false,"confirm":true}))
            .await;
    assert_eq!(writes_off["structuredContent"]["outcome"], "accepted");
    let caps = capability_payload(
        &app.call_tool("hifi_capabilities", json!({"zone_id":zone}))
            .await,
    );
    let controls = caps["zones"][0]["music_actions"]["hifi_control"]
        .as_array()
        .unwrap();
    assert!(controls.contains(&json!("sleep_timer")));
    assert!(!controls.contains(&json!("set_sleep_timer")));
    assert!(controls.contains(&json!("crossfade")));
    assert!(!controls.contains(&json!("set_crossfade")));
    assert_eq!(
        caps["zones"][0]["playback_settings"]["sleep_timer"]["write"],
        false
    );
    let denied = app
        .call_tool(
            "hifi_control",
            json!({"zone_id":zone,"action":"set_sleep_timer","minutes":10}),
        )
        .await;
    assert_eq!(
        denied["structuredContent"]["refusal"]["reason"], "provider_limitation",
        "{denied}"
    );
    let select = async |id: &str| {
        set(json!({"action":"set","setting":"roon_history","enabled":true,"profile_id":id,"confirm":true})).await
    };
    assert_eq!(select("abcd").await["isError"], true);
    let selected = select("3344").await;
    assert_eq!(
        selected["structuredContent"]["outcome"], "accepted",
        "{selected}"
    );
    assert!(selected["structuredContent"]["data"]
        .as_array()
        .unwrap()
        .contains(&json!({"setting":"roon_history","enabled":true,"profile_id":"3344"})));
    let history = async || {
        let result = app
            .call_tool("hifi_listening_history", json!({"provider":"roon"}))
            .await;
        result["structuredContent"]["data"].clone()
    };
    let imported = async |id: &str| {
        let reader = history_peer().await;
        tokio::time::timeout(Duration::from_secs(5), async {
            assert_eq!(reader.await.unwrap().as_deref(), Some(id));
            loop {
                let data = history().await;
                if data["coverage"]["roon_backfill"] == "partial" {
                    break data;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap()
    };
    let data = imported("3344").await;
    let rows: Vec<_> = data["plays"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|play| play["source"] == "roon_history")
        .collect();
    assert_eq!(rows.len(), 2, "{data}");
    assert_eq!(rows[0]["title"], "Blue Train");
    assert_eq!(rows[0]["artist"], "John Coltrane");
    assert_eq!(rows[0]["started_at"], now - 60);
    assert_eq!(rows[1]["started_at"], now - 3600);
    assert_eq!(rows[0]["completion_pct"], 100.0);
    assert_eq!(rows[1]["completion_pct"], 50.0);
    assert!(rows[0]["recording_id"]
        .as_str()
        .unwrap()
        .starts_with("roon:"));
    assert_eq!(rows[0]["recording_id"], rows[1]["recording_id"]);
    assert!(rows[0]["zone_id"].is_null());
    let mut settings = http("/api/settings", None).await;
    assert_eq!(settings["capabilities"]["roon_history_profile_id"], "3344");
    settings["capabilities"] = json!({});
    assert_eq!(
        http("/api/settings", Some(settings.clone())).await["ok"],
        true
    );
    assert_eq!(history().await["coverage"]["roon_backfill"], "partial");
    settings["capabilities"] = json!({"roon_history_profile_id":"1122"});
    assert_eq!(http("/api/settings", Some(settings)).await["ok"], true);
    assert_eq!(history().await["coverage"]["roon_backfill"], "unavailable");
    assert_eq!(imported("1122").await["coverage"]["unknown_zone_plays"], 0);

    // Stop during a hung history handshake. Revocation must cancel the read
    // without waiting for the two-minute refresh deadline.
    assert_eq!(
        select("3344").await["structuredContent"]["outcome"],
        "accepted"
    );
    let (mut stalled, _) = tokio::time::timeout(Duration::from_secs(5), socket.accept())
        .await
        .unwrap()
        .unwrap();
    let mut hello = [0; 38];
    tokio::time::timeout(
        Duration::from_secs(2),
        tokio::io::AsyncReadExt::read_exact(&mut stalled, &mut hello),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(&hello[..6], b"ROON\x01\x04");
    let stopped = http(
        "/api/settings",
        Some(json!({"capabilities":{"roon_connection":{
            "action":"stop","session_id":official["direct"]["session_id"]
        }}})),
    )
    .await;
    assert_eq!(stopped["ok"], true);
    assert_eq!(paired.await.unwrap(), None);
    let eof = tokio::time::timeout(
        Duration::from_secs(2),
        tokio::io::AsyncReadExt::read(&mut stalled, &mut hello),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(eof, 0);
    let stopped = wait("stopped").await;
    assert_eq!(history().await["coverage"]["roon_backfill"], "unavailable");
    let cleared =
        set(json!({"action":"set","setting":"roon_history","enabled":false,"confirm":true})).await;
    assert_eq!(cleared["structuredContent"]["outcome"], "accepted");
    assert_eq!(
        http("/api/settings", None).await["capabilities"]["roon_history_profile_id"],
        ""
    );
    assert_eq!(stopped["connected"], true);
    let resumed = change("start", &stopped["direct"]["session_id"]).await;
    assert_eq!(
        resumed["structuredContent"]["outcome"], "accepted",
        "{resumed}"
    );
    let resumed_peer = peer().await;
    let live = wait("ready").await;
    let stop = change("stop", &live["direct"]["session_id"]).await;
    assert_eq!(
        stop["structuredContent"]["data"]["state"], "stopped",
        "{stop}"
    );
    assert_eq!(resumed_peer.await.unwrap(), 0);
    assert!(aggregate.get_zone(zone).await.is_some());
    roon.stop().await;
    worker.stop().await;
    tokio::time::timeout(Duration::from_secs(3), extension)
        .await
        .expect("stopping the adapter must close the extension socket")
        .unwrap()
        .unwrap();
    core.assert_no_unhandled_requests().await;
    core.stop().await;
    actor.abort();
}

async fn roon_mcp_app(core: &mock_servers::roon_core::FakeRoonCore) -> TestApp {
    let bus = create_bus();
    let roon = std::sync::Arc::new(RoonAdapter::new_configured(
        bus.clone(),
        "http://test.invalid:8088".to_string(),
        KnobStore::new(),
    ));
    let runner = roon.clone();
    let ip = core.ip();
    let port = core.port();
    tokio::spawn(async move {
        let _ = runner
            .run_event_loop_against_core_for_tests(ip, &port)
            .await;
    });

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if roon.is_browse_connected().await && !roon.get_zones().await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        roon.is_browse_connected().await && !roon.get_zones().await.is_empty(),
        "RoonAdapter never connected to the fake core"
    );

    let state = build_state_with_bus(bus, None, Some(roon)).await;
    TestApp::with_state(state)
}

/// `hifi_zone_group` routing generalized to Roon (issue #517), proved against
/// the same `FakeRoonCore` fixture `tests/roon_protocol.rs` uses at the
/// adapter layer -- join merges two single-output zones' outputs via
/// `group_outputs`, status reports the merge, and leave splits them back via
/// `ungroup_outputs`, all addressed by `roon:` zone ids with no Music
/// Assistant or LMS involved.
///
/// Roon confirms grouping asynchronously through its ordinary zone
/// subscription rather than a synchronous RPC reply (documented on
/// `RoonAdapter::set_group_members`), so this polls `hifi_zone_group`
/// status rather than trusting the immediate `join`/`leave` response to
/// reflect the merge -- the same caveat #517 documents on the tool itself.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn roon_zone_group_routes_join_status_and_leave_through_the_registry() {
    use mock_servers::roon_core::{zone_with_grouping, FakeRoonCore};

    let _settings = SettingsFixture::with_hqplayer(true);
    let core = FakeRoonCore::start().await;
    core.set_zones(vec![
        zone_with_grouping("zone_a", "Living Room", "output_a", &["output_b"]),
        zone_with_grouping("zone_b", "Kitchen", "output_b", &["output_a"]),
    ])
    .await;
    let app = roon_mcp_app(&core).await;

    // Poll status until the aggregate view either shows the expected group
    // count or a bound is hit, so a slow merge shows what actually arrived
    // instead of just "assertion failed".
    async fn wait_for_group_count(app: &TestApp, expected: usize) -> Value {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let status = app
                .call_tool(
                    "hifi_zone_group",
                    json!({"action": "status", "zone_id": "roon:zone_a"}),
                )
                .await;
            let payload: Value =
                serde_json::from_str(&result_text(&status)).expect("status payload JSON");
            let count = payload["groups"].as_array().map(Vec::len).unwrap_or(0);
            if count == expected || std::time::Instant::now() >= deadline {
                return payload;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    let before = wait_for_group_count(&app, 0).await;
    assert_eq!(before["groups"].as_array().unwrap().len(), 0, "{before}");

    let joined = app
        .call_tool(
            "hifi_zone_group",
            json!({
                "action": "join",
                "leader_zone_id": "roon:zone_a",
                "member_zone_ids": ["roon:zone_b"],
                "confirm": true,
            }),
        )
        .await;
    assert_eq!(joined["structuredContent"]["outcome"], "accepted");

    let after = wait_for_group_count(&app, 1).await;
    let groups = after["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1, "{after}");
    assert_eq!(groups[0]["leader_zone_id"], json!("roon:zone_a"));
    assert_eq!(
        groups[0]["member_zone_ids"],
        json!(["roon:output_b"]),
        "zone_b was retired by the merge, so the surviving member is named by output id: {after}"
    );
    let group_requests = core
        .requests_named("com.roonlabs.transport:2/group_outputs")
        .await;
    assert_eq!(group_requests.len(), 1, "exactly one group_outputs call");

    let left = app
        .call_tool(
            "hifi_zone_group",
            json!({
                "action": "leave",
                "member_zone_ids": ["roon:output_b"],
                "confirm": true,
            }),
        )
        .await;
    assert_eq!(left["structuredContent"]["outcome"], "accepted");

    let split = wait_for_group_count(&app, 0).await;
    assert_eq!(split["groups"].as_array().unwrap().len(), 0, "{split}");
    let ungroup_requests = core
        .requests_named("com.roonlabs.transport:2/ungroup_outputs")
        .await;
    assert_eq!(
        ungroup_requests.len(),
        1,
        "exactly one ungroup_outputs call"
    );

    core.stop().await;
}

/// #549: `hifi_collections`' Roon rows carry an `image` field, minted as an
/// opaque `/api/collections/image?ref=...` path over `RoonAdapter::content`'s
/// `image_key` (see `RoonAdapter::content`'s `collections_browse` mapping in
/// `src/adapters/roon.rs`), for a row that has Roon art -- and omit it
/// entirely, honestly, for one that does not.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn roon_collections_browse_mints_an_image_ref_when_roon_has_art() {
    use mock_servers::roon_core::{album, FakeItem, FakeLibrary, FakeRoonCore};

    let mut library = FakeLibrary::standard();
    library.root_items = vec![
        album("Kind of Blue", "Miles Davis", &["So What"]).with_image_key("roon-album-art-key"),
        FakeItem::list("Jazz"),
    ];
    let core = FakeRoonCore::start_with(library).await;
    let app = roon_mcp_app(&core).await;

    let root = app
        .call_tool(
            "hifi_collections",
            json!({"zone_id": "roon:zone_1", "action": "browse"}),
        )
        .await;
    assert_eq!(root["structuredContent"]["outcome"], "ok");
    let root_page: Value = serde_json::from_str(&result_text(&root)).expect("root page JSON");
    let with_art = root_page["items"]
        .as_array()
        .expect("root items")
        .iter()
        .find(|item| item["title"] == "Kind of Blue")
        .expect("album row must be present");
    let image = with_art["image"]
        .as_str()
        .expect("a row with a Roon image_key must carry an image field");
    assert!(
        image.starts_with("/api/collections/image?ref="),
        "image must be a same-origin proxy path, not a raw Roon image_key: {image}"
    );
    assert!(
        !image.contains("roon-album-art-key"),
        "the raw Roon image_key must stay server-side: {image}"
    );

    let without_art = root_page["items"]
        .as_array()
        .expect("root items")
        .iter()
        .find(|item| item["title"] == "Jazz")
        .expect("no-art row must be present");
    assert!(
        without_art.get("image").is_none(),
        "a row with no Roon image_key must omit `image`: {without_art}"
    );

    core.stop().await;
}

/// Collections must have one provider-neutral wire shape: no MA URI escapes,
/// pages are explicit, paths continue browse, and playable rows use the same
/// opaque refs as search.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn musicassistant_collections_are_paged_and_mint_opaque_playable_refs() {
    let (app, mock, server) = musicassistant_mcp_app().await;
    let zone_id = "musicassistant:group-child";
    let root = app
        .call_tool(
            "hifi_collections",
            json!({
                "zone_id": zone_id, "action": "browse", "limit": 1
            }),
        )
        .await;
    assert_eq!(root["structuredContent"]["outcome"], "ok");
    let root_page: Value =
        serde_json::from_str(&result_text(&root)).expect("root browse page JSON");
    assert_eq!(root_page["items"][0]["title"], "Jazz");
    let path = root_page["items"][0]["path"]
        .as_str()
        .expect("browse folder must return an opaque continuation path");
    assert!(path.starts_with("ref_"));
    assert_ne!(path, "library://jazz", "MA path must stay server-side");
    let location = root_page["items"][0]["location"]
        .as_str()
        .expect("browse folder must return a durable canonical location");
    assert!(location.starts_with("loc_"));
    assert!(!location.contains("jazz"));
    // #549: the folder-shaped root row has no MA image_url, so it must carry
    // no image field at all -- absent honestly, not a placeholder.
    assert!(
        root_page["items"][0].get("image").is_none(),
        "a row with no provider artwork must omit `image`: {root_page}"
    );

    let cross_provider = app
        .call_tool(
            "hifi_collections",
            json!({"zone_id": "spotify:not-ma", "action": "browse", "path": path}),
        )
        .await;
    assert_eq!(
        cross_provider["structuredContent"]["outcome"], "invalid",
        "{cross_provider}"
    );
    assert_eq!(
        cross_provider["structuredContent"]["refusal"]["parameter"], "path",
        "an MA collection continuation must not cross provider boundaries"
    );

    let browse = app
        .call_tool(
            "hifi_collections",
            json!({"zone_id": zone_id, "action": "browse", "location": location, "limit": 1, "offset": 1}),
        )
        .await;
    assert_eq!(browse["structuredContent"]["outcome"], "ok");
    let browse_page: Value = serde_json::from_str(&result_text(&browse)).expect("browse page JSON");
    assert_eq!(browse_page["items"][0]["title"], "So What");
    assert_eq!(browse_page["breadcrumbs"][0]["title"], "Jazz");
    assert_eq!(browse_page["breadcrumbs"][0]["location"], location);
    assert!(browse_page["items"][0]["ref"].as_str().is_some());
    assert!(
        browse_page["items"][0].get("uri").is_none(),
        "provider URI must stay server-side"
    );
    // #549: "So What" carries a real MA image_url in the mock fixture --
    // hifi_collections must mint an opaque, same-origin image ref over it,
    // never the raw MA URL.
    let image = browse_page["items"][0]["image"]
        .as_str()
        .expect("a row with provider artwork must carry an image field");
    assert!(
        image.starts_with("/api/collections/image?ref="),
        "image must be a same-origin proxy path, not a raw provider URL: {image}"
    );
    assert!(
        !image.contains("example.invalid"),
        "the raw MA artwork URL must stay server-side: {image}"
    );
    let next = app
        .call_tool(
            "hifi_play_ref",
            json!({
                "zone_id": zone_id,
                "ref": browse_page["items"][0]["ref"],
                "action": "next"
            }),
        )
        .await;
    assert_eq!(next["structuredContent"]["outcome"], "accepted");

    for (action, extra, expected_title, expect_image) in [
        // #549: "Sunday Morning" carries no image_url in the mock fixture --
        // absent honestly.
        ("playlists", json!({}), "Sunday Morning", false),
        // "My Favorite Track" does carry one.
        (
            "favorites",
            json!({"media_type": "tracks"}),
            "My Favorite Track",
            true,
        ),
        // "My Favorite Station" does not.
        (
            "favorites",
            json!({"media_type": "radio"}),
            "My Favorite Station",
            false,
        ),
    ] {
        let mut args = json!({"zone_id": zone_id, "action": action, "limit": 20, "offset": 0});
        args.as_object_mut()
            .expect("object")
            .extend(extra.as_object().expect("object").clone());
        let result = app.call_tool("hifi_collections", args).await;
        assert_eq!(result["structuredContent"]["outcome"], "ok");
        let page: Value =
            serde_json::from_str(&result_text(&result)).expect("collection page JSON");
        assert_eq!(page["items"][0]["title"], expected_title);
        assert!(page["items"][0]["ref"].as_str().is_some());
        assert_eq!(
            page["items"][0].get("image").is_some(),
            expect_image,
            "{expected_title}: image presence must match provider artwork: {page}"
        );
    }

    let requests = mock.requests.lock().expect("requests").clone();
    assert!(requests
        .iter()
        .any(|request| request["command"] == "music/browse"
            && request["args"] == json!({"path": "root"})));
    assert!(requests
        .iter()
        .any(|request| request["command"] == "music/browse"
            && request["args"] == json!({"path": "library://jazz"})));
    assert!(requests.iter().any(
        |request| request["command"] == "music/playlists/library_items"
            && request["args"] == json!({"limit": 20, "offset": 0})
    ));
    assert!(requests
        .iter()
        .any(|request| request["command"] == "music/tracks/library_items"
            && request["args"] == json!({"favorite": true, "limit": 20, "offset": 0})));
    assert!(requests
        .iter()
        .any(|request| request["command"] == "music/radio/library_items"
            && request["args"] == json!({"favorite": true, "limit": 20, "offset": 0})));
    assert!(requests.iter().any(
        |request| request["command"] == "player_queues/play_media"
            && request["args"]
                == json!({"queue_id": "living-room-group", "media": "library://track/42", "option": "next"})
    ));
    server.abort();
}

/// #531: LMS's `hifi_collections` slice walks the synthetic root into
/// Albums, drills into one album's tracks, and mints an opaque ref over the
/// durable `LmsPlayTarget::Library` id -- never the raw LMS entity id.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn lms_collections_browse_walks_albums_into_tracks() {
    let h = LmsHarness::start().await;
    let zone_id = h.zone_id();

    h.mock
        .set_library_albums(vec![(7, "Kind of Blue", "Miles Davis")])
        .await;
    h.mock
        .set_album_tracks(7, vec![(42, "So What", Some("Miles Davis"))])
        .await;
    // #549: the album has a coverid; the track underneath it deliberately
    // does not, so this one test exercises both the presence and the
    // absence path.
    h.mock.set_artwork(7, "cover-kind-of-blue").await;

    let root = h
        .app
        .call_tool(
            "hifi_collections",
            json!({"zone_id": zone_id, "action": "browse"}),
        )
        .await;
    assert_eq!(root["structuredContent"]["outcome"], "ok");
    let root_page: Value = serde_json::from_str(&result_text(&root)).expect("root page JSON");
    let albums_entry = root_page["items"]
        .as_array()
        .expect("root items")
        .iter()
        .find(|item| item["title"] == "Albums")
        .expect("root must list Albums");
    let albums_path = albums_entry["path"].as_str().expect("Albums has a path");
    assert!(albums_path.starts_with("ref_"));
    let albums_location = albums_entry["location"]
        .as_str()
        .expect("Albums has a durable canonical location");
    assert!(albums_location.starts_with("loc_"));
    assert!(!albums_location.contains("albums"));

    let albums = h
        .app
        .call_tool(
            "hifi_collections",
            json!({"zone_id": zone_id, "action": "browse", "location": albums_location}),
        )
        .await;
    assert_eq!(albums["structuredContent"]["outcome"], "ok");
    let albums_page: Value = serde_json::from_str(&result_text(&albums)).expect("albums page JSON");
    assert_eq!(albums_page["items"][0]["title"], "Kind of Blue");
    assert_eq!(albums_page["items"][0]["subtitle"], "Album by Miles Davis");
    assert_eq!(albums_page["breadcrumbs"][0]["title"], "Albums");
    assert_eq!(albums_page["breadcrumbs"][0]["location"], albums_location);
    let album_image = albums_page["items"][0]["image"]
        .as_str()
        .expect("an album with a seeded coverid must carry an image field");
    assert!(
        album_image.starts_with("/api/collections/image?ref="),
        "image must be a same-origin proxy path: {album_image}"
    );
    assert!(
        !album_image.contains("cover-kind-of-blue"),
        "the raw coverid must stay server-side"
    );
    let album_path = albums_page["items"][0]["path"]
        .as_str()
        .expect("an album is itself browsable, into its tracks");
    let album_location = albums_page["items"][0]["location"]
        .as_str()
        .expect("a browsable album has a durable canonical location");
    assert!(album_path.starts_with("ref_"));
    assert!(album_location.starts_with("loc_"));

    let tracks = h
        .app
        .call_tool(
            "hifi_collections",
            json!({"zone_id": zone_id, "action": "browse", "location": album_location}),
        )
        .await;
    assert_eq!(tracks["structuredContent"]["outcome"], "ok");
    let tracks_page: Value = serde_json::from_str(&result_text(&tracks)).expect("tracks page JSON");
    assert_eq!(tracks_page["items"][0]["title"], "So What");
    assert_eq!(tracks_page["breadcrumbs"][0]["title"], "Albums");
    assert_eq!(tracks_page["breadcrumbs"][1]["title"], "Kind of Blue");
    let track_ref = tracks_page["items"][0]["ref"]
        .as_str()
        .expect("a track is playable, not a browsable path");
    assert!(tracks_page["items"][0].get("path").is_none());
    // #549: this track's coverid was never seeded -- absent honestly.
    assert!(
        tracks_page["items"][0].get("image").is_none(),
        "a track with no seeded artwork must omit `image`: {tracks_page}"
    );

    // The minted ref plays via hifi_play_ref exactly like a search hit's.
    let play = h
        .app
        .call_tool(
            "hifi_play_ref",
            json!({"zone_id": zone_id, "ref": track_ref}),
        )
        .await;
    assert_eq!(play["structuredContent"]["outcome"], "accepted");

    h.stop().await;
}

/// #531: `hifi_collections playlists` lists LMS's saved playlists, and one
/// playlist's tracks are reachable through the same opaque-path browse call.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn lms_collections_playlists_and_favorites() {
    let h = LmsHarness::start().await;
    let zone_id = h.zone_id();

    h.mock
        .set_library_playlists(vec![(3, "Sunday Morning")])
        .await;
    h.mock
        .set_playlist_tracks(3, vec![(9, "Blue in Green", Some("Miles Davis"))])
        .await;
    // #549: this playlist track has a seeded coverid.
    h.mock.set_artwork(9, "cover-blue-in-green").await;
    h.mock
        .set_favorites(vec![("Jazz FM", "http://example.com/jazzfm")])
        .await;
    // #549: a second favorite, this one with LMS's own `icon` field.
    h.mock
        .set_favorite_with_icon(
            "Classical FM",
            "http://example.com/classicalfm",
            "http://example.com/classicalfm-icon.png",
        )
        .await;

    let playlists = h
        .app
        .call_tool(
            "hifi_collections",
            json!({"zone_id": zone_id, "action": "playlists"}),
        )
        .await;
    assert_eq!(playlists["structuredContent"]["outcome"], "ok");
    let playlists_page: Value =
        serde_json::from_str(&result_text(&playlists)).expect("playlists page JSON");
    assert_eq!(playlists_page["items"][0]["title"], "Sunday Morning");
    let playlist_path = playlists_page["items"][0]["path"]
        .as_str()
        .expect("a playlist is browsable into its tracks");

    let tracks = h
        .app
        .call_tool(
            "hifi_collections",
            json!({"zone_id": zone_id, "action": "browse", "path": playlist_path}),
        )
        .await;
    assert_eq!(tracks["structuredContent"]["outcome"], "ok");
    let tracks_page: Value = serde_json::from_str(&result_text(&tracks)).expect("tracks page JSON");
    assert_eq!(tracks_page["items"][0]["title"], "Blue in Green");
    let track_image = tracks_page["items"][0]["image"]
        .as_str()
        .expect("a playlist track with seeded artwork must carry an image field");
    assert!(track_image.starts_with("/api/collections/image?ref="));

    let favorites = h
        .app
        .call_tool(
            "hifi_collections",
            json!({"zone_id": zone_id, "action": "favorites"}),
        )
        .await;
    assert_eq!(favorites["structuredContent"]["outcome"], "ok");
    let favorites_page: Value =
        serde_json::from_str(&result_text(&favorites)).expect("favorites page JSON");
    assert_eq!(favorites_page["items"][0]["title"], "Jazz FM");
    let favorite_ref = favorites_page["items"][0]["ref"]
        .as_str()
        .expect("a favorite with a url is playable");
    assert!(
        !favorite_ref.contains("jazzfm"),
        "the favorite's url must stay server-side"
    );
    // #549: "Jazz FM" was seeded with no icon -- absent honestly.
    assert!(
        favorites_page["items"][0].get("image").is_none(),
        "a favorite with no icon must omit `image`: {favorites_page}"
    );
    let with_icon = favorites_page["items"]
        .as_array()
        .expect("favorites items")
        .iter()
        .find(|item| item["title"] == "Classical FM")
        .expect("Classical FM favorite must be listed");
    let favorite_image = with_icon["image"]
        .as_str()
        .expect("a favorite with an icon must carry an image field");
    assert!(favorite_image.starts_with("/api/collections/image?ref="));
    assert!(
        !favorite_image.contains("classicalfm-icon"),
        "the raw icon URL must stay server-side"
    );

    h.stop().await;
}

/// #531: opaque collection handles minted for one zone's provider must never
/// resolve against a different provider's zone -- same safety property #492
/// already pins for Music Assistant, now proven for LMS.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn lms_collection_handles_do_not_cross_provider_boundaries() {
    let h = LmsHarness::start().await;
    let zone_id = h.zone_id();
    h.mock
        .set_library_albums(vec![(1, "Album", "Artist")])
        .await;

    let root = h
        .app
        .call_tool(
            "hifi_collections",
            json!({"zone_id": zone_id, "action": "browse"}),
        )
        .await;
    let root_page: Value = serde_json::from_str(&result_text(&root)).expect("root page JSON");
    let path = root_page["items"][0]["path"]
        .as_str()
        .expect("root item has a path")
        .to_string();
    let location = root_page["items"][0]["location"]
        .as_str()
        .expect("root item has a durable location")
        .to_string();

    let cross = h
        .app
        .call_tool(
            "hifi_collections",
            json!({"zone_id": "roon:not-lms", "action": "browse", "path": &path}),
        )
        .await;
    assert_eq!(cross["structuredContent"]["outcome"], "invalid", "{cross}");
    assert_eq!(cross["structuredContent"]["refusal"]["parameter"], "path");

    let cross_location = h
        .app
        .call_tool(
            "hifi_collections",
            json!({
                "zone_id": "roon:not-lms",
                "action": "browse",
                "location": &location,
            }),
        )
        .await;
    assert_eq!(
        cross_location["structuredContent"]["outcome"], "invalid",
        "{cross_location}"
    );
    assert_eq!(
        cross_location["structuredContent"]["refusal"]["parameter"],
        "location"
    );

    let conflicting_handles = h
        .app
        .call_tool(
            "hifi_collections",
            json!({
                "zone_id": zone_id,
                "action": "browse",
                "path": &path,
                "location": &location,
            }),
        )
        .await;
    assert_eq!(
        conflicting_handles["structuredContent"]["outcome"], "invalid",
        "{conflicting_handles}"
    );
    assert_eq!(
        conflicting_handles["structuredContent"]["refusal"]["parameter"],
        "location"
    );

    let stale = h
        .app
        .call_tool(
            "hifi_collections",
            json!({"zone_id": zone_id, "action": "browse", "path": "ref_not-a-real-token"}),
        )
        .await;
    assert_eq!(stale["structuredContent"]["outcome"], "invalid", "{stale}");
    assert_eq!(stale["structuredContent"]["refusal"]["parameter"], "path");

    h.stop().await;
}

/// A `TestApp` wired to a live mock LMS server, with the aggregator running so
/// discovered players actually reach `hifi_zones`.
struct LmsHarness {
    app: TestApp,
    mock: MockLmsServer,
    lms: Arc<LmsAdapter>,
    player_id: &'static str,
    _settings: SettingsFixture,
    _aggregator: tokio::task::JoinHandle<()>,
    _projection: tokio::task::JoinHandle<()>,
}

impl LmsHarness {
    const PLAYER_ID: &'static str = "aa:bb:cc:dd:ee:ff";

    fn zone_id(&self) -> String {
        format!("lms:{}", self.player_id)
    }

    /// `SettingsFixture` points `UHC_CONFIG_DIR` at a fresh temp dir, so
    /// `LmsAdapter::configure`'s on-disk config is isolated per test too.
    async fn start() -> Self {
        let settings = SettingsFixture::with_hqplayer(true);

        let mock = MockLmsServer::start().await;
        mock.add_player(Self::PLAYER_ID, "Living Room").await;
        mock.set_mode(Self::PLAYER_ID, "pause").await;
        mock.set_volume(Self::PLAYER_ID, 42).await;
        mock.set_now_playing(Self::PLAYER_ID, "So What", "Miles Davis", "Kind of Blue")
            .await;

        let bus = create_bus();
        let aggregator = Arc::new(ZoneAggregator::new(bus.clone()));
        let runtime = build_runtime(aggregator.clone(), 16, 32);
        let bridge = Arc::new(LmsRuntimeBridge::new(
            runtime.projection_ingress.clone(),
            runtime.commands.clone(),
        ));
        let (lms, _lms_cli) = create_lms_adapters_with_runtime(bus.clone(), Some(bridge));
        lms.configure(
            mock.addr().ip().to_string(),
            Some(mock.addr().port()),
            None,
            None,
        )
        .await;

        let coordinator = Arc::new(AdapterCoordinator::new(bus.clone()));
        let roon = Arc::new(RoonAdapter::new_disconnected(bus.clone()));
        let hqp_instances = Arc::new(HqpInstanceManager::new_with_native_sink(
            bus.clone(),
            aggregator.clone(),
        ));
        let hqplayer = hqp_instances.get_default().await;
        let hqp_zone_links = Arc::new(HqpZoneLinkService::new(hqp_instances.clone()));
        let openhome = Arc::new(OpenHomeAdapter::new(bus.clone()));
        let upnp = Arc::new(UPnPAdapter::new(bus.clone()));
        let startable_adapters: Vec<Arc<dyn Startable>> = vec![lms.clone()];
        let state = AppState::new(
            roon.clone(),
            hqplayer,
            hqp_instances,
            hqp_zone_links,
            lms.clone(),
            openhome,
            upnp,
            KnobStore::new(),
            bus.clone(),
            aggregator.clone(),
            coordinator,
            startable_adapters,
            Instant::now(),
            CancellationToken::new(),
        )
        .with_reliable_commands(runtime.commands.clone());
        // Mirror main.rs's unconditional content-library registration
        // (#513/#515): `hifi_zone_group` (#517) dispatches
        // multiroom_status/set_members/ungroup, and `hifi_collections` (#531)
        // dispatches collections_browse/collections_playlists, to Roon and LMS
        // through `AdapterRegistry::library_content` exactly like Music
        // Assistant, so the test harness must expose the same registry entries
        // production wiring does (see `tests/adapter_boundary_lint.rs`).
        state.adapter_registry.register_library("roon", roon).await;
        state
            .adapter_registry
            .register_library("lms", lms.clone())
            .await;

        // Match production ordering: both consumers are alive before the adapter can publish.
        let aggregator_task = tokio::spawn(async move { aggregator.run().await });
        tokio::task::yield_now().await;
        let projection_task = tokio::spawn(runtime.projection_actor.run());

        lms.start().await.expect("LMS adapter must start");

        let app = TestApp::with_state(state.clone());

        // Wait for the player to propagate: adapter connect -> ZoneDiscovered ->
        // aggregator.
        //
        // Budget is 100 x 100ms = 10s, against a local mock that normally responds
        // in well under a second. Generous on purpose, but it is a wall-clock
        // budget: if this ever flakes on a loaded machine, the propagation path is
        // the thing to instrument, not the loop count to raise.
        let zone_id = format!("lms:{}", Self::PLAYER_ID);
        let mut found = false;
        for _ in 0..100 {
            if state.aggregator.get_zone(&zone_id).await.is_some() {
                found = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(
            found,
            "LMS player never reached the aggregator as {zone_id}"
        );

        Self {
            app,
            mock,
            lms,
            player_id: Self::PLAYER_ID,
            _settings: settings,
            _aggregator: aggregator_task,
            _projection: projection_task,
        }
    }

    /// Stop the adapter before dropping the fixture. Without this its polling
    /// task outlives the test and can write `lms-config.json` into a `TempDir`
    /// that `SettingsFixture` has already removed.
    async fn stop(self) {
        self.lms.stop().await;
        self._aggregator.abort();
        self._projection.abort();
        self.mock.stop().await;
    }
}

/// LMS round-trip: a real mock server, a real adapter, real bus events, and the
/// MCP tool call driven over the real `/mcp` route.
///
/// This also pins `hifi_control`'s action map at the point where it is actually
/// observable — the backend command the mock receives. `playpause` must become
/// LMS `pause` (a toggle) and not `play`; `previous` and `prev` must both become
/// `playlist index -1`. `tools/list` says nothing about any of this.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn lms_round_trip_pins_the_action_map_and_the_volume_sign() {
    let h = LmsHarness::start().await;
    let zone_id = h.zone_id();

    // hifi_zones sees the discovered player.
    let text = result_text(&h.app.call_tool("hifi_zones", json!({})).await);
    let zones: Value = serde_json::from_str(&text).expect("hifi_zones must return JSON");
    let zone = zones
        .as_array()
        .and_then(|z| z.iter().find(|z| z.get("zone_id") == Some(&json!(zone_id))))
        .unwrap_or_else(|| panic!("hifi_zones must include {zone_id}: {text}"));
    assert_eq!(zone.get("zone_name"), Some(&json!("Living Room")));
    assert_eq!(zone.get("volume"), Some(&json!(42.0)));

    // hifi_now_playing sees the track.
    let text = result_text(
        &h.app
            .call_tool("hifi_now_playing", json!({ "zone_id": zone_id }))
            .await,
    );
    let np: Value = serde_json::from_str(&text).expect("hifi_now_playing must return JSON");
    assert_eq!(np.get("title"), Some(&json!("So What")));
    assert_eq!(np.get("artist"), Some(&json!("Miles Davis")));
    assert_eq!(np.get("album"), Some(&json!("Kind of Blue")));

    // The MCP action -> backend command map, observed on the wire.
    let expected: &[(&str, Value, &[&str])] = &[
        ("play", Value::Null, &["play"]),
        ("pause", Value::Null, &["pause"]),
        ("stop", Value::Null, &["stop"]),
        // playpause maps to backend "play_pause", which LMS expresses as a bare
        // "pause" toggle. Mapping it to "play" instead would break the toggle.
        ("playpause", Value::Null, &["pause"]),
        ("next", Value::Null, &["playlist", "index", "+1"]),
        ("previous", Value::Null, &["playlist", "index", "-1"]),
        ("prev", Value::Null, &["playlist", "index", "-1"]),
        // Absolute volume.
        ("volume_set", json!(30), &["mixer", "volume", "30"]),
        // Relative volume, and the sign that no snapshot can see.
        ("volume_up", json!(7), &["mixer", "volume", "+7"]),
        ("volume_down", json!(7), &["mixer", "volume", "-7"]),
        // Defaulted delta of 5.
        ("volume_up", Value::Null, &["mixer", "volume", "+5"]),
        ("volume_down", Value::Null, &["mixer", "volume", "-5"]),
    ];

    for (action, value, expected_command) in expected {
        h.mock.clear_commands().await;

        let mut args = json!({ "zone_id": zone_id, "action": action });
        if !value.is_null() {
            args["value"] = value.clone();
        }
        let text = result_text(&h.app.call_tool("hifi_control", args).await);
        assert!(
            !text.starts_with("Error:"),
            "hifi_control {action} failed: {text}"
        );

        let commands = h.mock.write_commands(h.player_id).await;
        let expected_command: Vec<String> =
            expected_command.iter().map(|s| s.to_string()).collect();
        assert!(
            commands.contains(&expected_command),
            "hifi_control action={action:?} value={value} must send {expected_command:?}; \
             mock received {commands:?}"
        );
    }

    h.stop().await;
}

/// `hifi_zone_group` routing generalized to LMS (issue #517): a real mock
/// server, a real adapter registered as an `AdapterRegistry` library (exactly
/// the wiring `main.rs` does for #513), and the MCP tool driven over the real
/// `/mcp` route -- join syncs the mock's second player into the first's
/// group, status reports it, and leave unsyncs it, all addressed by `lms:`
/// zone ids with no Music Assistant involved.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn lms_zone_group_routes_join_status_and_leave_through_the_registry() {
    let h = LmsHarness::start().await;
    const MEMBER_ID: &str = "11:22:33:44:55:66";
    h.mock.add_player(MEMBER_ID, "Kitchen").await;

    let leader_zone = h.zone_id();
    let member_zone = format!("lms:{MEMBER_ID}");

    let before = h
        .app
        .call_tool(
            "hifi_zone_group",
            json!({"action": "status", "zone_id": leader_zone}),
        )
        .await;
    assert_eq!(before["structuredContent"]["outcome"], "ok");
    assert_eq!(
        before["structuredContent"]["scope"]["provider"],
        json!("lms"),
        "a zone_id-scoped status must identify lms, not aggregate: {before}"
    );
    let before_payload: Value =
        serde_json::from_str(&result_text(&before)).expect("status payload JSON");
    assert_eq!(
        before_payload["groups"].as_array().map(Vec::len),
        Some(0),
        "no sync group exists yet: {before_payload}"
    );

    let joined = h
        .app
        .call_tool(
            "hifi_zone_group",
            json!({
                "action": "join",
                "leader_zone_id": leader_zone,
                "member_zone_ids": [member_zone.clone()],
                "confirm": true,
            }),
        )
        .await;
    assert_eq!(joined["structuredContent"]["outcome"], "accepted");
    let joined_payload: Value =
        serde_json::from_str(&result_text(&joined)).expect("join payload JSON");
    let groups = joined_payload["groups"].as_array().expect("groups array");
    assert_eq!(groups.len(), 1, "{joined_payload}");
    assert_eq!(groups[0]["leader_zone_id"], json!(leader_zone));
    assert_eq!(groups[0]["member_zone_ids"], json!([member_zone.clone()]));
    assert_eq!(
        h.mock.sync_groups().await,
        vec![vec![h.player_id.to_string(), MEMBER_ID.to_string()]],
        "the wire command must address the leader with `sync <member>`, per #403"
    );

    let left = h
        .app
        .call_tool(
            "hifi_zone_group",
            json!({
                "action": "leave",
                "member_zone_ids": [member_zone],
                "confirm": true,
            }),
        )
        .await;
    assert_eq!(left["structuredContent"]["outcome"], "accepted");
    assert!(
        h.mock.sync_groups().await.is_empty(),
        "leave must unsync the member"
    );

    h.stop().await;
}

/// The LMS server inventory is authoritative for player lifetime. Polling must retire a missing
/// player through the reliable projection lane; a post-commit compatibility event may notify
/// clients, but cannot be the mutation that removes it from the aggregator.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn lms_poll_removes_a_missing_player_from_the_canonical_projection() {
    let h = LmsHarness::start().await;
    let zone_id = h.zone_id();
    h.mock.remove_player(h.player_id).await;

    let mut last = Value::Null;
    for _ in 0..60 {
        let text = result_text(&h.app.call_tool("hifi_zones", json!({})).await);
        last = serde_json::from_str(&text).expect("hifi_zones JSON");
        let still_present = last
            .as_array()
            .is_some_and(|zones| zones.iter().any(|zone| zone["zone_id"] == zone_id));
        if !still_present {
            h.stop().await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    panic!("removed LMS player remained in the aggregator: {last}");
}

/// LMS retains a disconnected Squeezelite client in its inventory. The poll's
/// `connected` flag, not only disappearance from the inventory, is therefore
/// authoritative for whether its zone is controllable.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn lms_poll_removes_a_disconnected_player_from_the_canonical_projection() {
    let h = LmsHarness::start().await;
    let zone_id = h.zone_id();
    h.mock.set_connected(h.player_id, false).await;

    let mut last = Value::Null;
    for _ in 0..60 {
        let text = result_text(&h.app.call_tool("hifi_zones", json!({})).await);
        last = serde_json::from_str(&text).expect("hifi_zones JSON");
        let still_present = last
            .as_array()
            .is_some_and(|zones| zones.iter().any(|zone| zone["zone_id"] == zone_id));
        if !still_present {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    assert!(
        !last
            .as_array()
            .is_some_and(|zones| zones.iter().any(|zone| zone["zone_id"] == zone_id)),
        "disconnected LMS player remained in the aggregator: {last}"
    );

    h.mock.set_connected(h.player_id, true).await;
    for _ in 0..60 {
        let text = result_text(&h.app.call_tool("hifi_zones", json!({})).await);
        last = serde_json::from_str(&text).expect("hifi_zones JSON");
        if last
            .as_array()
            .is_some_and(|zones| zones.iter().any(|zone| zone["zone_id"] == zone_id))
        {
            h.stop().await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    panic!("reconnected LMS player did not return to the aggregator: {last}");
}

/// `hifi_control` returns the action name plus the zone's post-command state.
/// The prose framing is what a model reads back to the user.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn lms_control_result_reports_action_and_current_state() {
    let h = LmsHarness::start().await;
    let zone_id = h.zone_id();

    let text = result_text(
        &h.app
            .call_tool(
                "hifi_control",
                json!({ "zone_id": zone_id, "action": "play" }),
            )
            .await,
    );

    assert!(
        text.starts_with("Action 'play' executed.\n\nCurrent state:\n{"),
        "hifi_control must report the action and then the zone state: {text:?}"
    );
    let state_json = text
        .split_once("Current state:\n")
        .map(|(_, json)| json)
        .expect("current state block");
    let parsed: Value = serde_json::from_str(state_json)
        .unwrap_or_else(|e| panic!("state block must be JSON: {e}\n{state_json}"));
    assert_eq!(parsed.get("zone_id"), Some(&json!(zone_id)));

    h.stop().await;
}

/// HQPlayer round-trip against the mock's TCP XML protocol: `hifi_hqplayer_status`
/// must report the live connection rather than the disconnected default.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn hqplayer_round_trip_reports_a_live_connection() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let mock = MockHqpServer::start().await;

    let state = build_state(None).await;
    state
        .hqplayer
        .configure(
            mock.addr().ip().to_string(),
            Some(mock.addr().port()),
            None,
            None,
            None,
        )
        .await;
    state
        .hqplayer
        .connect()
        .await
        .expect("HQPlayer must connect to the mock");
    state
        .hqp_instances
        .refresh_instance("default")
        .await
        .expect("the coherent observation must reach the aggregator");

    let app = TestApp::with_state(state.clone());

    let mut connected = false;
    for _ in 0..50 {
        if state
            .aggregator
            .get_hqplayer_snapshot("default")
            .await
            .is_some_and(|snapshot| snapshot.observation.connection.connected)
        {
            connected = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(connected, "HQPlayer adapter never connected to the mock");

    let text = result_text(&app.call_tool("hifi_hqplayer_status", json!({})).await);
    let parsed: Value = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("hifi_hqplayer_status must return JSON: {e}\n{text}"));
    assert_eq!(
        parsed.get("connected"),
        Some(&json!(true)),
        "hifi_hqplayer_status must report the live connection: {text}"
    );
    assert_eq!(
        parsed.get("host"),
        Some(&json!(mock.addr().ip().to_string())),
        "hifi_hqplayer_status must report the configured host: {text}"
    );

    mock.stop().await;
}

/// OpenHome and UPnP have no `configure()` — they are SSDP-discovery only, so a
/// mock cannot be injected without a discovery seam that #394 has no mandate to
/// add. What is verifiable today, and what the refactor could break, is that
/// their prefixes reach *their* adapters: the mock devices answer SSDP-shaped
/// HTTP, and each adapter refuses an unknown id with its own distinctive wording.
///
/// So this asserts the routing edge (already covered above) *and* that the mock
/// devices are reachable, documenting the gap rather than papering over it.
/// Closing it properly belongs with whichever issue first needs OpenHome/UPnP
/// content operations (#399 / #400).
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn openhome_and_upnp_prefixes_reach_their_own_adapters() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let openhome_mock = MockOpenHomeDevice::start().await;
    let upnp_mock = MockUpnpRenderer::start().await;

    // The mock devices are live and serving their descriptions.
    let client = reqwest::Client::new();
    for url in [openhome_mock.description_url(), upnp_mock.description_url()] {
        let body = client
            .get(&url)
            .send()
            .await
            .expect("mock device must respond")
            .text()
            .await
            .expect("mock device body");
        assert!(
            body.contains("MediaRenderer") || body.contains("av-openhome-org"),
            "unexpected device description at {url}: {body}"
        );
    }

    let app = TestApp::new().await;

    // Routing: each prefix reaches its own adapter, identified by the adapter's
    // own refusal wording. `Device not found` is OpenHome's; `Renderer not found`
    // is UPnP's. A mis-wired refactor would surface Roon's wording instead.
    let text = result_text(
        &app.call_tool(
            "hifi_control",
            json!({ "zone_id": "openhome:mock-uuid", "action": "play" }),
        )
        .await,
    );
    assert_eq!(text, "Error: Control error: Device not found: mock-uuid");

    let text = result_text(
        &app.call_tool(
            "hifi_control",
            json!({ "zone_id": "upnp:mock-uuid", "action": "play" }),
        )
        .await,
    );
    assert_eq!(text, "Error: Control error: Renderer not found: mock-uuid");

    openhome_mock.stop().await;
    upnp_mock.stop().await;
}

// =============================================================================
// 8. No orphaned fields
// =============================================================================
//
// AGENTS.md: "No orphaned fields - Don't return data (like item_key) that can't
// be used by any tool." This encodes that guardrail as a test.
//
// Every field name any tool returns must appear below, classified as either
// consumed by some tool's input or explicitly display-only WITH A REASON. The
// inventory is read from real tool responses, so adding a field to a response
// type fails this test until it is classified.

/// Why a returned field is not an input to any tool.
#[derive(Debug, Clone, Copy, PartialEq)]
enum FieldRole {
    /// Consumed by the named tool parameter — the field closes a loop.
    Consumed(&'static str),
    /// Deliberately display-only. The reason is required, not decorative: a bare
    /// allowlist reads as approval, and at least one entry here is a known defect
    /// rather than a design choice.
    DisplayOnly(&'static str),
}

use FieldRole::{Consumed, DisplayOnly};

/// Today's truth, including its defects. `#394` freezes this; it fixes nothing.
const FIELD_ROLES: &[(&str, FieldRole)] = &[
    ("language", Consumed("hifi_music_details.language")),
    ("metadata", Consumed("hifi_zone_metadata.metadata")),
    ("code", DisplayOnly("machine-readable refusal classification; select recovery rather than submitting it as a tool argument")),
    // Zone identity closes the loop: every zone-scoped tool takes it.
    (
        "zone_id",
        Consumed("hifi_now_playing/hifi_control/hifi_play.zone_id"),
    ),
    (
        "zone_name",
        DisplayOnly("human label; every tool addresses a zone by zone_id, never by name"),
    ),
    (
        "state",
        DisplayOnly("playback or direct connection state; tools take actions, not state values"),
    ),
    (
        "volume",
        DisplayOnly("current level readout; hifi_control.value is the write path"),
    ),
    (
        "is_muted",
        DisplayOnly("mute readout with no corresponding write: hifi_control has no mute action"),
    ),
    (
        "repeat_mode",
        DisplayOnly("current repeat readout; hifi_control repeat_* actions are the write path"),
    ),
    (
        "shuffle",
        DisplayOnly("current shuffle readout; hifi_control shuffle_* actions are the write path"),
    ),
    ("title", Consumed("hifi_listening_history.recording")),
    ("artist", Consumed("hifi_listening_history.artist")),
    ("album", Consumed("hifi_listening_history.album")),
    ("recording_id", Consumed("hifi_listening_history.recording")),
    ("genres", Consumed("each genre in hifi_listening_history.genre")),
    ("group_by", Consumed("hifi_listening_history.group_by")),
    ("explicit_feedback", DisplayOnly("separate owner signals, not attributable to individual plays")),
    ("signal", Consumed("hifi_apple_music.signal")),
    ("rating", Consumed("hifi_apple_music.rating")),
    ("recorded_at", DisplayOnly("time of the explicit owner signal")),
    ("coverage", DisplayOnly("bounds and gaps for the scoped history")),
    ("retention_days", DisplayOnly("history retention policy")),
    ("observed_since", DisplayOnly("start of local observation")),
    ("oldest_play_at", DisplayOnly("earliest available play")),
    ("newest_play_at", DisplayOnly("latest available play")),
    ("limited", DisplayOnly("whether coverage has gaps")),
    ("roon_backfill", DisplayOnly("availability of imported Roon history")),
    ("unknown_zone_plays", DisplayOnly("plays without zone attribution")),
    ("matched_plays", DisplayOnly("match count before result limit")),
    ("truncated", DisplayOnly("whether the result limit omitted rows")),
    ("plays", DisplayOnly("newest matching observations")),
    ("started_at", DisplayOnly("play start in Unix seconds")),
    ("genre_source", DisplayOnly("provenance for genre labels")),
    ("observed_seconds", DisplayOnly("known listening time, not track duration")),
    ("completion_pct", DisplayOnly("observed fraction of playback")),
    ("groups", DisplayOnly("ranked listening summaries")),
    ("label", DisplayOnly("group identity depends on grouping dimension")),
    ("play_count", DisplayOnly("matching plays in this group")),
    ("last_played_at", DisplayOnly("latest play in this group")),
    (
        "subtitle",
        DisplayOnly("search-result label, same display-only role as `title`; see #396"),
    ),
    (
        "ref",
        Consumed(
            "hifi_play_ref.ref — the opaque token #396 added to hifi_search results. \
         `None` (omitted) when a result has no durable-enough handle to address later; \
         see McpSearchResult's own docs.",
        ),
    ),
    (
        "path",
        Consumed(
            "hifi_collections.path — the opaque browse-continuation token #533/#547 \
         added to CollectionItem, and #566 added to McpSearchResult so a navigable \
         hifi_search result (a real browsable hit, or a grouping row like \
         \"Albums · 35 Results\") can be opened the same way instead of being a dead \
         end. `None` (omitted) when a result is not navigable; see both structs' \
         own docs.",
        ),
    ),
    (
        "location",
        Consumed(
            "hifi_collections.location — the durable provider-neutral collection identity used by canonical Library URLs. Navigable collection and Roon search rows return it; clients pass it back to hifi_collections instead of depending on the short-lived path cursor.",
        ),
    ),
    (
        "breadcrumbs",
        DisplayOnly(
            "server-reconstructed labels and durable locations for the current collection lineage; the web Library renders them and navigates using each entry's location.",
        ),
    ),
    (
        "items",
        DisplayOnly(
            "collection page wrapper; actionable child fields close their own loops through location, path, and ref.",
        ),
    ),
    (
        "next_offset",
        Consumed(
            "hifi_collections.offset — the continuation position for the next page of the same collection location.",
        ),
    ),
    (
        "image",
        DisplayOnly(
            "artwork URL (#549 for hifi_collections rows, #573 for hifi_search hits): a \
         same-origin `/api/collections/image?ref=...` path over an opaque minted token, \
         fetched by a web client as an <img src>; no MCP tool takes an image as input.",
        ),
    ),
    // hifi_status / hifi_hqplayer_status readouts.
    ("session_id", Consumed("hifi_roon_connection.session_id")),
    (
        "direct",
        DisplayOnly("optional Roon connection grouping, not a connection identifier"),
    ),
    (
        "server",
        DisplayOnly("Roon server label; only the current session_id can target a change"),
    ),
    (
        "temporary",
        DisplayOnly("whether the direct connection lasts only for this pending registration"),
    ),
    (
        "writes_enabled",
        DisplayOnly("effective native write access for this session, distinct from the saved permission"),
    ),
    (
        "connected",
        DisplayOnly("boolean health readout; nothing takes a connection state as input"),
    ),
    (
        "host",
        DisplayOnly(
            "diagnostic address; configuring a host is an HTTP/settings concern, not an MCP tool",
        ),
    ),
    (
        "core_name",
        DisplayOnly("Roon core label for the operator; no tool selects a core"),
    ),
    (
        "roon",
        DisplayOnly("hifi_status grouping key, not a value a client passes anywhere"),
    ),
    (
        "hqplayer",
        DisplayOnly("hifi_status grouping key, not a value a client passes anywhere"),
    ),
    (
        "active_profile",
        DisplayOnly("active named HQPlayer configuration; None is the unnamed base configuration"),
    ),
    (
        "pipeline",
        DisplayOnly("hifi_hqplayer_status grouping key wrapping the pipeline readout"),
    ),
    (
        "options",
        DisplayOnly("HQPlayer current choices; clients use them to choose a value for hifi_hqplayer_set_pipeline"),
    ),
    (
        "options_unavailable_reason",
        DisplayOnly("reason HQPlayer choices are unavailable; clients must not infer choices from absence"),
    ),
    ("current", Consumed("hifi_hqplayer_set_pipeline.value")),
    ("choices", Consumed("hifi_hqplayer_set_pipeline.value")),
    ("mode", Consumed("hifi_hqplayer_set_pipeline.setting='mode'")),
    ("samplerate", Consumed("hifi_hqplayer_set_pipeline.setting='samplerate'")),
    ("filter1x", Consumed("hifi_hqplayer_set_pipeline.setting='filter1x'")),
    ("filterNx", Consumed("hifi_hqplayer_set_pipeline.setting='filterNx'")),
    ("junk_filter", Consumed("hifi_hqplayer_set_pipeline.setting='junk_filter'")),
    ("matrix_profile", Consumed("hifi_hqplayer_set_pipeline.setting='matrix_profile'")),
    ("convolution", Consumed("hifi_hqplayer_set_pipeline.setting='convolution'")),
    ("adaptive_volume", Consumed("hifi_hqplayer_set_pipeline.setting='adaptive_volume'")),
    ("repeat", Consumed("hifi_hqplayer_set_pipeline.setting='repeat'")),
    ("random", Consumed("hifi_hqplayer_set_pipeline.setting='random'")),
    (
        "filter",
        DisplayOnly(
            "pipeline readout; hifi_hqplayer_set_pipeline writes it via \
         setting='filter1x'/'filterNx', which is a different name",
        ),
    ),
    (
        "shaper",
        Consumed("hifi_hqplayer_set_pipeline.setting='shaper'"),
    ),
    (
        "rate",
        Consumed("hifi_hqplayer_set_pipeline.setting='rate'"),
    ),
    // -------------------------------------------------------------------------
    // The #395 envelope, carried on `structuredContent`.
    //
    // These are classified here rather than exempted because the guardrail's rule
    // — nothing is returned that a client cannot act on — applies to the
    // structured payload at least as much as to the text. See the extension in
    // `no_tool_returns_an_unclassified_field`.
    // -------------------------------------------------------------------------
    (
        "schema",
        DisplayOnly(
            "envelope version marker (uhc.mcp.envelope/N). A client branches on it to \
         decide how to read the rest; it is not passed back to any tool. The bump \
         rule lives in src/mcp/envelope.rs.",
        ),
    ),
    (
        "outcome",
        DisplayOnly(
            "ok/accepted/unsupported/invalid/error. The whole point of #221: a model \
         branches on it instead of guessing from prose. Not an input anywhere.",
        ),
    ),
    (
        "tool",
        DisplayOnly(
            "echoes which tool answered, so a client correlating several calls (or #397 \
         reading a resource with no request to pair with) does not have to track it",
        ),
    ),
    (
        "operation",
        DisplayOnly(
            "the server's normalized name for what it did — `prev` reported as \
         `previous`. Not a tool input: hifi_control.action is the write path, and \
         this is its resolution.",
        ),
    ),
    (
        "params",
        DisplayOnly(
            "wrapper for the resolved parameters. Its KEYS are always declared inputs \
         of the tool (asserted by envelope_params_use_only_declared_tool_parameters), \
         so everything inside it closes a loop even though the wrapper itself does not.",
        ),
    ),
    (
        "scope",
        DisplayOnly("wrapper for what the call acted on: provider, zone_id, zone_name"),
    ),
    ("provider", Consumed("hifi_listening_history.provider")),
    (
        "observed",
        DisplayOnly("wrapper for state read back after a write"),
    ),
    (
        "read_from",
        DisplayOnly(
            "provenance of the read-back, `aggregator` today. Named read_from rather \
         than source so it does not collide with hifi_search.source in this table. \
         #400 adds adapter-sourced queue reads.",
        ),
    ),
    (
        "as_of_ms",
        DisplayOnly(
            "when the aggregator last updated this zone. Present so a client can judge \
         staleness itself, because #395 forbids claiming verification the adapters \
         cannot do — this is the honest alternative to a `verified` flag.",
        ),
    ),
    (
        "zone",
        DisplayOnly(
            "wrapper holding the read-back zone; its fields are the same now-playing \
         readout hifi_now_playing returns",
        ),
    ),
    ("refusal", DisplayOnly("wrapper for why a call was refused")),
    ("retry_safe", DisplayOnly("false when replaying a possibly applied write is unsafe")),
    ("reconcile_with", DisplayOnly("names the read tool to call instead of repeating the write")),
    (
        "reason",
        DisplayOnly(
            "provider_limitation / not_implemented / invalid_parameter / unknown_target \
         / backend_error / outcome_unknown. Each implies a different client action, which is the test \
         for whether a distinction earns its place.",
        ),
    ),
    (
        "detail",
        DisplayOnly(
            "the envelope's own sentence explaining the refusal. Deliberately NOT a \
         copy of the frozen prose: where the prose misleads (OpenHome volume) this \
         says the true thing.",
        ),
    ),
    (
        "alternatives",
        Consumed(
            "each entry is a callable tool invocation, e.g. \"hifi_play action=queue\" \
         (asserted by unsupported_refusals_name_the_operation_and_an_alternative)",
        ),
    ),
    (
        "tracked_by",
        DisplayOnly(
            "the UHC issue that will implement a not_implemented capability. A model \
         cannot act on it, but it is what makes \"not yet\" a claim an operator can \
         check rather than an excuse.",
        ),
    ),
    (
        "parameter",
        Consumed(
            "names the tool input the client must correct; asserted to be a parameter \
         the tool actually declares",
        ),
    ),
    (
        "accepted",
        Consumed("the values the named parameter accepts — the client resends with one"),
    ),
    (
        "discover_with",
        Consumed("names the tool that enumerates valid values, e.g. hifi_zones for zone_id"),
    ),
    (
        "data",
        DisplayOnly(
            "wrapper for the tool's own payload; the same JSON the human text carries. \
         #397 projects this verbatim as resource contents.",
        ),
    ),
    (
        "message",
        DisplayOnly(
            "hifi_play's adapter-authored prose, the only record of WHICH item matched, \
         because search results have no addressable identifier until #396. Prose, \
         not parsed — #396 replaces it with an opaque ref.",
        ),
    ),
    // The keys inside `params`. Every one is a tool input by construction — that
    // is what envelope_params_use_only_declared_tool_parameters enforces — so they
    // are all Consumed, naming the tools that take them.
    ("action", Consumed("hifi_control.action / hifi_play.action")),
    (
        "value",
        Consumed("hifi_control.value / hifi_hqplayer_set_pipeline.value"),
    ),
    ("query", Consumed("hifi_search.query / hifi_play.query")),
    ("source", Consumed("hifi_search.source / hifi_play.source")),
    ("profile", Consumed("hifi_hqplayer_load_profile.profile")),
    ("setting", Consumed("hifi_hqplayer_set_pipeline.setting / hifi_admin.setting")),
    ("enabled", Consumed("hifi_admin.enabled")),
    // -------------------------------------------------------------------------
    // hifi_capabilities (#398). The payload is two sections because capability
    // state is a function of provider, not of zone.
    // -------------------------------------------------------------------------
    (
        "zones",
        DisplayOnly(
            "wrapper listing each zone with the provider whose capability table applies to \
         it. The zone_id inside it is consumed by every zone-scoped tool; the wrapper is \
         the join key between the two sections.",
        ),
    ),
    (
        "providers",
        DisplayOnly(
            "wrapper holding one capability table per provider. Deduplicated out of `zones` \
         on purpose: repeating 18 identical entries per zone would imply a per-zone \
         precision UHC does not have.",
        ),
    ),
    (
        "capabilities",
        DisplayOnly("wrapper for one provider's capability entries, in vocabulary order"),
    ),
    (
        "music_actions",
        DisplayOnly("per-zone map of registered tool names to their available actions"),
    ),
    ("playback_settings", DisplayOnly("live per-player capabilities and permitted writes")),
    ("sleep_timer", Consumed("hifi_control.action")),
    ("crossfade", Consumed("hifi_control.action")),
    ("read", DisplayOnly("whether a setting can currently be observed")),
    ("write", DisplayOnly("whether changes are permitted for this setting")),
    ("max_minutes", Consumed("hifi_control.minutes")),
    ("max_seconds", Consumed("hifi_control.seconds")),
    ("library_filters", Consumed("hifi_library.filters")),
    ("library_sorts", Consumed("hifi_library.sort")),
    ("albums", Consumed("hifi_library.action")),
    ("tracks", Consumed("hifi_library.action")),
    ("hifi_album", Consumed("hifi_album.action")),
    ("hifi_artist", Consumed("hifi_artist.action")),
    ("hifi_control", Consumed("hifi_control.action")),
    ("hifi_favorites", Consumed("hifi_favorites.action")),
    ("hifi_library", Consumed("hifi_library.action")),
    ("hifi_now_playing", Consumed("hifi_now_playing.extended")),
    ("hifi_play", Consumed("hifi_play.action")),
    ("hifi_play_ref", Consumed("hifi_play_ref.action")),
    ("hifi_playlist", Consumed("hifi_playlist.action")),
    ("hifi_profiles", DisplayOnly("indicates that profile discovery is available for this zone")),
    ("hifi_queue", Consumed("hifi_queue.action")),
    (
        "capability",
        DisplayOnly(
            "the capability's name (transport, browse, queue_reorder, ...). Not a tool input: \
         a client acts by calling the tool that performs it, and `support` is what tells it \
         whether to bother. The vocabulary is pinned in EXPECTED_CAPABILITIES.",
        ),
    ),
    (
        "support",
        DisplayOnly(
            "supported / unsupported / not_implemented. Named `support` rather than `state` \
         because `state` already means a zone's playback state everywhere else in this \
         surface, and one field name meaning two things is how a client parses the wrong \
         one. A model branches on it before acting rather than after failing.",
        ),
    ),
    (
        "has_volume_control",
        DisplayOnly(
            "whether the aggregator currently holds a volume control for this zone. An \
         OBSERVATION, not a capability: false means either 'this output has no volume \
         control' or 'no volume has been read yet', and UHC cannot tell those apart. \
         Reported beside the per-provider volume capability so a client can weigh both, \
         rather than resolved by guessing — see src/mcp/capabilities.rs.",
        ),
    ),
];

/// Collect every key name reachable in a JSON value, at any depth.
fn collect_keys(value: &Value, into: &mut std::collections::BTreeSet<String>) {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                into.insert(k.clone());
                collect_keys(v, into);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_keys(item, into);
            }
        }
        _ => {}
    }
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn no_tool_returns_an_unclassified_field() {
    let h = LmsHarness::start().await;
    let zone_id = h.zone_id();

    // Drive every tool that returns structured data, with a live LMS zone so the
    // zone and now-playing payloads are fully populated rather than empty.
    let structured_calls: Vec<(&str, Value)> = vec![
        ("hifi_zones", json!({})),
        ("hifi_now_playing", json!({ "zone_id": zone_id.clone() })),
        ("hifi_status", json!({})),
        ("hifi_admin", json!({"action":"settings_read"})),
        ("hifi_hqplayer_status", json!({})),
        // #398. Driven both ways: the all-zones form is the only call that emits
        // every provider's table, and the single-zone form is the only one that
        // emits `has_volume_control` for a zone the aggregator actually holds.
        ("hifi_capabilities", json!({})),
        ("hifi_capabilities", json!({ "zone_id": zone_id })),
        (
            "hifi_zone_metadata",
            json!({ "zone_id": zone_id, "action": "read" }),
        ),
    ];

    save_admin_permission(&h.app, true).await;
    let mut returned = std::collections::BTreeSet::new();
    for (tool, args) in structured_calls {
        let result = h.app.call_tool(tool, args).await;
        let text = result_text(&result);
        let parsed: Value = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("{tool} must return JSON: {e}\n{text}"));
        collect_keys(&parsed, &mut returned);

        // #395 extension: the envelope is returned data too, so the guardrail
        // applies to it. Without this, every envelope field would be
        // unclassified and this test would still pass — the rule would silently
        // stop covering the newer half of the response.
        if let Some(envelope) = result.get("structuredContent") {
            collect_keys(envelope, &mut returned);
        }
    }

    let history = history_with_apple_play().await;
    for args in [
        json!({"zone_id":"applemusic:owner"}),
        json!({"zone_id":"applemusic:owner", "group_by":"recording"}),
    ] {
        let result = history.call_tool("hifi_listening_history", args).await;
        collect_keys(&result["structuredContent"], &mut returned);
    }

    // Envelope shapes the reads above cannot reach: every refusal variant's
    // fields, every `params` key, and the write path's `observed`. Driven rather
    // than listed, so a renamed field is caught instead of quietly reclassified.
    for (tool, args) in [
        // Explicit optional Cloud context refusal; its language and code are also data.
        (
            "hifi_music_details",
            json!({"zone_id":"roon:absent-context", "language":"en"}),
        ),
        // One call per Refusal variant.
        ("hifi_now_playing", json!({ "zone_id": "roon:nope" })), // unknown_target
        (
            // not_implemented, and since #398 this is the only path that produces
            // one: an `hqplayer:` zone, which hifi_zones lists and hifi_control
            // cannot reach. It used to be OpenHome volume, which is now wired.
            "hifi_control",
            json!({ "zone_id": "hqplayer:desktop", "action": "play" }),
        ),
        (
            "hifi_play", // provider_limitation
            json!({ "query": "q", "zone_id": "lms:aa:bb:cc:dd:ee:ff", "action": "radio" }),
        ),
        (
            "hifi_hqplayer_set_pipeline", // invalid_parameter
            json!({ "setting": "nope", "value": "x" }),
        ),
        // Remaining `params` keys: query + source (Roon route), profile.
        ("hifi_search", json!({ "query": "q" })),
        ("hifi_hqplayer_load_profile", json!({ "profile": "p" })),
        // A successful write, for `observed`.
        (
            "hifi_control",
            json!({ "zone_id": zone_id.clone(), "action": "play" }),
        ),
    ] {
        let result = h.app.call_tool(tool, args).await;
        if let Some(envelope) = result.get("structuredContent") {
            collect_keys(envelope, &mut returned);
        }
    }

    // A disconnected adapter cannot lose a response after a wire write.
    collect_keys(
        &queue_simulation::simulate(queue_peer::Fault::RemoveNeighbour).await,
        &mut returned,
    );

    // Two response shapes cannot be reached over the wire here: hifi_search needs
    // a live music library, and McpPipelineStatus only serializes when HQPlayer is
    // connected with a running pipeline.
    //
    // Their fields are collected by serializing the production types rather than
    // by listing names in a comment. A hand-written list would have a hole exactly
    // where it matters most: renaming McpSearchResult::subtitle would leave
    // `subtitle` classified and the new name unnoticed — and McpSearchResult is
    // the struct #396 exists to change.
    collect_keys(
        &serde_json::to_value(McpSearchResult {
            title: String::new(),
            subtitle: None,
            // #396: `Some` here so the new field is collected and must be
            // classified below, exactly like `title`/`subtitle` above.
            r#ref: Some(String::new()),
            // #566: same reasoning as `ref` above -- `Some` so `path` is
            // collected and must be classified below too.
            path: Some(String::new()),
            // Durable canonical Library location, separate from the
            // short-lived MCP browse continuation above.
            location: Some(String::new()),
            // #573 defect 10: same again -- `Some` so `image` is collected
            // and must be classified below.
            image: Some(String::new()),
        })
        .expect("McpSearchResult must serialize"),
        &mut returned,
    );
    // Collection pages are not otherwise exercised in this inventory test.
    // Serialize the web API's exact mirror so its page wrappers and durable
    // breadcrumb field remain classified.
    collect_keys(
        &serde_json::to_value(unified_hifi_control::app::api::CollectionPage::default())
            .expect("CollectionPage must serialize"),
        &mut returned,
    );
    collect_keys(
        &serde_json::to_value(McpPipelineStatus {
            state: String::new(),
            mode: String::new(),
            filter: String::new(),
            shaper: String::new(),
            rate: 0,
        })
        .expect("McpPipelineStatus must serialize"),
        &mut returned,
    );
    let selection = || McpHqpSelection {
        current: String::new(),
        choices: Vec::new(),
    };
    collect_keys(
        &serde_json::to_value(McpHqpOptions {
            mode: selection(),
            samplerate: selection(),
            filter1x: selection(),
            filter_nx: selection(),
            shaper: selection(),
            junk_filter: selection(),
            matrix_profile: selection(),
            convolution: false,
            adaptive_volume: false,
            repeat: String::new(),
            random: false,
        })
        .expect("McpHqpOptions must serialize"),
        &mut returned,
    );
    // The disconnected test adapter has no direct session. Include both optional
    // fields from the shared status type to exercise their roles in discovery.
    collect_keys(
        &json!({"direct": unified_hifi_control::app::api::RoonDirectStatus {
            state: "connected".into(),
            session_id: Some("session".into()),
            server: Some("Core".into()),
            temporary: false,
            writes_enabled: false,
        }}),
        &mut returned,
    );
    // #395: hifi_play's success payload. Same reasoning — its success path needs a
    // live music library, which no mock provides, so serialize the production type
    // rather than trusting a comment.
    collect_keys(
        &serde_json::to_value(McpPlayResult {
            message: String::new(),
        })
        .expect("McpPlayResult must serialize"),
        &mut returned,
    );

    let unclassified: Vec<&String> = returned
        .iter()
        .filter(|f| !FIELD_ROLES.iter().any(|(name, _)| *name == f.as_str()))
        .collect();
    assert!(
        unclassified.is_empty(),
        "MCP tools return field(s) {unclassified:?} that are neither consumed by a \
         tool input nor classified as display-only.\n\n\
         AGENTS.md: \"No orphaned fields - Don't return data (like item_key) that \
         can't be used by any tool.\"\n\n\
         Add each one to FIELD_ROLES in tests/mcp_contract.rs, either as \
         Consumed(\"<tool>.<param>\") or as DisplayOnly with a real reason. If the \
         honest reason is \"a client cannot act on this\", the field is the bug."
    );

    // Every display-only justification must actually say something.
    //
    // This measures length, not content, and a proxy can be gamed by padding. It
    // is kept because it does real work — it caught "Roon core label" (exactly 15
    // characters) and forced the reasons to be rewritten into something a reader
    // can act on. If you are here because this failed, the fix is a better reason,
    // not a longer one.
    for (field, role) in FIELD_ROLES {
        if let DisplayOnly(reason) = role {
            assert!(
                reason.len() > 15,
                "{field}: display-only fields need a real reason, not {reason:?}"
            );
        }
    }

    // Guard against the table rotting into a list of fields nothing returns.
    let stale: Vec<&str> = FIELD_ROLES
        .iter()
        .map(|(name, _)| *name)
        .filter(|name| !returned.contains(*name))
        .collect();
    assert!(
        stale.is_empty(),
        "FIELD_ROLES lists field(s) {stale:?} that no tool returns any more — \
         remove them so the table stays evidence rather than folklore"
    );

    h.stop().await;
}

// =============================================================================
// 9. The human-readable text of all 10 tools, pinned byte for byte (#395)
// =============================================================================
//
// Issue #395 adds a structured result envelope to every tool. Its hard
// constraint is that the envelope is *added* and the existing text is never
// substituted, so this section pins the text before any envelope code exists.
//
// The fixture below is generated at commit 06821cb — the tip of #394, with no
// envelope in the tree. `git log --follow tests/fixtures/mcp_tool_text.json`
// should therefore show exactly one commit, made before the envelope landed. A
// later commit touching it means the additive contract broke and the fixture was
// regenerated to hide it.
//
// Cases are chosen to be deterministic with every adapter disconnected: no
// hosts, ports, timestamps or discovery results appear in any expected string.
// LMS success text is pinned separately, against the mock server.

/// Every tool, with the calls whose text is deterministic offline.
///
/// Read as a coverage matrix: all 10 tools appear, and between them all four
/// refusal classes #395 must distinguish (provider cannot / not yet implemented
/// in UHC / this failed / your input was invalid) are represented.
const TOOL_TEXT_CASES: &[(&str, &str, fn() -> Value)] = &[
    // hifi_zones — empty read.
    ("hifi_zones/empty", "hifi_zones", || json!({})),
    // hifi_now_playing — the zone id names nothing.
    (
        "hifi_now_playing/unknown_zone",
        "hifi_now_playing",
        || json!({ "zone_id": UNKNOWN_ROON_ZONE }),
    ),
    // hifi_control — backend failure, all four routing targets.
    (
        "hifi_control/roon_disconnected",
        "hifi_control",
        || json!({ "zone_id": UNKNOWN_ROON_ZONE, "action": "play" }),
    ),
    (
        "hifi_control/lms_unconfigured",
        "hifi_control",
        || json!({ "zone_id": "lms:aa:bb:cc:dd:ee:ff", "action": "play" }),
    ),
    (
        "hifi_control/openhome_unknown_device",
        "hifi_control",
        || json!({ "zone_id": "openhome:abc", "action": "play" }),
    ),
    (
        "hifi_control/upnp_unknown_renderer",
        "hifi_control",
        || json!({ "zone_id": "upnp:abc", "action": "play" }),
    ),
    // hifi_control — volume_set with no value.
    (
        "hifi_control/volume_set_without_value",
        "hifi_control",
        || json!({ "zone_id": UNKNOWN_ROON_ZONE, "action": "volume_set" }),
    ),
    // hifi_control — volume. #398 wired both of these, so their text is now the
    // adapter's own answer. See TEXT_CORRECTIONS.
    (
        "hifi_control/volume_openhome",
        "hifi_control",
        || json!({ "zone_id": "openhome:abc", "action": "volume_set", "value": 30 }),
    ),
    (
        "hifi_control/volume_upnp",
        "hifi_control",
        || json!({ "zone_id": "upnp:abc", "action": "volume_set", "value": 30 }),
    ),
    // hifi_control — volume for a prefix that names no adapter at all. #398
    // replaced the zone-type claim with one that names the prefix.
    (
        "hifi_control/volume_unknown_prefix",
        "hifi_control",
        || json!({ "zone_id": "sonos:abc", "action": "volume_set", "value": 30 }),
    ),
    // hifi_control — relative volume, defaulted delta, reaching the Roon path.
    (
        "hifi_control/volume_up_defaulted",
        "hifi_control",
        || json!({ "zone_id": UNKNOWN_ROON_ZONE, "action": "volume_up" }),
    ),
    // hifi_control — an action no adapter knows.
    //
    // **The label has inverted and is deliberately not renamed.** It was accurate
    // for #395: the OpenHome adapter resolved the device before matching the
    // action, so offline the call never reached action dispatch and the text was
    // "Device not found". #398 closed the action set, so the action is now
    // rejected *before* the zone is even classified — the label's premise is the
    // opposite of the truth. Renaming the key would mean rewriting
    // `mcp_tool_text.json`, and keeping that file untouched is the stronger
    // guarantee: the correction is recorded in TEXT_CORRECTIONS with both the old
    // and new strings, where a reader can see exactly what changed.
    (
        "hifi_control/unknown_action_never_reaches_dispatch",
        "hifi_control",
        || json!({ "zone_id": "openhome:abc", "action": "frobnicate" }),
    ),
    // hifi_search — failure on both routes.
    (
        "hifi_search/roon_disconnected",
        "hifi_search",
        || json!({ "query": "Eagles" }),
    ),
    (
        "hifi_search/lms_unconfigured",
        "hifi_search",
        || json!({ "query": "Eagles", "zone_id": "lms:aa:bb:cc:dd:ee:ff" }),
    ),
    // hifi_play — LMS has no radio mode.
    (
        "hifi_play/lms_radio_unsupported",
        "hifi_play",
        || json!({ "query": "Kind of Blue", "zone_id": "lms:aa:bb:cc:dd:ee:ff", "action": "radio" }),
    ),
    (
        "hifi_play/roon_disconnected",
        "hifi_play",
        || json!({ "query": "Eagles", "zone_id": UNKNOWN_ROON_ZONE }),
    ),
    // hifi_status — deterministic read.
    ("hifi_status/disconnected", "hifi_status", || json!({})),
    // The four HQPlayer tools.
    (
        "hifi_hqplayer_status/disconnected",
        "hifi_hqplayer_status",
        || json!({}),
    ),
    (
        "hifi_hqplayer_profiles/empty",
        "hifi_hqplayer_profiles",
        || json!({}),
    ),
    (
        "hifi_hqplayer_load_profile/disconnected",
        "hifi_hqplayer_load_profile",
        || json!({ "profile": "4x-Sinc-L" }),
    ),
    (
        "hifi_hqplayer_set_pipeline/disconnected",
        "hifi_hqplayer_set_pipeline",
        || json!({ "setting": "mode", "value": "PCM" }),
    ),
    // hifi_hqplayer_set_pipeline — two distinct offending parameters.
    (
        "hifi_hqplayer_set_pipeline/unknown_setting",
        "hifi_hqplayer_set_pipeline",
        || json!({ "setting": "oversampling", "value": "8x" }),
    ),
    (
        "hifi_hqplayer_set_pipeline/invalid_rate",
        "hifi_hqplayer_set_pipeline",
        || json!({ "setting": "samplerate", "value": "not-a-number" }),
    ),
    // Added by #398, so its expected text is in TEXT_ADDITIONS rather than in the
    // pre-envelope fixture. This exercises the direct HQPlayer route when the
    // requested instance is not configured.
    (
        "hifi_control/hqplayer_zone_not_wired",
        "hifi_control",
        || json!({ "zone_id": "hqplayer:desktop", "action": "play" }),
    ),
];

/// Cases #398 adds, with their expected text.
///
/// A third category alongside the fixture and [`TEXT_CORRECTIONS`], for the same
/// reason: `mcp_tool_text.json` is not edited, so a case that postdates it needs
/// its expected value stated somewhere a reader can see. Every string a tool
/// returns is therefore accounted for in exactly one of the three places.
const TEXT_ADDITIONS: &[(&str, &str)] = &[(
    "hifi_control/hqplayer_zone_not_wired",
    "Error: HQPlayer instance 'desktop' is not configured",
)];

/// Every string #398 changes, with the value it replaces.
///
/// # Why this table exists instead of a regenerated fixture
///
/// #398's acceptance criteria require correcting prose that #395 froze — the
/// refusal `"Volume control not supported for this zone type"` is a false claim
/// about two providers, and `other => other` produced a refusal that never named
/// the action. So four strings change, and the honest way to record that is not to
/// rerun `UPDATE_MCP_FIXTURES=1` and let a green suite imply nothing happened.
///
/// Instead `tests/fixtures/mcp_tool_text.json` stays **byte-for-byte untouched**
/// (`git log --follow` on it still shows the two #395 commits and nothing else),
/// and every change is listed here with `before` **and** `after`.
/// [`tool_text_matches_the_fixture_except_for_398s_listed_corrections`] asserts
/// both halves: that each `before` equals the untouched fixture value — so this
/// table cannot quietly claim to be correcting something else — and that each
/// `after` is what the server now returns.
///
/// `(fixture key, the string #395 froze, the string #398 replaces it with)`
const TEXT_CORRECTIONS: &[(&str, &str, &str)] = &[
    (
        "hifi_control/volume_set_without_value",
        "Error: volume_set requires a value (0-100)",
        "Error: volume_set requires a value (0-100, or dB for HQPlayer)",
    ),
    // #398 wires the MCP volume path to the OpenHome and UPnP adapters, which
    // implement vol_abs/vol_rel and have been reachable over HTTP all along. The
    // old string claimed a provider limitation that does not exist.
    (
        "hifi_control/volume_openhome",
        "Error: Volume control not supported for this zone type",
        "Error: Volume error: Device not found: abc",
    ),
    (
        "hifi_control/volume_upnp",
        "Error: Volume control not supported for this zone type",
        "Error: Volume error: Renderer not found: abc",
    ),
    // The same string was also used for a zone id whose prefix names no adapter,
    // where it blamed "this zone type" for a fault in the client's zone id. #395
    // recorded that its envelope deliberately contradicted the prose, and left the
    // prose to #398.
    (
        "hifi_control/volume_unknown_prefix",
        "Error: Volume control not supported for this zone type",
        "Error: Zone id 'sonos:abc' uses the prefix 'sonos:', which names no adapter. \
         Accepted prefixes: roon:, lms:, openhome:, upnp:, hqplayer:, applemusic:, spotify:, musicassistant:. Call hifi_zones for \
         valid zone ids.",
    ),
    // `other => other` forwarded any action string to the adapter, so offline the
    // client was told about a device rather than about its typo.
    (
        "hifi_control/unknown_action_never_reaches_dispatch",
        "Error: Control error: Device not found: abc",
        "Error: Unknown action 'frobnicate'. Valid actions: play, pause, playpause, next, \
         previous, prev, volume_set, volume_up, volume_down, repeat_off, repeat_context, \
         repeat_track, shuffle_on, shuffle_off, seek.",
    ),
    (
        "hifi_hqplayer_set_pipeline/unknown_setting",
        "Error: Unknown setting: oversampling. Valid: mode, samplerate, filter1x, filterNx, shaper, dither",
        "Error: Unknown setting: oversampling. Valid: mode, samplerate, filter1x, filterNx, shaper, dither, junk_filter, matrix_profile, convolution, adaptive_volume, repeat, random",
    ),
    (
        "hifi_hqplayer_profiles/empty",
        "[]",
        "Error: Failed to list profiles: Web credentials not configured",
    ),
    (
        "hifi_hqplayer_status/disconnected",
        "{\n  \"connected\": false,\n  \"host\": null,\n  \"pipeline\": null\n}",
        "{\n  \"connected\": false,\n  \"host\": null,\n  \"active_profile\": null,\n  \"pipeline\": null,\n  \"options\": null,\n  \"options_unavailable_reason\": null\n}",
    ),
];

/// The exact text every tool returns: byte-identical to the pre-envelope fixture
/// except for the four strings #398 corrects, each listed with what it replaced.
///
/// #395's central guarantee was that the envelope *accompanied* the text rather
/// than replacing it, and that still holds — every string here is either the
/// fixture's or a [`TEXT_CORRECTIONS`] entry, and there is no third possibility.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn tool_text_matches_the_fixture_except_for_398s_listed_corrections() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    let fixture: Value = serde_json::from_str(
        &std::fs::read_to_string(fixture_path("mcp_tool_text.json"))
            .expect("the pre-envelope text fixture must exist"),
    )
    .expect("the text fixture must be JSON");

    // Half one: each correction's `before` is really what the fixture says. This
    // is what stops the table from being a place to launder an unrelated change.
    for (label, before, _) in TEXT_CORRECTIONS {
        assert_eq!(
            fixture.get(label).and_then(Value::as_str),
            Some(*before),
            "{label}: TEXT_CORRECTIONS claims to replace {before:?}, but the untouched \
             fixture does not say that. Either the fixture was edited — it must not be — \
             or this entry is describing a change that is not the one being made."
        );
    }

    // Half two: every case returns the fixture's string, its correction's, or the
    // value declared for a case #398 added. Exactly one of three, never a fourth.
    for (label, tool, args) in TOOL_TEXT_CASES {
        let actual = result_text(&app.call_tool(tool, args()).await);
        let correction = TEXT_CORRECTIONS
            .iter()
            .find(|(l, _, _)| l == label)
            .map(|(_, _, after)| *after);
        let addition = TEXT_ADDITIONS
            .iter()
            .find(|(l, _)| l == label)
            .map(|(_, text)| *text);
        assert!(
            !(correction.is_some() && addition.is_some()),
            "{label}: a case cannot be both corrected and added"
        );
        match (correction, addition) {
            (Some(after), _) => assert_eq!(
                actual, after,
                "{label}: #398 corrects this string, and it does not match the correction"
            ),
            (_, Some(expected)) => assert_eq!(
                actual, expected,
                "{label}: #398 adds this case, and its text does not match TEXT_ADDITIONS"
            ),
            (None, None) => assert_eq!(
                actual,
                fixture
                    .get(label)
                    .and_then(Value::as_str)
                    .unwrap_or_else(|| panic!("{label} is missing from the text fixture")),
                "{label}: this string is NOT one #398 corrects, so it must be byte-identical \
                 to the pre-envelope fixture. If the change is intended, add it to \
                 TEXT_CORRECTIONS with the string it replaces — do not regenerate the fixture."
            ),
        }
    }

    // No stale corrections: a table entry for a case that no longer differs reads
    // as a change still being made when it is not.
    let case_labels: std::collections::BTreeSet<&str> =
        TOOL_TEXT_CASES.iter().map(|(label, _, _)| *label).collect();
    for (label, before, after) in TEXT_CORRECTIONS {
        assert!(
            case_labels.contains(label),
            "TEXT_CORRECTIONS lists {label}, which TOOL_TEXT_CASES does not exercise"
        );
        assert_ne!(before, after, "{label}: a correction that changes nothing");
    }
    // An "addition" that the fixture already covers is a correction in disguise.
    for (label, _) in TEXT_ADDITIONS {
        assert!(
            case_labels.contains(label),
            "TEXT_ADDITIONS lists {label}, which TOOL_TEXT_CASES does not exercise"
        );
        assert!(
            fixture.get(label).is_none(),
            "{label} is in the pre-envelope fixture, so it is not an addition — if its text \
             changed, record it in TEXT_CORRECTIONS with the string it replaces"
        );
    }

    // The ten tools that predate #398 keep their text pinned. `hifi_capabilities`
    // is deliberately absent: its text is a long derived payload, and byte-pinning
    // it here would duplicate the AGENTS.md matrix block, which is a byte
    // comparison against a committed file of exactly this data
    // (`agents_md_capability_matrix_matches_the_derived_data`).
    let covered: std::collections::BTreeSet<&str> =
        TOOL_TEXT_CASES.iter().map(|(_, tool, _)| *tool).collect();
    assert_eq!(
        covered.len(),
        10,
        "the ten pre-#398 tools must have their text pinned; covered: {covered:?}"
    );
    assert!(
        !covered.contains("hifi_capabilities"),
        "if hifi_capabilities is added here, the fixture has to be regenerated — pin it \
         through the AGENTS.md matrix instead"
    );
}

/// Exactly one content block per tool result.
///
/// `result_text` in this file concatenates every text block with `\n`, so a
/// second block would change the text a client reads while every `starts_with`
/// assertion above stayed green. #395 chose `structuredContent` over a second
/// JSON text block precisely to avoid that; this asserts the choice rather than
/// trusting it.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn every_tool_result_has_exactly_one_content_block() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    for (label, tool, args) in TOOL_TEXT_CASES {
        let result = app.call_tool(tool, args()).await;
        let content = result
            .get("content")
            .and_then(Value::as_array)
            .unwrap_or_else(|| panic!("{label}: result must carry a content array: {result}"));
        assert_eq!(
            content.len(),
            1,
            "{label}: exactly one content block, or the human-readable text changes; \
             got {content:?}"
        );
        assert_eq!(
            content[0].get("type"),
            Some(&json!("text")),
            "{label}: the single content block must stay a text block"
        );
    }
}

// =============================================================================
// 10. The envelope itself (#395)
// =============================================================================
//
// The envelope rides `CallToolResult.structured_content` -> wire
// `structuredContent`. Section 9 proves the text did not change; this section
// proves something was actually added, and that what was added is honest.
//
// `EXPECTED_ENVELOPES` below is the coverage matrix. It is a table rather than a
// pile of individual tests so that a missing outcome or an unclassified refusal
// reason is a visible gap in one place.

/// The envelope a client receives from every case in [`TOOL_TEXT_CASES`].
///
/// `(label, expected outcome, expected refusal reason or None)`. Keyed by the same
/// labels as the text fixture, so the two tables describe the same calls and a
/// case cannot be pinned for text but not for structure.
const EXPECTED_ENVELOPES: &[(&str, &str, Option<&str>)] = &[
    ("hifi_zones/empty", "ok", None),
    (
        "hifi_now_playing/unknown_zone",
        "invalid",
        Some("unknown_target"),
    ),
    (
        "hifi_control/roon_disconnected",
        "error",
        Some("backend_error"),
    ),
    (
        "hifi_control/lms_unconfigured",
        "error",
        Some("backend_error"),
    ),
    (
        "hifi_control/openhome_unknown_device",
        "error",
        Some("backend_error"),
    ),
    (
        "hifi_control/upnp_unknown_renderer",
        "error",
        Some("backend_error"),
    ),
    (
        "hifi_control/volume_set_without_value",
        "invalid",
        Some("invalid_parameter"),
    ),
    // #398 wired both, so the refusal is gone and the adapter's own failure is
    // what a client now sees. Was `unsupported` / `not_implemented` in #395.
    (
        "hifi_control/volume_openhome",
        "error",
        Some("backend_error"),
    ),
    ("hifi_control/volume_upnp", "error", Some("backend_error")),
    (
        "hifi_control/volume_unknown_prefix",
        "invalid",
        Some("invalid_parameter"),
    ),
    (
        "hifi_control/volume_up_defaulted",
        "error",
        Some("backend_error"),
    ),
    // #398 closed the action set, so this is now the client's fault to fix rather
    // than a backend failure it never caused. Was `error` / `backend_error`.
    (
        "hifi_control/unknown_action_never_reaches_dispatch",
        "invalid",
        Some("invalid_parameter"),
    ),
    (
        "hifi_search/roon_disconnected",
        "error",
        Some("backend_error"),
    ),
    (
        "hifi_search/lms_unconfigured",
        "error",
        Some("backend_error"),
    ),
    (
        "hifi_play/lms_radio_unsupported",
        "unsupported",
        Some("provider_limitation"),
    ),
    (
        "hifi_play/roon_disconnected",
        "error",
        Some("backend_error"),
    ),
    ("hifi_status/disconnected", "ok", None),
    ("hifi_hqplayer_status/disconnected", "ok", None),
    (
        "hifi_hqplayer_profiles/empty",
        "error",
        Some("backend_error"),
    ),
    (
        "hifi_hqplayer_load_profile/disconnected",
        "error",
        Some("backend_error"),
    ),
    (
        "hifi_hqplayer_set_pipeline/disconnected",
        "error",
        Some("backend_error"),
    ),
    (
        "hifi_hqplayer_set_pipeline/unknown_setting",
        "invalid",
        Some("invalid_parameter"),
    ),
    (
        "hifi_hqplayer_set_pipeline/invalid_rate",
        "invalid",
        Some("invalid_parameter"),
    ),
    // HQPlayer transport is routed through the instance runtime; this fixture
    // deliberately uses an unconfigured instance, so it reports backend_error.
    (
        "hifi_control/hqplayer_zone_not_wired",
        "error",
        Some("backend_error"),
    ),
];

/// Pull the envelope out of a `tools/call` result.
fn envelope(result: &Value, label: &str) -> Value {
    result
        .get("structuredContent")
        .cloned()
        .unwrap_or_else(|| panic!("{label}: every tool must attach an envelope: {result}"))
}

/// Drive every case once and hand back `(label, result)` pairs, so the tests
/// below share one pass over the surface instead of re-driving it each time.
async fn all_cases(app: &TestApp) -> Vec<(&'static str, Value)> {
    let mut out = Vec::new();
    for (label, tool, args) in TOOL_TEXT_CASES {
        out.push((*label, app.call_tool(tool, args()).await));
    }
    out
}

/// Every tool, on every path, carries an envelope with the right outcome and the
/// right refusal reason.
///
/// This is the acceptance criterion "one envelope type used by all tools" made
/// checkable: 10 tools, all four refusal classes, and every case's classification
/// stated rather than inferred.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn every_tool_returns_an_envelope_with_the_expected_outcome() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    // The two tables must describe the same calls.
    let text_labels: std::collections::BTreeSet<&str> =
        TOOL_TEXT_CASES.iter().map(|(l, _, _)| *l).collect();
    let env_labels: std::collections::BTreeSet<&str> =
        EXPECTED_ENVELOPES.iter().map(|(l, _, _)| *l).collect();
    assert_eq!(
        text_labels, env_labels,
        "TOOL_TEXT_CASES and EXPECTED_ENVELOPES must cover the same calls"
    );

    for (label, result) in all_cases(&app).await {
        let env = envelope(&result, label);
        let (_, expected_outcome, expected_reason) = EXPECTED_ENVELOPES
            .iter()
            .find(|(l, _, _)| *l == label)
            .expect("labels checked above");

        assert_eq!(
            env.get("schema"),
            Some(&json!("uhc.mcp.envelope/1")),
            "{label}: the envelope must declare its schema"
        );
        assert_eq!(
            env.get("outcome"),
            Some(&json!(expected_outcome)),
            "{label}: unexpected outcome in {env}"
        );
        assert!(
            env.get("tool").and_then(Value::as_str).is_some(),
            "{label}: the envelope must name the tool"
        );
        assert!(
            env.get("operation").and_then(Value::as_str).is_some(),
            "{label}: the envelope must name the operation"
        );

        match expected_reason {
            Some(reason) => {
                let refusal = env
                    .get("refusal")
                    .unwrap_or_else(|| panic!("{label}: a refused outcome needs a refusal: {env}"));
                assert_eq!(
                    refusal.get("reason"),
                    Some(&json!(reason)),
                    "{label}: unexpected refusal reason in {refusal}"
                );
                let detail = refusal
                    .get("detail")
                    .and_then(Value::as_str)
                    .unwrap_or_else(|| panic!("{label}: every refusal needs a detail: {refusal}"));
                // A length proxy, with the same weakness FIELD_ROLES's own reason
                // check admits to: it can be gamed by padding. Kept because it
                // does real work catching a detail that is just the reason code
                // spelled out, but it is not a quality gate. If you are here
                // because this failed, write a better sentence, not a longer one.
                assert!(
                    detail.len() > 20,
                    "{label}: a refusal detail must explain itself, not restate the code: \
                     {detail:?}"
                );
            }
            None => assert!(
                env.get("refusal").is_none(),
                "{label}: a successful outcome must carry no refusal: {env}"
            ),
        }
    }
}

/// Outcome and refusal cannot contradict each other.
///
/// `Refusal::outcome()` is the single mapping and `Envelope::refuse` applies it,
/// so this is a check on the wire rather than on the type — it would catch a
/// hand-built envelope that bypassed the builder.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn refusal_presence_matches_the_outcome_on_the_wire() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    for (label, result) in all_cases(&app).await {
        let env = envelope(&result, label);
        let outcome = env.get("outcome").and_then(Value::as_str).unwrap_or("");
        let refused = matches!(outcome, "unsupported" | "invalid" | "error");
        assert_eq!(
            env.get("refusal").is_some(),
            refused,
            "{label}: outcome {outcome:?} and refusal presence disagree: {env}"
        );

        // `verified` must never appear: #395 forbids claiming verification the
        // adapters cannot do, and the vocabulary has no way to spell it.
        assert!(
            matches!(
                outcome,
                "ok" | "accepted" | "unsupported" | "invalid" | "error"
            ),
            "{label}: unknown outcome {outcome:?}"
        );
    }
}

/// Every [`Refusal`] variant is exercised by at least one case.
///
/// Without this, a variant could exist in the type, be documented in the PR, and
/// never actually be produced — which is the "advertised but not wired" failure
/// AGENTS.md forbids for tools and which applies equally to a refusal vocabulary.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn every_refusal_reason_is_actually_produced() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    let mut seen = std::collections::BTreeSet::new();
    for (label, result) in all_cases(&app).await {
        if let Some(reason) = envelope(&result, label)
            .get("refusal")
            .and_then(|r| r.get("reason"))
            .and_then(Value::as_str)
        {
            seen.insert(reason.to_string());
        }
    }

    let context_refusal = app
        .call_tool(
            "hifi_music_details",
            json!({"zone_id":UNKNOWN_ROON_ZONE,"language":"en"}),
        )
        .await;
    seen.insert(
        context_refusal["structuredContent"]["refusal"]["reason"]
            .as_str()
            .unwrap()
            .to_string(),
    );
    let uncertain = queue_simulation::simulate(queue_peer::Fault::RemoveNeighbour).await;
    seen.insert(uncertain["refusal"]["reason"].as_str().unwrap().to_string());
    for reason in [
        "provider_limitation",
        "invalid_parameter",
        "unknown_target",
        "backend_error",
        "outcome_unknown",
        "music_details",
    ] {
        assert!(
            seen.contains(reason),
            "refusal reason {reason:?} is defined but never produced; seen: {seen:?}"
        );
    }
}

/// `data` and the human text say the same thing.
///
/// **Parsed-value equality, not byte equality.** The text is rendered from the
/// payload struct (declaration order) and `data` from `serde_json::to_value`
/// (a `BTreeMap`, so alphabetical). Asserting strings here would fail, and
/// "fixing" it by rendering the text from the `Value` would reorder the keys of
/// four tools — which is exactly the change #395 promises not to make.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn envelope_data_parses_equal_to_the_text_payload() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    // The tools whose human text *is* JSON.
    let json_text_cases = [
        "hifi_zones/empty",
        "hifi_status/disconnected",
        "hifi_hqplayer_status/disconnected",
    ];

    let cases = all_cases(&app).await;
    for label in json_text_cases {
        let result = &cases
            .iter()
            .find(|(l, _)| *l == label)
            .unwrap_or_else(|| panic!("missing case {label}"))
            .1;
        let text = result_text(result);
        let from_text: Value = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("{label}: text must be JSON: {e}\n{text}"));
        let data = envelope(result, label)
            .get("data")
            .cloned()
            .unwrap_or_else(|| panic!("{label}: a JSON-text tool must set data"));
        assert_eq!(
            data, from_text,
            "{label}: data and the text payload must be the same JSON value"
        );
    }

    // And the tools whose text is prose must NOT invent a data block, except
    // hifi_play, whose adapter message is the only record of what matched.
    for label in [
        "hifi_control/roon_disconnected",
        "hifi_hqplayer_load_profile/disconnected",
    ] {
        let result = &cases
            .iter()
            .find(|(l, _)| *l == label)
            .unwrap_or_else(|| panic!("missing case {label}"))
            .1;
        assert!(
            envelope(result, label).get("data").is_none(),
            "{label}: a prose result must not fabricate a data block"
        );
    }
}

/// `params` keys are always a subset of the tool's own declared input parameters.
///
/// This is what turns a free-form map into a checked contract: a client never
/// meets a key it has not already seen in the tool's input schema. Values are
/// deliberately *resolved* rather than echoed, which is asserted separately.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn envelope_params_use_only_declared_tool_parameters() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    for (label, result) in all_cases(&app).await {
        let env = envelope(&result, label);
        let tool = env
            .get("tool")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("{label}: envelope must name the tool"));
        let declared: Vec<&str> = EXPECTED_TOOL_PARAMS
            .iter()
            .find(|(name, _)| *name == tool)
            .map(|(_, params)| params.iter().map(|(p, _)| *p).collect())
            .unwrap_or_else(|| panic!("{label}: {tool} is not in EXPECTED_TOOL_PARAMS"));

        let params = env
            .get("params")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("{label}: envelope must carry params: {env}"));
        for key in params.keys() {
            assert!(
                declared.contains(&key.as_str()),
                "{label}: params key {key:?} is not a declared input of {tool} \
                 (declared: {declared:?}). The envelope must not invent parameter names."
            );
        }
    }
}

/// The two lookup tables `tools/list` cannot see are now visible to a client.
///
/// `operation` reports the normalized action and `params.value` the resolved
/// delta, so `prev` -> `previous` and `volume_down` with no value -> `-5.0`.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn envelope_reports_normalized_actions_and_resolved_volume() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    // Alias normalization: the client said `prev`, the server did `previous`.
    let result = app
        .call_tool(
            "hifi_control",
            json!({ "zone_id": UNKNOWN_ROON_ZONE, "action": "prev" }),
        )
        .await;
    let env = envelope(&result, "prev");
    assert_eq!(
        env.get("operation"),
        Some(&json!("previous")),
        "`prev` must be reported as the normalized `previous`: {env}"
    );
    assert_eq!(
        env.get("params").and_then(|p| p.get("action")),
        Some(&json!("prev")),
        "params.action keeps the client's spelling; operation carries the resolution"
    );

    let result = app
        .call_tool(
            "hifi_control",
            json!({ "zone_id": UNKNOWN_ROON_ZONE, "action": "playpause" }),
        )
        .await;
    assert_eq!(
        envelope(&result, "playpause").get("operation"),
        Some(&json!("play_pause")),
        "`playpause` must be reported as the backend's `play_pause`"
    );

    // The defaulted delta and the negation, neither of which a client could see
    // before.
    for (action, expected) in [("volume_up", 5.0), ("volume_down", -5.0)] {
        let result = app
            .call_tool(
                "hifi_control",
                json!({ "zone_id": UNKNOWN_ROON_ZONE, "action": action }),
            )
            .await;
        let env = envelope(&result, action);
        assert_eq!(
            env.get("operation"),
            Some(&json!("volume_relative")),
            "{action}: relative volume must be reported as such: {env}"
        );
        assert_eq!(
            env.get("params").and_then(|p| p.get("value")),
            Some(&json!(expected)),
            "{action}: params.value must report the resolved delta, sign included: {env}"
        );
    }

    // The HQPlayer alias table, same idea: `filternx` resolves to `filterNx`.
    let result = app
        .call_tool(
            "hifi_hqplayer_set_pipeline",
            json!({ "setting": "filternx", "value": "poly-sinc-gauss-long" }),
        )
        .await;
    assert_eq!(
        envelope(&result, "filternx")
            .get("params")
            .and_then(|p| p.get("setting")),
        Some(&json!("filterNx")),
        "the canonical setting name must be reported, teaching the alias table"
    );
}

/// An `unsupported` result names the operation and says what *is* available.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn unsupported_refusals_name_the_operation_and_an_alternative() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    for (label, result) in all_cases(&app).await {
        let env = envelope(&result, label);
        if env.get("outcome") != Some(&json!("unsupported")) {
            continue;
        }
        let refusal = env.get("refusal").expect("checked elsewhere");

        assert!(
            refusal
                .get("operation")
                .and_then(Value::as_str)
                .is_some_and(|o| !o.is_empty()),
            "{label}: an unsupported refusal must name the operation: {refusal}"
        );
        let alternatives = refusal
            .get("alternatives")
            .and_then(Value::as_array)
            .unwrap_or_else(|| panic!("{label}: unsupported must list alternatives: {refusal}"));
        assert!(
            !alternatives.is_empty(),
            "{label}: #395 requires an unsupported result to say what IS available: {refusal}"
        );
        for alt in alternatives {
            let alt = alt.as_str().unwrap_or("");
            assert!(
                alt.starts_with("hifi_"),
                "{label}: an alternative must be a callable tool invocation, got {alt:?}"
            );
            // One invocation per entry. A comma-joined list reads as guidance and
            // is not callable verbatim, which defeats the point of the field.
            assert!(
                !alt.contains(", "),
                "{label}: each alternative must be one callable invocation, not a \
                 comma-joined list: {alt:?}"
            );
        }

        // The provider must be identifiable, either from the scope or from the
        // refusal itself — an unsupported result that names no provider teaches
        // nothing.
        assert!(
            env.get("scope")
                .and_then(|s| s.get("provider"))
                .and_then(Value::as_str)
                .is_some_and(|p| p != "unknown"),
            "{label}: an unsupported refusal must name the provider: {env}"
        );
    }
}

/// An `invalid` result names the offending parameter and its accepted values.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn invalid_refusals_name_the_parameter_and_its_accepted_values() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    for (label, result) in all_cases(&app).await {
        let env = envelope(&result, label);
        if env.get("outcome") != Some(&json!("invalid")) {
            continue;
        }
        let refusal = env.get("refusal").expect("checked elsewhere");

        let parameter = refusal
            .get("parameter")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("{label}: invalid must name the parameter: {refusal}"));

        // And it must be a parameter the tool actually declares, or the client is
        // being pointed at something it cannot set.
        let tool = env.get("tool").and_then(Value::as_str).unwrap_or("");
        let declared: Vec<&str> = EXPECTED_TOOL_PARAMS
            .iter()
            .find(|(name, _)| *name == tool)
            .map(|(_, params)| params.iter().map(|(p, _)| *p).collect())
            .unwrap_or_default();

        // `arguments` is the documented sentinel for "the argument object as a
        // whole", used only when a pre-dispatch deserializer message names no
        // declared parameter. It is not a tool input, and pretending otherwise
        // would be the dishonesty this test exists to prevent.
        if parameter != "arguments" {
            assert!(
                declared.contains(&parameter),
                "{label}: refusal blames {parameter:?}, which {tool} does not declare \
                 (declared: {declared:?})"
            );
        }

        // Either an accepted-values list, or a tool that enumerates them.
        let has_accepted = refusal
            .get("accepted")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        let has_discovery = refusal
            .get("discover_with")
            .and_then(Value::as_str)
            .is_some_and(|t| t.starts_with("hifi_"));
        assert!(
            has_accepted || has_discovery,
            "{label}: invalid must give accepted values or name a tool that lists \
             them: {refusal}"
        );
    }
}

/// OpenHome and UPnP volume: was ❌ in AGENTS.md, `not_implemented` in #395, and
/// is implemented as of #398.
///
/// **Behavior change, and this test is where it is recorded.** #395 asserted the
/// frozen prose `"Volume control not supported for this zone type"` and an
/// envelope classifying it `not_implemented` tracked by #398. Both adapters
/// implement `vol_abs`/`vol_rel` and both expose it over HTTP
/// (`POST /openhome/control`, `POST /upnp/control`) — only the MCP path declined.
/// #398 wires it, so the refusal is gone: the call reaches the adapter and the
/// adapter answers about the device it could not find.
///
/// The `not_implemented` classification is deliberately not softened into a
/// weaker assertion here — it is *deleted*, because the gap it described is
/// closed. `tests::openhome_and_upnp_volume_is_wired_and_reported_supported`
/// asserts the capability report agrees.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn openhome_and_upnp_volume_reaches_the_adapter_since_398() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    for (zone_id, provider, expected) in [
        (
            "openhome:abc",
            "openhome",
            "Error: Volume error: Device not found: abc",
        ),
        (
            "upnp:abc",
            "upnp",
            "Error: Volume error: Renderer not found: abc",
        ),
    ] {
        let result = app
            .call_tool(
                "hifi_control",
                json!({ "zone_id": zone_id, "action": "volume_set", "value": 30 }),
            )
            .await;

        assert_eq!(
            result_text(&result),
            expected,
            "{zone_id}: volume must reach its own adapter and report the adapter's answer"
        );

        let env = envelope(&result, zone_id);
        // A backend failure, not a refusal: UHC tried.
        assert_eq!(
            env.get("outcome"),
            Some(&json!("error")),
            "{zone_id}: the call was attempted, so this is an error and not a refusal: {env}"
        );
        assert_eq!(
            env.pointer("/refusal/reason"),
            Some(&json!("backend_error")),
            "{zone_id}: nothing about the provider is being claimed any more: {env}"
        );
        assert_eq!(
            env.get("scope").and_then(|s| s.get("provider")),
            Some(&json!(provider)),
            "{zone_id}: the scope must name the provider: {env}"
        );
    }
}

/// A zone id whose prefix names no adapter blames the zone id, not a provider —
/// and since #398 the prose says so too.
///
/// **Behavior change.** #395 pinned the misleading string `"Volume control not
/// supported for this zone type"` for `sonos:abc` and recorded that its envelope
/// deliberately contradicted it, because #395 froze prose and #398 owned
/// correcting it. This is that correction: one message, and it names the prefix it
/// did not recognise.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn unknown_zone_prefix_volume_blames_the_zone_id_not_the_provider() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    let result = app
        .call_tool(
            "hifi_control",
            json!({ "zone_id": "sonos:abc", "action": "volume_set", "value": 30 }),
        )
        .await;

    let text = result_text(&result);
    assert!(
        text.contains("'sonos:'") && text.contains("names no adapter"),
        "the prose must name the prefix it did not recognise, not blame the zone type: {text}"
    );
    assert!(
        !text.contains("not supported for this zone type"),
        "the false claim #395 froze must be gone: {text}"
    );

    let env = envelope(&result, "sonos");
    assert_eq!(
        env.get("outcome"),
        Some(&json!("invalid")),
        "an unidentifiable provider is the client's zone id, not a provider limit: {env}"
    );
    let refusal = env.get("refusal").expect("a refusal is expected");
    assert_eq!(refusal.get("parameter"), Some(&json!("zone_id")));
    assert_eq!(
        refusal.get("accepted"),
        Some(&json!([
            "roon:",
            "lms:",
            "openhome:",
            "upnp:",
            "hqplayer:",
            "applemusic:",
            "spotify:",
            "musicassistant:"
        ])),
        "the refusal must enumerate every prefix that names an adapter: {refusal}"
    );

    // And it must NOT claim anything about a provider.
    assert_eq!(
        env.get("scope").and_then(|s| s.get("provider")),
        Some(&json!("unknown")),
        "no provider was identified, so none may be named: {env}"
    );
}

/// An unplaceable zone prefix reports `provider: "unknown"` and reaches no
/// adapter.
///
/// **Behavior change.** #395's version of this test pinned the *honesty of the
/// report while the Roon default still happened*: `provider: "unknown"` beside a
/// Roon-shaped failure detail, with an assertion that the Roon default remained
/// visible "until #398 removes it". #398 removes it. So the assertion inverts:
/// the detail must no longer mention Roon at all, because Roon is no longer
/// involved.
///
/// The bare-id half of the old test asserted `provider: "roon"` for `bareid`. That
/// was the load-bearing default, and it is gone too.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn an_unplaceable_prefix_reaches_no_adapter_at_all() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    let cases: &[(&str, Value)] = &[
        (
            "hifi_control",
            json!({ "zone_id": "sonos:abc", "action": "play" }),
        ),
        (
            "hifi_search",
            json!({ "query": "q", "zone_id": "sonos:abc" }),
        ),
        ("hifi_play", json!({ "query": "q", "zone_id": "sonos:abc" })),
        ("hifi_capabilities", json!({ "zone_id": "sonos:abc" })),
    ];

    for (tool, args) in cases {
        let result = app.call_tool(tool, args.clone()).await;
        let env = envelope(&result, tool);

        assert_eq!(
            env.get("scope").and_then(|s| s.get("provider")),
            Some(&json!("unknown")),
            "{tool}: an unidentified provider must not be reported as any adapter: {env}"
        );

        let detail = env
            .pointer("/refusal/detail")
            .and_then(Value::as_str)
            .unwrap_or("");
        assert!(
            !detail.to_lowercase().contains("roon"),
            "{tool}: Roon is no longer involved, so the detail must not mention it: {detail:?}"
        );
        assert!(
            !result_text(&result).contains("Not connected to Roon"),
            "{tool}: the call must not have reached the Roon adapter"
        );
    }

    // A bare id used to report `provider: "roon"` — the documented default that
    // #398 removed. It now reports the same `unknown` as an invented prefix,
    // because UHC identified nothing in either case.
    let result = app
        .call_tool(
            "hifi_control",
            json!({ "zone_id": "bareid", "action": "play" }),
        )
        .await;
    assert_eq!(
        envelope(&result, "bareid")
            .get("scope")
            .and_then(|s| s.get("provider")),
        Some(&json!("unknown")),
        "a bare id no longer claims Roon; the two unplaceable shapes differ only in the \
         sentence they get"
    );
}

/// A call whose arguments do not deserialize still gets an envelope — and an
/// unknown tool name deliberately does not.
///
/// A required parameter left out is the commonest `invalid` a real client
/// produces, and it fails in `handle_call_tool_request` before any tool runs. The
/// SDK turns it into `content: [text], isError: true`, which a client cannot
/// distinguish from a tool's own result, so #395's guarantee has to cover it. The
/// execute-gate dissent blocked on this.
///
/// An unknown tool name is the other side of the line: there is no tool to scope
/// an envelope to, and inventing one would claim a surface that does not exist.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn argument_parse_failures_get_an_envelope_and_unknown_tools_do_not() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    async fn call(app: &TestApp, id: i32, name: &str, arguments: Value) -> Value {
        let (_, response) = app
            .post(json!({
                "jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": { "name": name, "arguments": arguments }
            }))
            .await;
        response
            .and_then(|r| r.get("result").cloned())
            .unwrap_or_else(|| panic!("{name} must return a result"))
    }

    // A known tool, a required parameter omitted.
    let result = call(&app, 90, "hifi_control", json!({ "action": "play" })).await;
    assert_eq!(
        result_text(&result),
        "missing field `zone_id`",
        "the SDK's own text must be preserved byte for byte"
    );
    assert_eq!(
        result.get("isError"),
        Some(&json!(true)),
        "isError must survive: it is the only place the surface uses it"
    );
    let env = envelope(&result, "missing zone_id");
    // This is the one envelope built outside the tool modules (in
    // `crate::mcp::handler`), so it is the one whose `schema` presence is least
    // exercised — assert it here rather than relying on the 23 cases above.
    assert_eq!(
        env.get("schema"),
        Some(&json!("uhc.mcp.envelope/1")),
        "the pre-dispatch envelope must declare its schema like every other: {env}"
    );
    assert_eq!(env.get("tool"), Some(&json!("hifi_control")));
    assert_eq!(env.get("outcome"), Some(&json!("invalid")));
    let refusal = env.get("refusal").expect("a refusal is expected");
    assert_eq!(refusal.get("reason"), Some(&json!("invalid_parameter")));
    assert_eq!(
        refusal.get("parameter"),
        Some(&json!("zone_id")),
        "the offending parameter must be named, per #395's acceptance criteria: {refusal}"
    );

    // A wrong type, where the deserializer message may not name the field.
    let result = call(
        &app,
        91,
        "hifi_control",
        json!({ "zone_id": "roon:x", "action": "play", "value": "loud" }),
    )
    .await;
    let env = envelope(&result, "bad value type");
    assert_eq!(env.get("outcome"), Some(&json!("invalid")));
    let parameter = env
        .get("refusal")
        .and_then(|r| r.get("parameter"))
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(
        parameter == "value" || parameter == "arguments",
        "either the parameter is identified, or the sentinel says it could not be — \
         never a guess: got {parameter:?}"
    );

    // An unknown tool name: text preserved, no envelope, on purpose.
    let result = call(&app, 92, "hifi_frobnicate", json!({})).await;
    assert_eq!(result_text(&result), "Unknown tool: hifi_frobnicate");
    assert_eq!(result.get("isError"), Some(&json!(true)));
    assert!(
        result.get("structuredContent").is_none(),
        "an unknown tool has no tool to scope an envelope to; a present envelope here \
         would claim a surface that does not exist: {result}"
    );
}

/// `scope.zone_name` is read back from the aggregator, never echoed, and its
/// absence next to a present `zone_id` is how a client tells a typo from a real
/// zone.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn scope_zone_name_is_absent_for_a_zone_the_aggregator_does_not_hold() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    let result = app
        .call_tool("hifi_now_playing", json!({ "zone_id": UNKNOWN_ROON_ZONE }))
        .await;
    let scope = envelope(&result, "unknown zone")
        .get("scope")
        .cloned()
        .expect("a zone-scoped tool must carry a scope");
    assert_eq!(scope.get("zone_id"), Some(&json!(UNKNOWN_ROON_ZONE)));
    assert!(
        scope.get("zone_name").is_none(),
        "an unknown zone must have no name invented for it: {scope}"
    );
}

// =============================================================================
// 11. The envelope against a live backend (#395)
// =============================================================================
//
// Everything above runs with adapters disconnected, so it covers refusals and
// empty reads. The success path — `accepted`, plus observed state actually read
// back from the aggregator — needs a real backend, and `MockLmsServer` is the one
// mock a full round-trip can be driven through (see #394's notes on why Roon and
// OpenHome/UPnP cannot be).

/// A write reports `accepted`, never `ok`, and carries a read-back from the
/// aggregator.
///
/// The two halves of #221 in one assertion: the model is told the command was
/// accepted (so it stops retrying) and is shown the state (so it does not need a
/// follow-up call), with `as_of_ms` so it can judge staleness rather than being
/// handed a conclusion the server cannot support.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn lms_write_reports_accepted_with_state_read_back_from_the_aggregator() {
    let h = LmsHarness::start().await;
    let zone_id = h.zone_id();

    let result = h
        .app
        .call_tool(
            "hifi_control",
            json!({ "zone_id": zone_id, "action": "play" }),
        )
        .await;
    let env = envelope(&result, "lms play");

    assert_eq!(
        env.get("outcome"),
        Some(&json!("accepted")),
        "a write must report accepted — nothing here confirms the effect: {env}"
    );
    assert!(
        env.get("refusal").is_none(),
        "an accepted write carries no refusal: {env}"
    );

    // Scope is resolved from the aggregator, not echoed.
    let scope = env.get("scope").expect("zone-scoped tool needs a scope");
    assert_eq!(scope.get("provider"), Some(&json!("lms")));
    assert_eq!(scope.get("zone_id"), Some(&json!(zone_id)));
    assert_eq!(
        scope.get("zone_name"),
        Some(&json!("Living Room")),
        "zone_name must be read back from the aggregator, not from the request: {scope}"
    );

    let observed = env
        .get("observed")
        .expect("a write against a known zone must read state back");
    assert_eq!(
        observed.get("read_from"),
        Some(&json!("aggregator")),
        "AGENTS.md: the aggregator owns zone state"
    );
    assert!(
        observed
            .get("as_of_ms")
            .and_then(Value::as_u64)
            .is_some_and(|t| t > 0),
        "the snapshot must carry its own timestamp so staleness is the client's \
         call, not a claim of ours: {observed}"
    );

    // And the read-back is the same zone the text's state block describes —
    // compared as parsed JSON, because the text keeps declaration order while
    // `observed.zone` goes through serde_json's BTreeMap.
    let text = result_text(&result);
    let state_json = text
        .split_once("Current state:\n")
        .map(|(_, json)| json)
        .expect("the text must still embed its state block");
    let from_text: Value =
        serde_json::from_str(state_json).expect("the embedded state block must be JSON");
    assert_eq!(
        observed.get("zone"),
        Some(&from_text),
        "observed.zone and the text's state block must be the same JSON value"
    );
    assert_eq!(from_text.get("zone_id"), Some(&json!(zone_id)));

    h.stop().await;
}

/// A volume write reports the resolved level and reads the zone back.
///
/// `"Volume set"` is #221's other example of prose that states nothing. The
/// envelope turns it into: accepted, on this zone, at this level, with a zone
/// snapshot attached.
///
/// # What this deliberately does not assert
///
/// It does not check `observed.zone.volume` against the level just set. LMS state
/// reaches the aggregator by polling, so the snapshot may well predate the
/// command — asserting the new level would be asserting the verification #395
/// forbids inventing, and would make this test flaky the moment poll timing
/// shifted. `as_of_ms` is there so the client draws that conclusion itself.
///
/// An earlier name for this test claimed "the resulting level", which the body
/// never checked. That is the same mislabelled-coverage defect the design gate's
/// dissent found elsewhere, so the name now says what the body does.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn lms_volume_write_reports_the_resolved_level_and_reads_the_zone_back() {
    let h = LmsHarness::start().await;
    let zone_id = h.zone_id();

    let result = h
        .app
        .call_tool(
            "hifi_control",
            json!({ "zone_id": zone_id, "action": "volume_set", "value": 55 }),
        )
        .await;

    // Text unchanged.
    assert_eq!(result_text(&result), "Volume set");

    let env = envelope(&result, "lms volume_set");
    assert_eq!(env.get("outcome"), Some(&json!("accepted")));
    assert_eq!(env.get("operation"), Some(&json!("volume_absolute")));
    assert_eq!(
        env.get("params").and_then(|p| p.get("value")),
        Some(&json!(55.0))
    );
    assert_eq!(
        env.get("scope").and_then(|s| s.get("provider")),
        Some(&json!("lms"))
    );
    assert!(
        env.get("observed").is_some(),
        "the volume path must read state back too, not just transport: {env}"
    );

    h.stop().await;
}

/// `params` reports what the server *resolved*, which means it drops a parameter
/// the server discarded.
///
/// `hifi_search` on an LMS zone throws `source` away — globalsearch covers every
/// installed provider, so there is nothing to apply it to. Echoing it back would
/// claim UHC honored it. Omitting it is right, but silent, so it is pinned here:
/// the omission is a decision a reader can find, not an accident. The Roon route
/// reports the resolved source for the same reason in the opposite direction —
/// an unrecognised `source` is quietly read as `library`, and reporting the
/// resolution is the only way a client learns that.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn params_omits_a_parameter_the_server_discarded_and_reports_one_it_resolved() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    // LMS route: `source` sent, discarded, and therefore absent.
    let result = app
        .call_tool(
            "hifi_search",
            json!({ "query": "q", "zone_id": "lms:aa:bb:cc:dd:ee:ff", "source": "tidal" }),
        )
        .await;
    let params = envelope(&result, "lms search")
        .get("params")
        .cloned()
        .expect("params must be present");
    assert!(
        params.get("source").is_none(),
        "LMS discards `source`; reporting it would claim the server honored it: {params}"
    );

    // Roon route: an unrecognised `source` silently becomes `library`, and the
    // envelope says so.
    let result = app
        .call_tool("hifi_search", json!({ "query": "q", "source": "spotify" }))
        .await;
    assert_eq!(
        envelope(&result, "roon search")
            .get("params")
            .and_then(|p| p.get("source")),
        Some(&json!("library")),
        "an unrecognised source falls back to library, and the client must be able \
         to see that happened"
    );
}

/// A fully-populated multi-tool response survives the SSE framing.
///
/// The envelope roughly doubles response size, and `parse_sse_json` returns only
/// the **first** `data:` line — so a payload split across frames would be silently
/// truncated and every assertion above would still pass on the fragment. Reasoning
/// says JSON escapes newlines and the frame stays single-line; this drives real
/// populated payloads through the real route and checks it.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn populated_payloads_survive_sse_framing() {
    let h = LmsHarness::start().await;
    let zone_id = h.zone_id();

    for (tool, args) in [
        ("hifi_zones", json!({})),
        ("hifi_now_playing", json!({ "zone_id": zone_id })),
        (
            "hifi_control",
            json!({ "zone_id": zone_id, "action": "play" }),
        ),
    ] {
        let result = h.app.call_tool(tool, args).await;
        let env = envelope(&result, tool);

        // A truncated frame would fail to parse as JSON-RPC long before here, so
        // reaching this point with a well-formed envelope is the check. Assert the
        // last-serialized field is present too, since truncation loses the tail.
        assert!(
            env.get("schema").is_some() && env.get("outcome").is_some(),
            "{tool}: envelope head missing: {env}"
        );
        let has_tail = env.get("data").is_some() || env.get("observed").is_some();
        assert!(
            has_tail,
            "{tool}: the envelope's trailing fields are missing, which is what a \
             truncated SSE frame would look like: {env}"
        );

        // And the text is still exactly one block at full size.
        assert_eq!(
            result
                .get("content")
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(0),
            1,
            "{tool}: still exactly one content block"
        );
    }

    h.stop().await;
}

/// `hifi_zones` with a real zone: `data` and the text agree, and the text keeps
/// declaration order.
///
/// This is the case the offline fixture cannot cover — `hifi_zones` returns `[]`
/// with no backend, so the key-order trap is invisible there. `McpZone`'s
/// declaration order is `zone_id, zone_name, state, volume, is_muted`, which is
/// *not* alphabetical, so rendering the text from `serde_json::to_value` would
/// change these bytes.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn music_actions_match_across_http_and_mcp_on_lyrion() {
    let h = LmsHarness::start().await;
    let report = capability_payload(
        &h.app
            .call_tool("hifi_capabilities", json!({"zone_id":h.zone_id()}))
            .await,
    );
    let actions = &report["zones"][0]["music_actions"];
    for (tool, action) in [
        ("hifi_control", "stop"),
        ("hifi_control", "sleep_timer"),
        ("hifi_control", "set_sleep_timer"),
        ("hifi_queue", "jump"),
        ("hifi_play_ref", "next"),
        ("hifi_album", "find"),
        ("hifi_library", "genres"),
        ("hifi_now_playing", "extended"),
        ("hifi_playlist", "items"),
    ] {
        assert!(
            actions[tool].as_array().unwrap().contains(&json!(action)),
            "{actions}"
        );
    }
    assert!(actions.get("hifi_listen_later").is_none());
    let zone = &report["zones"][0];
    assert_eq!(
        zone["playback_settings"]["sleep_timer"],
        json!({"read":true,"write":true,"max_minutes":720})
    );
    assert!(zone["library_filters"]["tracks"]
        .as_array()
        .unwrap()
        .contains(&json!("sample_rate_min")));
    assert_eq!(
        zone["library_filters"]["albums"],
        json!(["genres", "year_min", "year_max"])
    );
    assert!(zone["library_sorts"]["albums"]
        .as_array()
        .unwrap()
        .contains(&json!("last_played")));
    let all = capability_payload(&h.app.call_tool("hifi_capabilities", json!({})).await);
    assert!(all["zones"].as_array().unwrap().contains(zone), "{all}");
    for modifier in [
        json!({"filters":{"genres":["Jazz"]}}),
        json!({"sort":"year"}),
    ] {
        let mut args = modifier;
        args["zone_id"] = json!(h.zone_id());
        args["action"] = json!("albums");
        let response = h
            .app
            .router
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/library")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(args.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            axum::http::StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    for (domain, mut args) in [
        ("album", json!({"action":"versions","ref":"album"})),
        (
            "artist",
            json!({"action":"appearances","ref":"artist","profile_id":"listener"}),
        ),
        ("library", json!({"action":"tags"})),
        (
            "favorites",
            json!({"action":"add","ref":"track","profile_id":"listener"}),
        ),
        (
            "listen_later",
            json!({"action":"played","ref":"album","profile_id":"listener"}),
        ),
        (
            "playlist",
            json!({"action":"preview_smart","name":"Local","profile_id":"listener","focus":{"sources":{"require":["Local"]}}}),
        ),
        ("profiles", json!({})),
    ] {
        args["zone_id"] = json!(h.zone_id());
        let result = h
            .app
            .call_tool(&format!("hifi_{domain}"), args.clone())
            .await;
        let body = h
            .app
            .router
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/{domain}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(args.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let http: Value = serde_json::from_slice(
            &axum::body::to_bytes(body.into_body(), 1024 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(http, result["structuredContent"]);
        match domain {
            "profiles" => {
                assert_eq!(http["outcome"], "ok", "{http}");
                assert_eq!(http["data"]["profiles"][0]["id"], "server");
            }
            "artist" | "favorites" => assert_eq!(http["outcome"], "invalid", "{http}"),
            _ => assert_eq!(http["outcome"], "unsupported", "{http}"),
        }
        assert_eq!(http["tool"], format!("hifi_{domain}"));
    }
    h.stop().await;
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn populated_zone_payload_keeps_declaration_order_in_the_text() {
    let h = LmsHarness::start().await;

    let result = h.app.call_tool("hifi_zones", json!({})).await;
    let text = result_text(&result);

    let zone_id_at = text.find("\"zone_id\"").expect("zone_id must appear");
    let is_muted_at = text.find("\"is_muted\"").expect("is_muted must appear");
    assert!(
        zone_id_at < is_muted_at,
        "the text must keep McpZone's declaration order; alphabetical order would \
         put is_muted first and change the bytes clients receive:\n{text}"
    );

    let from_text: Value = serde_json::from_str(&text).expect("hifi_zones text must be JSON");
    assert_eq!(
        envelope(&result, "hifi_zones").get("data"),
        Some(&from_text),
        "data must be the same JSON value as the text, key order aside"
    );

    h.stop().await;
}

// =============================================================================
// 13. Capability discovery, explicit routing, and the AGENTS.md matrix (#398)
// =============================================================================
//
// Written before any of #398's implementation existed, and every assertion in
// this section failed on the first run. `git log --follow tests/mcp_contract.rs`
// shows a test-only commit for this section preceding the src commit.
//
// Three things are pinned here, in the order they matter:
//
// 1. `hifi_capabilities` answers with three states per capability, and the two
//    states that are not "supported" are never confused with each other.
// 2. An unknown or unprefixed zone id is refused by name instead of being
//    forwarded to Roon, and an unrecognised `hifi_control` action is refused
//    instead of being forwarded to an adapter.
// 3. AGENTS.md's capability matrix is the derived data, rendered — not a
//    hand-maintained table that happens to agree with it.

/// The capability vocabulary, restated here rather than imported.
///
/// This is a contract test, so the expected value must not come from the code
/// under test: importing `Capability::ALL` would make this assert that the
/// vocabulary equals itself, and deleting a capability from production would
/// pass. The cost is that adding one requires an edit here, which is the point.
const EXPECTED_CAPABILITIES: &[&str] = &[
    "transport",
    "transport_skip",
    "volume",
    "search",
    "play_by_query",
    "play_by_ref",
    "browse",
    "queue_read",
    "queue_jump",
    "queue_reorder",
    "queue_remove",
    "queue_clear",
    "queue_transfer",
    "play_next",
    "repeat_mode",
    "shuffle_mode",
    "saved_playlists",
    "favorites",
    "radio",
    "multiroom_sync",
    "seek",
];

/// Every provider a zone id can name.
///
/// `hqplayer:` is in `PrefixedZoneId`'s own valid-prefix list
/// (`src/bus/events.rs`) and `HqpAdapter` publishes `ZoneDiscovered` with it, so
/// HQPlayer zones appear in `hifi_zones`. A capability report that omitted them
/// would understate the surface in exactly the way #392 rule 3 forbids.
const EXPECTED_PROVIDERS: &[&str] = &[
    "roon",
    "lms",
    "openhome",
    "upnp",
    "hqplayer",
    "applemusic",
    "spotify",
    "musicassistant",
];

/// The three states, spelled as they appear on the wire.
const SUPPORTED: &str = "supported";
const UNSUPPORTED: &str = "unsupported";
const NOT_IMPLEMENTED: &str = "not_implemented";

/// Parse `hifi_capabilities`' payload out of a tool result's text.
fn capability_payload(result: &Value) -> Value {
    let text = result_text(result);
    serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("hifi_capabilities must return JSON: {e}\n{text}"))
}

/// The capability entries for one provider, keyed by capability name.
fn capabilities_of(payload: &Value, provider: &str) -> std::collections::BTreeMap<String, Value> {
    payload
        .get("providers")
        .and_then(Value::as_array)
        .expect("payload must carry a providers array")
        .iter()
        .find(|p| p.get("provider").and_then(Value::as_str) == Some(provider))
        .unwrap_or_else(|| panic!("no capability entry for provider {provider:?}"))
        .get("capabilities")
        .and_then(Value::as_array)
        .expect("each provider must carry a capabilities array")
        .iter()
        .map(|entry| {
            let name = entry
                .get("capability")
                .and_then(Value::as_str)
                .expect("each capability entry must name its capability")
                .to_string();
            (name, entry.clone())
        })
        .collect()
}

fn support_of(entry: &Value) -> &str {
    entry
        .get("support")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("capability entry has no support state: {entry}"))
}

/// The tool is advertised, and it answers with every provider and every
/// capability in the vocabulary, each carrying one of exactly three states.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn hifi_capabilities_reports_three_states_for_every_provider() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    let advertised = tool_names(
        app.list_tools()
            .await
            .get("tools")
            .and_then(Value::as_array)
            .expect("tools array"),
    );
    assert!(
        advertised.iter().any(|n| n == "hifi_capabilities"),
        "hifi_capabilities must be advertised in tools/list; got {advertised:?}"
    );

    let payload = capability_payload(&app.call_tool("hifi_capabilities", json!({})).await);

    // mcp_refs exercises the round trip. Agents must also discover it.
    for provider in ["roon", "lms"] {
        assert_eq!(
            support_of(&capabilities_of(&payload, provider)["play_by_ref"]),
            "supported",
            "{provider} search returns playable refs"
        );
    }

    let providers: Vec<&str> = payload
        .get("providers")
        .and_then(Value::as_array)
        .expect("providers array")
        .iter()
        .filter_map(|p| p.get("provider").and_then(Value::as_str))
        .collect();
    assert_eq!(
        providers, EXPECTED_PROVIDERS,
        "every zone prefix UHC recognises must have a capability column, in a stable order"
    );

    for provider in EXPECTED_PROVIDERS {
        let caps = capabilities_of(&payload, provider);
        let names: Vec<&str> = caps.keys().map(String::as_str).collect();
        let mut expected: Vec<&str> = EXPECTED_CAPABILITIES.to_vec();
        expected.sort_unstable();
        assert_eq!(
            names, expected,
            "{provider}: the capability vocabulary drifted from EXPECTED_CAPABILITIES"
        );

        for (name, entry) in &caps {
            let support = support_of(entry);
            assert!(
                [SUPPORTED, UNSUPPORTED, NOT_IMPLEMENTED].contains(&support),
                "{provider}/{name}: {support:?} is not one of the three states"
            );

            // The two non-supported states must be distinguishable by more than
            // their name: `not_implemented` is a claim an operator can check.
            if support == NOT_IMPLEMENTED {
                let tracked = entry
                    .get("tracked_by")
                    .and_then(Value::as_str)
                    .unwrap_or_else(|| {
                        panic!("{provider}/{name}: not_implemented needs tracked_by")
                    });
                assert!(
                    tracked.starts_with('#') && tracked[1..].chars().all(|c| c.is_ascii_digit()),
                    "{provider}/{name}: tracked_by must be a UHC issue reference, got {tracked:?}"
                );
            } else {
                assert!(
                    entry.get("tracked_by").is_none(),
                    "{provider}/{name}: only not_implemented may carry tracked_by"
                );
            }

            // Every refusal states its evidence, so the claim is auditable
            // rather than trusted. This is the guardrail against a generated
            // matrix being as unchallengeable as the hand-written one that
            // produced AGENTS.md's error.
            if support != SUPPORTED {
                let detail = entry
                    .get("detail")
                    .and_then(Value::as_str)
                    .unwrap_or_else(|| panic!("{provider}/{name}: a refusal must carry detail"));
                assert!(
                    detail.len() > 40,
                    "{provider}/{name}: detail must name a checkable fact, got {detail:?}"
                );
            }
        }
    }
}

/// **The criterion this issue exists for.** LMS's protocol supports browse and
/// genuine queue mutation, so neither may ever read as a provider limitation.
///
/// Backed by the live Lyrion 9.1.2 inventories in #402 and #403: `browselibrary
/// items` and the native taggedlist queries for browse; `playlist move`,
/// `playlist delete`, `playlist clear` and `playlist index` for mutation.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn lms_never_reports_a_uhc_gap_as_a_provider_limitation() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;
    let payload = capability_payload(&app.call_tool("hifi_capabilities", json!({})).await);
    let caps = capabilities_of(&payload, "lms");

    // Not one capability in the vocabulary is beyond LMS's protocol.
    let claimed_limits: Vec<&String> = caps
        .iter()
        .filter(|(_, entry)| support_of(entry) == UNSUPPORTED)
        .map(|(name, _)| name)
        .collect();
    assert!(
        claimed_limits.is_empty(),
        "LMS is reported as protocol-incapable of {claimed_limits:?}. Verified against live \
         Lyrion 9.1.2 in #402/#403: every capability in this vocabulary is reachable over \
         slim.request. A UHC gap wearing a provider limit's clothing is the exact defect \
         #398 exists to end."
    );

    // The named cases, spelled out so a regression names itself.
    for capability in [
        "queue_read",
        "queue_jump",
        "queue_reorder",
        "queue_remove",
        "queue_clear",
        "queue_transfer",
        "play_next",
        "repeat_mode",
        "shuffle_mode",
        "seek",
    ] {
        assert_eq!(
            support_of(&caps[capability]),
            SUPPORTED,
            "a DJ must discover lms/{capability} before trying it"
        );
    }

    assert_eq!(
        support_of(&caps["multiroom_sync"]),
        "supported",
        "lms/multiroom_sync must be supported: #513 wired native sync groups and #517 routes \
         hifi_zone_group to them"
    );
    // #531 wired these three to hifi_collections; LMS's protocol always
    // supported them (that is this test's whole point), and now so does UHC.
    for capability in ["browse", "saved_playlists", "favorites"] {
        let entry = caps
            .get(capability)
            .unwrap_or_else(|| panic!("lms/{capability} missing"));
        assert_eq!(
            support_of(entry),
            SUPPORTED,
            "lms/{capability} is wired to hifi_collections since #531"
        );
    }
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn lms_room_actions_require_distinct_known_rooms_and_destination_guards() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let bus = create_bus();
    let state = build_state_with_bus(bus.clone(), None, None).await;
    let aggregator = state.aggregator.clone();
    let task = tokio::spawn(async move { aggregator.run().await });
    seed_zone(&bus, &state, "lms:abc", "Desk").await;
    seed_zone(&bus, &state, "lms:xyz", "Study").await;
    let app = TestApp::with_state(state);
    let caps = capability_payload(
        &app.call_tool("hifi_capabilities", json!({"zone_id":"lms:abc"}))
            .await,
    );
    let actions = caps["zones"][0]["music_actions"]["hifi_queue"]
        .as_array()
        .unwrap();
    for action in ["transfer", "copy", "swap"] {
        assert!(actions.contains(&json!(action)), "{caps}");
        let args = json!({
            "zone_id":"lms:abc", "target_zone_id":"lms:xyz", "action":action,
            "queue_ref":"target-ref", "queue_revision":"target-revision"
        });
        for (field, value) in [
            ("target_zone_id", json!("lms:abc")),
            ("target_zone_id", json!("roon:xyz")),
            ("target_zone_id", Value::Null),
            ("queue_ref", Value::Null),
            ("queue_revision", Value::Null),
            ("offset", json!(0)),
            ("queue_item_id", json!(1)),
            ("position", json!(0)),
        ] {
            let mut invalid = args.clone();
            invalid[field] = value;
            let result = app.call_tool("hifi_queue", invalid).await;
            assert_eq!(
                result["structuredContent"]["outcome"], "invalid",
                "{result}"
            );
        }
        let mut missing = args.clone();
        missing["target_zone_id"] = json!("lms:missing");
        let result = app.call_tool("hifi_queue", missing).await;
        assert_eq!(
            result["structuredContent"]["refusal"]["reason"], "unknown_target",
            "{result}"
        );
        let result = app.call_tool("hifi_queue", args).await;
        assert!(
            result_text(&result).contains("LMS host not configured"),
            "{result}"
        );
        if action != "transfer" {
            let other = json!({"zone_id":"musicassistant:a","target_zone_id":"musicassistant:b","action":action});
            let result = app.call_tool("hifi_queue", other).await;
            assert_eq!(
                result["structuredContent"]["outcome"], "invalid",
                "{result}"
            );
        }
    }
    task.abort();
}

/// OpenHome and UPnP volume was ❌ in AGENTS.md and `not_implemented` in #395.
/// Both adapters implement `vol_abs`/`vol_rel`, so #398 wires the MCP path and
/// the honest answer is now `supported` — reached, not refused.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn openhome_and_upnp_volume_is_wired_and_reported_supported() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;
    let payload = capability_payload(&app.call_tool("hifi_capabilities", json!({})).await);

    for provider in ["openhome", "upnp"] {
        let caps = capabilities_of(&payload, provider);
        assert_eq!(
            support_of(&caps["volume"]),
            SUPPORTED,
            "{provider}/volume: the adapter implements vol_abs/vol_rel and #398 wires MCP to it"
        );
    }

    // And the wiring is real: the call reaches the adapter, which refuses the
    // unknown device in its own words instead of MCP refusing the zone type.
    for (zone_id, expected) in [
        ("openhome:abc", "Error: Volume error: Device not found: abc"),
        ("upnp:abc", "Error: Volume error: Renderer not found: abc"),
    ] {
        let text = result_text(
            &app.call_tool(
                "hifi_control",
                json!({ "zone_id": zone_id, "action": "volume_set", "value": 30 }),
            )
            .await,
        );
        assert_eq!(
            text, expected,
            "{zone_id}: volume must reach its own adapter now, not be refused by MCP"
        );
    }
}

/// OpenHome and UPnP `control` take an integer, so a fractional volume is
/// rounded — and `params.value` reports the integer that was **sent**.
///
/// Found by this PR's own execute-gate dissent. The first implementation used
/// `value as i32`, which truncates: `volume_up value=0.5` became `0`, a silent
/// no-op on exactly the two providers this issue just wired. Rounding is not a
/// complete fix — a delta below 0.5 still resolves to 0 — so the resolved value is
/// reported rather than the requested one, and a client can see it happen.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn openhome_and_upnp_volume_reports_the_integer_it_actually_sends() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    for zone_id in ["openhome:abc", "upnp:abc"] {
        // A fractional absolute level is rounded, not truncated.
        let result = app
            .call_tool(
                "hifi_control",
                json!({ "zone_id": zone_id, "action": "volume_set", "value": 30.7 }),
            )
            .await;
        assert_eq!(
            envelope(&result, zone_id).pointer("/params/value"),
            Some(&json!(31)),
            "{zone_id}: params.value must report the integer sent to the adapter, not the \
             float requested — truncation here would report 30 and send 30"
        );

        // The rounding a client most needs to see: a small relative nudge that
        // truncation would have thrown away entirely.
        let result = app
            .call_tool(
                "hifi_control",
                json!({ "zone_id": zone_id, "action": "volume_up", "value": 0.5 }),
            )
            .await;
        assert_eq!(
            envelope(&result, zone_id).pointer("/params/value"),
            Some(&json!(1)),
            "{zone_id}: a 0.5 nudge must round to 1 rather than truncating to a silent no-op"
        );
    }

    // Roon and LMS take a float, so nothing is resolved away and the value is
    // reported as given. The asymmetry is real and is why params.value is not
    // simply an echo.
    let result = app
        .call_tool(
            "hifi_control",
            json!({ "zone_id": "roon:abc", "action": "volume_set", "value": 30.7 }),
        )
        .await;
    assert_eq!(
        envelope(&result, "roon").pointer("/params/value"),
        Some(&json!(30.7)),
        "the Roon adapter takes an f32, so no rounding happens and none may be reported"
    );
}

/// Every `supported` cell is proved by a call that reaches that provider's own
/// adapter, identified by the adapter's own refusal wording.
///
/// This is the criterion "a test fails if a capability is advertised as
/// supported for a provider whose call path does not exist" — as an executed
/// call, not as a type-level claim. A `Supported` produced by a routing arm that
/// points at the wrong adapter passes the type check and fails here.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn every_supported_capability_reaches_that_providers_own_adapter() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let bus = create_bus();
    let state = build_state_with_bus(bus.clone(), None, None).await;
    let aggregator = state.aggregator.clone();
    let task = tokio::spawn(async move { aggregator.run().await });
    seed_zone(&bus, &state, "lms:abc", "Library player").await;
    seed_zone(&bus, &state, "lms:xyz", "Other player").await;
    let app = TestApp::with_state(state);
    let payload = capability_payload(&app.call_tool("hifi_capabilities", json!({})).await);

    // Each adapter's own refusal for an id it does not know. Distinct per
    // adapter, which is what makes the call path observable end to end.
    fn fingerprint(provider: &str) -> &'static str {
        match provider {
            "roon" => "Not connected to Roon",
            "lms" => "LMS host not configured",
            "openhome" => "Device not found",
            "upnp" => "Renderer not found",
            "applemusic" => "adapter `applemusic` is not configured",
            "spotify" => "adapter `spotify` is not configured",
            "musicassistant" => "adapter `musicassistant` is not configured",
            other => panic!("no adapter fingerprint for {other}"),
        }
    }

    // How to exercise each routable capability, and the zone id to use.
    fn probe(provider: &str, capability: &str) -> Option<(&'static str, Value)> {
        let zone_id = format!("{provider}:abc");
        match capability {
            "transport" => Some((
                "hifi_control",
                json!({ "zone_id": zone_id, "action": "play" }),
            )),
            "transport_skip" => Some((
                "hifi_control",
                json!({ "zone_id": zone_id, "action": "next" }),
            )),
            "volume" => Some((
                "hifi_control",
                json!({ "zone_id": zone_id, "action": "volume_set", "value": 30 }),
            )),
            "search" => Some(("hifi_search", json!({ "query": "q", "zone_id": zone_id }))),
            "play_by_query" => Some(("hifi_play", json!({ "query": "q", "zone_id": zone_id }))),
            "play_next" => Some((
                "hifi_play",
                json!({ "query": "q", "zone_id": zone_id, "action": "next" }),
            )),
            "play_by_ref" => Some((
                "hifi_play_ref",
                json!({ "ref": "bad-ref", "zone_id": zone_id }),
            )),
            "browse" | "saved_playlists" | "favorites"
                if matches!(provider, "musicassistant" | "lms") =>
            {
                Some((
                    "hifi_collections",
                    json!({
                        "zone_id": zone_id,
                        "action": match capability {
                            "browse" => "browse",
                            "saved_playlists" => "playlists",
                            _ => "favorites",
                        }
                    }),
                ))
            }
            // Radio is asked for the way the Library page asks: the favorites
            // action carrying `media_type: radio`. Every provider that reports
            // it supported must route that pair to its own radio surface --
            // Roon's My Live Radio node, LMS's `radios` hierarchy, Music
            // Assistant's radio library items.
            "radio" => Some((
                "hifi_collections",
                json!({
                    "zone_id": zone_id,
                    "action": "favorites",
                    "media_type": "radio",
                }),
            )),
            // Roon's favorites cell is not (yet) supported, so only browse
            // and saved_playlists (mapped to Playlists, its browse-hierarchy
            // node) are probed here. Radio is handled above: Roon has that
            // surface even though it has no favorites one.
            "browse" | "saved_playlists" if provider == "roon" => Some((
                "hifi_collections",
                json!({
                    "zone_id": zone_id,
                    "action": if capability == "browse" { "browse" } else { "playlists" },
                }),
            )),
            "browse" | "saved_playlists" | "favorites" => {
                Some(("hifi_spotify", json!({ "action": "playlists" })))
            }
            "queue_read" => Some(("hifi_queue", json!({ "zone_id": zone_id }))),
            "queue_jump" | "queue_remove" | "queue_reorder" | "queue_clear"
                if provider == "lms" =>
            {
                let mut args = json!({
                    "zone_id": zone_id, "action": capability.trim_start_matches("queue_"),
                    "queue_ref": "unconfigured", "queue_revision": "unconfigured",
                });
                match capability {
                    "queue_jump" => args["queue_item_id"] = json!(1),
                    "queue_reorder" | "queue_remove" => {
                        args["queue_item_ids"] = json!([1]);
                        if capability == "queue_reorder" {
                            args["placement"] = json!("next");
                        }
                    }
                    _ => {}
                }
                Some(("hifi_queue", args))
            }
            "queue_jump" => Some((
                "hifi_queue",
                json!({ "zone_id": zone_id, "action": "jump", "item_id": "item" }),
            )),
            "queue_reorder" => Some((
                "hifi_queue",
                json!({ "zone_id": zone_id, "action": "reorder", "item_id": "item", "position": 0 }),
            )),
            "queue_remove" => Some((
                "hifi_queue",
                json!({ "zone_id": zone_id, "action": "remove", "item_id": "item" }),
            )),
            "queue_clear" => Some((
                "hifi_queue",
                json!({ "zone_id": zone_id, "action": "clear" }),
            )),
            "queue_transfer" => Some((
                "hifi_queue",
                json!({
                    "zone_id": zone_id,
                    "action": "transfer",
                    "target_zone_id": format!("{provider}:xyz"),
                }),
            )),
            "repeat_mode" => Some((
                "hifi_control",
                json!({ "zone_id": zone_id, "action": "repeat_off" }),
            )),
            "shuffle_mode" => Some((
                "hifi_control",
                json!({ "zone_id": zone_id, "action": "shuffle_off" }),
            )),
            // #740: Roon's seek reaches the Roon runtime dispatch.
            "seek" => Some((
                "hifi_control",
                json!({ "zone_id": zone_id, "action": "seek", "value": 30 }),
            )),
            // musicassistant's "multiroom" library is never registered in this
            // generic TestApp, so a scoped status call reaches the registry's
            // own "not configured" wording -- the same fingerprint every other
            // musicassistant probe above proves against.
            "multiroom_sync" if provider == "musicassistant" => Some((
                "hifi_zone_group",
                json!({ "action": "status", "zone_id": zone_id }),
            )),
            // Roon and LMS libraries *are* registered (`build_state_with_bus`),
            // so status would reach a live, empty adapter and succeed instead of
            // naming it. `join` reaches deep enough into each adapter's own
            // group-membership resolution to name the provider even while
            // disconnected/unconfigured -- see the bespoke `expected` strings
            // below for why status is not used here.
            "multiroom_sync" => Some((
                "hifi_zone_group",
                json!({
                    "action": "join",
                    "leader_zone_id": zone_id,
                    "member_zone_ids": [format!("{provider}:def")],
                    "confirm": true,
                }),
            )),
            _ => None,
        }
    }

    let mut proved = 0usize;
    for provider in EXPECTED_PROVIDERS {
        // HQPlayer zones are recognised but nothing is wired, so there is no
        // supported cell to prove; that is asserted separately.
        if *provider == "hqplayer" {
            continue;
        }
        for (capability, entry) in capabilities_of(&payload, provider) {
            if support_of(&entry) != SUPPORTED {
                continue;
            }
            let (tool, args) = probe(provider, &capability).unwrap_or_else(|| {
                panic!(
                    "{provider}/{capability} is reported supported but this test has no way to \
                     exercise it. Either it is not really wired, or the probe table needs an \
                     entry — do not delete the assertion."
                )
            });
            let text = result_text(&app.call_tool(tool, args).await);
            let expected = if *provider == "musicassistant" && capability == "play_next" {
                "supports action='play' or action='queue'"
            } else if capability == "play_by_ref" {
                "unknown or expired"
            } else if *provider == "lms" && capability == "favorites" {
                "Could not read LMS favorite or radio folder"
            } else if *provider == "lms" && capability == "radio" {
                "Could not list LMS radio menus"
            } else if *provider == "roon" && capability == "multiroom_sync" {
                // The disconnected fake never populates a zone, so
                // `resolve_roon_output` fails before `set_group_members` ever
                // reaches its own "Not connected to Roon" transport check --
                // this is still RoonAdapter's own wording, just from a step
                // earlier in the same call.
                "Roon group leader was not found"
            } else {
                fingerprint(provider)
            };
            assert!(
                text.to_lowercase().contains(&expected.to_lowercase()),
                "{provider}/{capability} is reported supported, but calling {tool} produced \
                 {text:?}, which does not name the {provider} adapter ({expected:?}). A \
                 supported capability whose call path lands elsewhere is a false claim."
            );
            proved += 1;
        }
    }
    // Includes Roon and LMS exact refs, whose successful adapter round trips
    // are tested in mcp_refs. Apple Music's transport/skip/volume
    // cells remain gated until signed physical companion validation (#465).
    // Asserted exactly, not as a floor: a floor would pass while a cell silently
    // stopped being reported as supported, which is the direction that hides a
    // capability rather than inventing one.
    task.abort();
    assert_eq!(
        proved, 72,
        "{proved} supported cells exercised, expected 72. Update the count when support changes."
    );
}

/// An unprefixed zone id no longer means Roon.
///
/// **Behavior change.** Every zone id UHC publishes carries a prefix
/// (`src/bus/events.rs`), so a bare id can only come from outside `hifi_zones` —
/// and routing it to Roon is #360's named anti-pattern. The refusal names the
/// prefixes so a client recovers in one call.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn an_unprefixed_zone_id_is_refused_by_name_instead_of_routed_to_roon() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    let calls: &[(&str, Value)] = &[
        (
            "hifi_control",
            json!({ "zone_id": "1601a5d4bare", "action": "play" }),
        ),
        (
            "hifi_control",
            json!({ "zone_id": "1601a5d4bare", "action": "volume_set", "value": 30 }),
        ),
        (
            "hifi_search",
            json!({ "query": "q", "zone_id": "1601a5d4bare" }),
        ),
        (
            "hifi_play",
            json!({ "query": "q", "zone_id": "1601a5d4bare" }),
        ),
        ("hifi_capabilities", json!({ "zone_id": "1601a5d4bare" })),
    ];

    for (tool, args) in calls {
        let result = app.call_tool(tool, args.clone()).await;
        let text = result_text(&result);
        // Every adapter names itself when it refuses an id it does not know, so
        // the absence of Roon's own wording is the proof that Roon was not asked.
        // The word "Roon" itself *does* appear, in the repair hint — which is the
        // point of the change, not a leak of the old behavior.
        assert!(
            !text.contains("Not connected to Roon"),
            "{tool}: a bare zone id must not reach the Roon adapter any more; got {text:?}"
        );
        assert!(
            text.contains("no provider prefix"),
            "{tool}: the refusal must say the id has no provider prefix; got {text:?}"
        );
        assert!(
            text.contains("'roon:1601a5d4bare'"),
            "{tool}: a client that had a working bare Roon id must be told the exact id to \
             use instead — this is what makes the behavior change recoverable in one call; \
             got {text:?}"
        );
        for prefix in [
            "roon:",
            "lms:",
            "openhome:",
            "upnp:",
            "hqplayer:",
            "applemusic:",
            "spotify:",
            "musicassistant:",
        ] {
            assert!(
                text.contains(prefix),
                "{tool}: the refusal must name the accepted prefix {prefix:?}; got {text:?}"
            );
        }

        let env = envelope(&result, tool);
        assert_eq!(
            env.get("outcome").and_then(Value::as_str),
            Some("invalid"),
            "{tool}: a malformed zone id is the client's to fix, so `invalid`, not \
             `unsupported`: {env}"
        );
        assert_eq!(
            env.pointer("/refusal/parameter").and_then(Value::as_str),
            Some("zone_id"),
            "{tool}: the refusal must name zone_id: {env}"
        );
        assert_eq!(
            env.pointer("/scope/provider").and_then(Value::as_str),
            Some("unknown"),
            "{tool}: UHC identified no provider, so it must claim none: {env}"
        );
    }
}

/// An unrecognised prefix is refused too, and it says which prefix it did not
/// recognise.
///
/// **Behavior change** for transport, search and play, which forwarded these to
/// Roon. Volume already refused them, with a sentence that blamed the zone type.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn an_unrecognised_zone_prefix_is_refused_instead_of_routed_to_roon() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    let calls: &[(&str, Value)] = &[
        (
            "hifi_control",
            json!({ "zone_id": "sonos:abc", "action": "play" }),
        ),
        (
            "hifi_control",
            json!({ "zone_id": "sonos:abc", "action": "volume_set", "value": 30 }),
        ),
        (
            "hifi_search",
            json!({ "query": "q", "zone_id": "sonos:abc" }),
        ),
        ("hifi_play", json!({ "query": "q", "zone_id": "sonos:abc" })),
        ("hifi_capabilities", json!({ "zone_id": "sonos:abc" })),
    ];

    for (tool, args) in calls {
        let result = app.call_tool(tool, args.clone()).await;
        let text = result_text(&result);
        assert!(
            !text.contains("Not connected to Roon"),
            "{tool}: an unrecognised prefix must not reach the Roon adapter; got {text:?}"
        );
        assert!(
            text.contains("sonos:"),
            "{tool}: the refusal must quote the prefix it did not recognise; got {text:?}"
        );
        assert!(
            text.contains("hqplayer:"),
            "{tool}: the refusal must name every accepted prefix; got {text:?}"
        );
    }
}

/// HQPlayer zones are listed by `hifi_zones` and dispatched through the managed
/// instance runtime rather than being forwarded to Roon.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn hqplayer_zones_are_recognised_and_report_missing_configuration() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    for args in [
        json!({ "zone_id": "hqplayer:desktop", "action": "play" }),
        json!({ "zone_id": "hqplayer:desktop", "action": "volume_set", "value": 30 }),
    ] {
        let result = app.call_tool("hifi_control", args).await;
        let text = result_text(&result);
        assert!(
            !text.contains("Not connected to Roon"),
            "an hqplayer: zone must not be forwarded to the Roon adapter; got {text:?}"
        );

        let env = envelope(&result, "hifi_control");
        assert_eq!(
            env.get("outcome").and_then(Value::as_str),
            Some("error"),
            "the zone id is valid and the missing instance is a backend error: {env}"
        );
        assert_eq!(
            env.pointer("/refusal/reason").and_then(Value::as_str),
            Some("backend_error"),
            "the instance manager owns this configuration failure: {env}"
        );
        assert_eq!(
            env.pointer("/scope/provider").and_then(Value::as_str),
            Some("hqplayer"),
            "the prefix identifies the provider: {env}"
        );
    }
}

/// `hifi_control` no longer forwards an action it does not know.
///
/// **Behavior change.** `other => other` sent anything through to the adapter,
/// so a typo surfaced as whatever that backend said — or, offline, as a device
/// lookup failure that never mentioned the action at all.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn an_unknown_hifi_control_action_is_refused_with_the_valid_action_list() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    // A well-formed zone id, so nothing but the action can be at fault.
    let result = app
        .call_tool(
            "hifi_control",
            json!({ "zone_id": "openhome:abc", "action": "frobnicate" }),
        )
        .await;
    let text = result_text(&result);
    assert!(
        text.contains("frobnicate"),
        "the refusal must quote the action it rejected; got {text:?}"
    );
    assert!(
        !text.contains("Device not found"),
        "the action must be rejected before the adapter is asked; got {text:?}"
    );
    for action in [
        "play",
        "pause",
        "playpause",
        "next",
        "previous",
        "volume_set",
        "volume_up",
        "volume_down",
    ] {
        assert!(
            text.contains(action),
            "the refusal must list the valid action {action:?}; got {text:?}"
        );
    }

    let env = envelope(&result, "hifi_control");
    assert_eq!(
        env.get("outcome").and_then(Value::as_str),
        Some("invalid"),
        "an unknown action is the client's to fix: {env}"
    );
    assert_eq!(
        env.pointer("/refusal/parameter").and_then(Value::as_str),
        Some("action"),
        "the refusal must name the action parameter: {env}"
    );
    // `operation` was an open set precisely because of `other => other`.
    assert_eq!(
        env.get("operation").and_then(Value::as_str),
        Some("unknown_action"),
        "an unrecognised action must not be echoed into `operation` as if it were one: {env}"
    );
}

/// `hifi_search` with **no** `zone_id` still routes to Roon. Unchanged, and
/// pinned so the additive claim covers it.
///
/// `None` is not a zone id: there is nothing to route by, LMS `globalsearch`
/// requires a player, and the tool's own description documents the default.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn an_absent_zone_id_still_routes_search_to_roon() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    let result = app.call_tool("hifi_search", json!({ "query": "q" })).await;
    let text = result_text(&result);
    assert!(
        text.to_lowercase().contains("not connected to roon"),
        "an absent zone_id must keep routing to Roon; got {text:?}"
    );
    assert_eq!(
        envelope(&result, "hifi_search")
            .pointer("/scope/provider")
            .and_then(Value::as_str),
        Some("roon"),
        "and it must say so, because this default is documented rather than silent"
    );
}

/// Render AGENTS.md's capability matrix **from `hifi_capabilities`' own wire
/// payload**.
///
/// Deliberately not from `mcp::capabilities`' internals. Checking a doc against
/// an internal function proves the doc agrees with a source; checking it against
/// the wire proves the doc agrees with *what a client is actually told*, which is
/// the claim AGENTS.md is making. It also means there is one renderer, here, and
/// no second copy of the table anywhere.
fn render_capability_matrix(payload: &Value) -> String {
    let providers: Vec<String> = payload
        .get("providers")
        .and_then(Value::as_array)
        .expect("providers array")
        .iter()
        .filter_map(|p| p.get("provider").and_then(Value::as_str))
        .map(str::to_string)
        .collect();

    // Header. Capability rows, provider columns — 18 x 5 reads far better tall
    // than wide, and the vocabulary is the part that grows.
    let mut out = String::from("| Capability |");
    for provider in &providers {
        out.push_str(&format!(" {provider} |"));
    }
    out.push_str("\n|---|");
    for _ in &providers {
        out.push_str("---|");
    }
    out.push('\n');

    // One footnote per distinct non-supported cell, so the table states its
    // evidence instead of asserting a symbol.
    let mut footnotes: Vec<String> = Vec::new();

    let tables: Vec<std::collections::BTreeMap<String, Value>> = providers
        .iter()
        .map(|p| capabilities_of(payload, p))
        .collect();

    for capability in EXPECTED_CAPABILITIES {
        out.push_str(&format!("| `{capability}` |"));
        for (provider, caps) in providers.iter().zip(&tables) {
            let entry = caps
                .get(*capability)
                .unwrap_or_else(|| panic!("{provider}/{capability} missing from the payload"));
            let cell = match support_of(entry) {
                SUPPORTED => "✅".to_string(),
                UNSUPPORTED => {
                    footnotes.push(format!(
                        "- ⛔ **{provider} / `{capability}`** — {}",
                        entry
                            .get("detail")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                    ));
                    "⛔".to_string()
                }
                NOT_IMPLEMENTED => {
                    let tracked = entry
                        .get("tracked_by")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    footnotes.push(format!(
                        "- 🚧 **{provider} / `{capability}`** ({tracked}) — {}",
                        entry
                            .get("detail")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                    ));
                    format!("🚧 {tracked}")
                }
                other => panic!("{provider}/{capability}: unknown state {other:?}"),
            };
            out.push_str(&format!(" {cell} |"));
        }
        out.push('\n');
    }

    out.push_str(
        "\n✅ supported · ⛔ the provider's protocol cannot do it · 🚧 the provider can, ",
    );
    out.push_str("UHC has not wired it (issue that will)\n\n");
    out.push_str("Every non-supported cell states the fact it rests on, so the claim can be ");
    out.push_str("checked rather than trusted:\n\n");
    for note in footnotes {
        out.push_str(&note);
        out.push('\n');
    }
    out
}

/// AGENTS.md's capability matrix is generated from the derived data, and this
/// test fails on drift.
///
/// #398 exists because a hand-written ❌ in that table went unchallenged for as
/// long as it took someone to read the adapters. Regenerate with:
///
/// ```sh
/// UPDATE_AGENTS_MATRIX=1 cargo test --test mcp_contract agents_md
/// ```
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn agents_md_capability_matrix_matches_the_derived_data() {
    const BEGIN: &str = "<!-- BEGIN GENERATED CAPABILITY MATRIX (#398) -->";
    const END: &str = "<!-- END GENERATED CAPABILITY MATRIX (#398) -->";

    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;
    let payload = capability_payload(&app.call_tool("hifi_capabilities", json!({})).await);
    let rendered = render_capability_matrix(&payload);

    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("AGENTS.md");
    let doc = std::fs::read_to_string(&path).expect("AGENTS.md must be readable");

    let start = doc
        .find(BEGIN)
        .unwrap_or_else(|| panic!("AGENTS.md must contain {BEGIN}"));
    let end = doc
        .find(END)
        .unwrap_or_else(|| panic!("AGENTS.md must contain {END}"));
    assert!(start < end, "AGENTS.md matrix markers are out of order");

    let current = &doc[start + BEGIN.len()..end];
    let expected = format!("\n\n{}\n", rendered.trim_end());

    if current != expected {
        if std::env::var("UPDATE_AGENTS_MATRIX").as_deref() == Ok("1") {
            let updated = format!("{}{BEGIN}{expected}{}", &doc[..start], &doc[end..]);
            std::fs::write(&path, updated).expect("AGENTS.md must be writable");
            return;
        }
        panic!(
            "AGENTS.md's capability matrix has drifted from what hifi_capabilities reports.\n\n\
             This table is generated. Do not hand-edit it — a hand-written cell is what \
             produced the ❌ against OpenHome/UPnP volume that #398 was filed to correct.\n\n\
             Regenerate with UPDATE_AGENTS_MATRIX=1 cargo test --test mcp_contract agents_md\n\n\
             --- AGENTS.md has ---\n{current}\n--- the derived data renders ---\n{expected}"
        );
    }
}

// =============================================================================
// 8. Resources (#397)
// =============================================================================
//
// `resources/list` and `resources/read` project the same read-only state the
// `read_only_hint` tools already expose, addressable by URI instead of by tool
// call. The two hard requirements the tests below check: a resource's payload
// can never disagree with its equivalent tool's (no second source of truth),
// and a client can never get a panic or an empty success for a URI that does
// not (or no longer) exists.

/// The minimum resource set the issue's acceptance criteria name: all zones,
/// bridge status, and — adapter enabled — the two HQPlayer resources. Per-zone
/// now-playing resources are asserted live, separately, in
/// `a_newly_discovered_zone_is_addressable_without_a_restart` and
/// `now_playing_resource_agrees_with_hifi_now_playing_tool_for_a_live_zone`.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn resources_list_includes_the_minimum_set_when_hqplayer_enabled() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    let result = app.list_resources().await;
    let resources = result
        .get("resources")
        .and_then(Value::as_array)
        .expect("resources/list result must contain a resources array");
    let uris: Vec<&str> = resources
        .iter()
        .filter_map(|r| r.get("uri").and_then(Value::as_str))
        .collect();

    for expected in [
        "hifi://zones",
        "hifi://status",
        "hifi://hqplayer/status",
        "hifi://hqplayer/profiles",
    ] {
        assert!(
            uris.contains(&expected),
            "resources/list must include {expected}, got {uris:?}"
        );
    }
}

/// The HQPlayer-tool filter (`hqplayer_tools_filtered_when_adapter_disabled`)
/// has a resource equivalent: the two HQPlayer resources must not be listed
/// when the adapter is disabled in settings, and nothing else may change.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn hqplayer_resources_are_absent_when_adapter_disabled() {
    let _settings = SettingsFixture::with_hqplayer(false);
    let app = TestApp::new().await;

    let result = app.list_resources().await;
    let resources = result
        .get("resources")
        .and_then(Value::as_array)
        .expect("resources/list result must contain a resources array");
    let uris: Vec<&str> = resources
        .iter()
        .filter_map(|r| r.get("uri").and_then(Value::as_str))
        .collect();

    assert_eq!(
        uris,
        vec!["hifi://zones", "hifi://status"],
        "HQPlayer disabled must yield exactly the two non-HQPlayer resources, in order"
    );
}

/// `hifi://zones` must carry exactly what `hifi_zones` returns for the same
/// state — the tool/resource agreement the acceptance criteria require.
/// Trivially true with no zones connected; the live-zone case is asserted in
/// `now_playing_resource_agrees_with_hifi_now_playing_tool_for_a_live_zone`,
/// which would fail if the two payloads were ever computed differently.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn zones_resource_agrees_with_hifi_zones_tool() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    let tool_text = result_text(&app.call_tool("hifi_zones", json!({})).await);
    let tool_value: Value = serde_json::from_str(&tool_text).expect("hifi_zones must return JSON");

    let read = app.read_resource("hifi://zones").await;
    let resource_text = read
        .pointer("/result/contents/0/text")
        .and_then(Value::as_str)
        .expect("hifi://zones must return text contents");
    let resource_value: Value =
        serde_json::from_str(resource_text).expect("hifi://zones contents must be JSON");

    assert_eq!(
        tool_value, resource_value,
        "hifi://zones must carry exactly the hifi_zones tool's payload"
    );
}

/// A live zone through a real mock LMS server and adapter — the strongest form
/// of the tool/resource agreement test, because it fails if the resource path
/// and the tool path ever compute the now-playing payload differently for a
/// zone that actually has state (title, artist, album).
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn now_playing_resource_agrees_with_hifi_now_playing_tool_for_a_live_zone() {
    let h = LmsHarness::start().await;
    let zone_id = h.zone_id();

    let tool_text = result_text(
        &h.app
            .call_tool("hifi_now_playing", json!({ "zone_id": zone_id }))
            .await,
    );
    let tool_value: Value =
        serde_json::from_str(&tool_text).expect("hifi_now_playing must return JSON");
    assert_eq!(
        tool_value.get("title").and_then(Value::as_str),
        Some("So What"),
        "sanity: the mock's now-playing must reach the tool at all: {tool_value}"
    );

    let uri = format!("hifi://zones/{zone_id}");
    let read = h.app.read_resource(&uri).await;
    let resource_text = read
        .pointer("/result/contents/0/text")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("{uri} must return text contents: {read}"));
    let resource_value: Value =
        serde_json::from_str(resource_text).expect("resource contents must be JSON");

    assert_eq!(
        tool_value, resource_value,
        "hifi://zones/{{zone_id}} must carry exactly the hifi_now_playing tool's payload"
    );

    h.stop().await;
}

/// The design's central claim: a zone discovered *after* a client's last
/// `resources/list` is addressable on the very next call, with no restart,
/// because per-zone resources are enumerated live from `ZoneAggregator` rather
/// than fixed at startup or behind a resource template.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn a_newly_discovered_zone_is_addressable_without_a_restart() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let bus = create_bus();
    let state = build_state_with_bus(bus.clone(), None, None).await;

    let aggregator = state.aggregator.clone();
    let aggregator_task = tokio::spawn(async move { aggregator.run().await });

    let app = TestApp::with_state(state.clone());

    let before = app.list_resources().await;
    let before_uris: Vec<String> = before
        .get("resources")
        .and_then(Value::as_array)
        .expect("resources array")
        .iter()
        .filter_map(|r| r.get("uri").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    assert!(
        !before_uris.iter().any(|u| u.starts_with("hifi://zones/")),
        "no zone-specific resource must exist before any zone is discovered: {before_uris:?}"
    );

    let zone_id = "roon:injected-zone".to_string();
    bus.publish(unified_hifi_control::bus::BusEvent::ZoneDiscovered {
        zone: unified_hifi_control::bus::Zone {
            zone_id: zone_id.clone(),
            zone_name: "Injected Zone".to_string(),
            state: unified_hifi_control::bus::PlaybackState::Stopped,
            volume_control: None,
            now_playing: None,
            source: "roon".to_string(),
            is_controllable: true,
            is_seekable: false,
            last_updated: 0,
            is_play_allowed: true,
            is_pause_allowed: true,
            is_next_allowed: true,
            is_previous_allowed: true,
        },
    });

    let mut found = false;
    for _ in 0..100 {
        if state.aggregator.get_zone(&zone_id).await.is_some() {
            found = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(found, "the injected zone never reached the aggregator");

    let after = app.list_resources().await;
    let after_uris: Vec<String> = after
        .get("resources")
        .and_then(Value::as_array)
        .expect("resources array")
        .iter()
        .filter_map(|r| r.get("uri").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    let expected_uri = format!("hifi://zones/{zone_id}");
    assert!(
        after_uris.contains(&expected_uri),
        "the newly discovered zone must be addressable with no restart: {after_uris:?}"
    );

    aggregator_task.abort();
}

/// An unknown scheme, and a zone id the aggregator has never held, must both
/// yield a proper JSON-RPC error — never a panic, and never an empty success a
/// client could mistake for "this resource has no content".
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn unknown_or_stale_resource_uri_is_a_proper_error() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    for uri in ["hifi://nonsense", "hifi://zones/does-not-exist"] {
        let response = app.read_resource(uri).await;
        let error = response
            .get("error")
            .unwrap_or_else(|| panic!("{uri}: must be refused, got {response}"));
        assert_eq!(
            error.get("code").and_then(Value::as_i64),
            Some(-32002),
            "{uri}: expected the MCP-conventional resource-not-found code: {error}"
        );
        assert_eq!(
            error.pointer("/data/uri").and_then(Value::as_str),
            Some(uri),
            "{uri}: the offending uri must be echoed in the error data: {error}"
        );
        assert!(
            error
                .pointer("/data/hint")
                .and_then(Value::as_str)
                .is_some_and(|h| h.contains("resources/list")),
            "{uri}: a stale/unknown resource must point at resources/list to recover, \
             the way hifi_now_playing's UnknownTarget refusal names hifi_zones: {error}"
        );
        assert!(
            response.get("result").is_none(),
            "{uri}: must not also carry a result: {response}"
        );
    }
}

/// The issue's hard constraint — "a resource and its equivalent tool must
/// never be able to disagree" — is enforced structurally for all five
/// resources (`hqp_status_payload`/`hqp_profiles_payload` are the single
/// function each of the tool and the resource call), but the acceptance
/// criteria only require a *test* for zones and now-playing. This closes that
/// gap for HQPlayer status specifically, reusing
/// `hqplayer_round_trip_reports_a_live_connection`'s mock-server harness so the
/// payload is non-trivial (`connected: true`, a real `host`), not just the
/// vacuously-equal all-`None`/disconnected case.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn hqplayer_status_resource_agrees_with_the_tool_for_a_live_connection() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let mock = MockHqpServer::start().await;

    let state = build_state(None).await;
    state
        .hqplayer
        .configure(
            mock.addr().ip().to_string(),
            Some(mock.addr().port()),
            None,
            None,
            None,
        )
        .await;
    state
        .hqplayer
        .connect()
        .await
        .expect("HQPlayer must connect to the mock");
    state
        .hqp_instances
        .refresh_instance("default")
        .await
        .expect("the coherent observation must reach the aggregator");

    let app = TestApp::with_state(state.clone());

    let mut connected = false;
    for _ in 0..50 {
        if state
            .aggregator
            .get_hqplayer_snapshot("default")
            .await
            .is_some_and(|snapshot| snapshot.observation.connection.connected)
        {
            connected = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(connected, "HQPlayer adapter never connected to the mock");

    let tool_text = result_text(&app.call_tool("hifi_hqplayer_status", json!({})).await);
    let tool_value: Value = serde_json::from_str(&tool_text)
        .unwrap_or_else(|e| panic!("hifi_hqplayer_status must return JSON: {e}\n{tool_text}"));
    assert_eq!(
        tool_value.get("connected"),
        Some(&json!(true)),
        "sanity: the mock's connection must reach the tool at all: {tool_value}"
    );

    let read = app.read_resource("hifi://hqplayer/status").await;
    let resource_text = read
        .pointer("/result/contents/0/text")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("hifi://hqplayer/status must return text contents: {read}"));
    let resource_value: Value =
        serde_json::from_str(resource_text).expect("resource contents must be JSON");

    assert_eq!(
        tool_value, resource_value,
        "hifi://hqplayer/status must carry exactly the hifi_hqplayer_status tool's payload"
    );

    mock.stop().await;
}

/// The profiles counterpart to the status test above. Trivially equal with no
/// profiles cached (both are `[]`), which is honest: `get_cached_profiles`
/// needs a `list_profiles` round-trip the mock doesn't drive here, and the
/// point of this test is the shared-function property (`hqp_profiles_payload`
/// is the one place either path reads from), not a specific profile list.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn hqplayer_profiles_resource_agrees_with_hifi_hqplayer_profiles_tool() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    let tool_text = result_text(&app.call_tool("hifi_hqplayer_profiles", json!({})).await);
    assert!(tool_text.contains("Web credentials not configured"));
    let read = app.read_resource("hifi://hqplayer/profiles").await;
    assert_eq!(
        read.pointer("/error/data/reason").and_then(Value::as_str),
        Some("Web credentials not configured"),
        "hifi://hqplayer/profiles must expose the same unavailable reason as the tool: {read}"
    );
}

/// `hifi://status`'s counterpart. Both paths call `status_payload` directly, so
/// this is the last of the five resources without a dedicated agreement test.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn status_resource_agrees_with_hifi_status_tool() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;

    let tool_text = result_text(&app.call_tool("hifi_status", json!({})).await);
    let tool_value: Value = serde_json::from_str(&tool_text).expect("hifi_status must return JSON");

    let read = app.read_resource("hifi://status").await;
    let resource_text = read
        .pointer("/result/contents/0/text")
        .and_then(Value::as_str)
        .expect("hifi://status must return text contents");
    let resource_value: Value =
        serde_json::from_str(resource_text).expect("resource contents must be JSON");

    assert_eq!(
        tool_value, resource_value,
        "hifi://status must carry exactly the hifi_status tool's payload"
    );
}

// =============================================================================
// Zone visibility (per-zone hide list)
// =============================================================================

/// Publish a bare zone onto the bus and wait for the aggregator to hold it.
///
/// Republishes rather than sleeping-then-publishing-once. The bus is a broadcast channel, so an
/// event published before `ZoneAggregator::run` has attached its subscription is dropped with no
/// error — and a fixed sleep only makes that race less likely on an unloaded machine, which is the
/// worst kind of test flake. `ZoneDiscovered` is idempotent in the aggregator (it upserts by
/// `zone_id`), so repeating it until the zone is observably held is safe and removes the race
/// outright.
async fn seed_zone(
    bus: &unified_hifi_control::bus::SharedBus,
    state: &AppState,
    zone_id: &str,
    zone_name: &str,
) {
    let zone = unified_hifi_control::bus::Zone {
        zone_id: zone_id.to_string(),
        zone_name: zone_name.to_string(),
        state: unified_hifi_control::bus::PlaybackState::Stopped,
        volume_control: None,
        now_playing: None,
        source: zone_id.split(':').next().unwrap_or("roon").to_string(),
        is_controllable: true,
        is_seekable: false,
        last_updated: 0,
        is_play_allowed: true,
        is_pause_allowed: true,
        is_next_allowed: true,
        is_previous_allowed: true,
    };

    for _ in 0..100 {
        bus.publish(unified_hifi_control::bus::BusEvent::ZoneDiscovered { zone: zone.clone() });
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        if state.aggregator.get_zone(zone_id).await.is_some() {
            return;
        }
    }
    panic!("zone {zone_id} never reached the aggregator");
}

/// A zone the user hid must be withheld from **all three** MCP zone surfaces, not just the obvious
/// one.
///
/// `hifi_zones`, the `hifi://zones/...` resource enumeration, and `hifi_capabilities` each read
/// `aggregator.get_zones()` directly before this work. Filtering only `hifi_zones` — the tempting
/// one-line fix, since it is the tool named "zones" — leaves the hidden zone advertised as a
/// resource and described in the capability report, so an assistant still finds it and offers it.
/// This test fails that fix.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn a_hidden_zone_is_withheld_from_every_mcp_zone_surface() {
    let _settings = SettingsFixture::with_hidden_zones(&["roon:phone"]);
    let bus = create_bus();
    let state = build_state_with_bus(bus.clone(), None, None).await;
    let aggregator = state.aggregator.clone();
    let aggregator_task = tokio::spawn(async move { aggregator.run().await });
    // Let the aggregator's bus subscription attach before the first publish, or the event races the
    // subscribe and is dropped.
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    seed_zone(&bus, &state, "roon:phone", "My Phone").await;
    seed_zone(&bus, &state, "roon:kitchen", "Kitchen").await;

    let app = TestApp::with_state(state.clone());

    // 1. hifi_zones
    let zones_text = result_text(&app.call_tool("hifi_zones", json!({})).await);
    assert!(
        !zones_text.contains("roon:phone"),
        "hifi_zones must not list a hidden zone: {zones_text}"
    );
    assert!(
        zones_text.contains("roon:kitchen"),
        "hifi_zones must still list the zones that are not hidden: {zones_text}"
    );

    // 2. resource enumeration
    let resources = app.list_resources().await;
    let uris: Vec<String> = resources
        .get("resources")
        .and_then(Value::as_array)
        .expect("resources array")
        .iter()
        .filter_map(|r| r.get("uri").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    assert!(
        !uris.iter().any(|u| u == "hifi://zones/roon:phone"),
        "a hidden zone must not be advertised as a resource: {uris:?}"
    );
    assert!(
        uris.iter().any(|u| u == "hifi://zones/roon:kitchen"),
        "visible zones must still be advertised as resources: {uris:?}"
    );

    // 3. hifi_capabilities
    let caps_text = result_text(&app.call_tool("hifi_capabilities", json!({})).await);
    assert!(
        !caps_text.contains("roon:phone"),
        "hifi_capabilities must not describe a hidden zone: {caps_text}"
    );
    assert!(
        caps_text.contains("roon:kitchen"),
        "hifi_capabilities must still describe visible zones: {caps_text}"
    );

    aggregator_task.abort();
}

/// Hiding declutters lists; it does not withdraw control.
///
/// This is the guardrail that stops "hidden" from quietly becoming "denied". Knob bindings, MCP
/// `zone_id` arguments, and HQPlayer links all address zones by ID, so an implementation that
/// filtered the *control* path too would silently break working setups on upgrade — and would still
/// pass every list-filtering assertion above.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn a_hidden_zone_remains_controllable_by_id() {
    let _settings = SettingsFixture::with_hidden_zones(&["roon:phone"]);
    let bus = create_bus();
    let state = build_state_with_bus(bus.clone(), None, None).await;
    let aggregator = state.aggregator.clone();
    let aggregator_task = tokio::spawn(async move { aggregator.run().await });
    // Let the aggregator's bus subscription attach before the first publish, or the event races the
    // subscribe and is dropped.
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    seed_zone(&bus, &state, "roon:phone", "My Phone").await;

    let app = TestApp::with_state(state.clone());

    let now_playing = app
        .call_tool("hifi_now_playing", json!({ "zone_id": "roon:phone" }))
        .await;
    let text = result_text(&now_playing);
    assert!(
        !text.to_lowercase().contains("not found"),
        "a hidden zone must still resolve when addressed by ID: {text}"
    );

    let read = app.read_resource("hifi://zones/roon:phone").await;
    assert!(
        read.pointer("/result/contents/0/text").is_some(),
        "a hidden zone's resource must still be readable when addressed directly: {read}"
    );

    aggregator_task.abort();
}

/// Ordering must reach MCP too, not just the web UI.
///
/// Before this work `hifi_zones` returned `HashMap::values()`, so two identical calls could return
/// two different orders. An assistant told "play in the second zone" would act on different
/// hardware each time.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn hifi_zones_is_ordered_and_stable_across_calls() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let bus = create_bus();
    let state = build_state_with_bus(bus.clone(), None, None).await;
    let aggregator = state.aggregator.clone();
    let aggregator_task = tokio::spawn(async move { aggregator.run().await });

    // Seeded in an order that is neither alphabetical nor reverse-alphabetical, and with mixed case
    // so a byte-order sort would put `attic` last rather than first.
    seed_zone(&bus, &state, "roon:z", "Zed").await;
    seed_zone(&bus, &state, "roon:a", "attic").await;
    seed_zone(&bus, &state, "roon:m", "Middle").await;

    let app = TestApp::with_state(state.clone());

    let first: Value =
        serde_json::from_str(&result_text(&app.call_tool("hifi_zones", json!({})).await))
            .expect("hifi_zones must return JSON");
    let names: Vec<&str> = first
        .as_array()
        .expect("hifi_zones returns an array")
        .iter()
        .filter_map(|z| z.get("zone_name").and_then(Value::as_str))
        .collect();
    assert_eq!(
        names,
        vec!["attic", "Middle", "Zed"],
        "hifi_zones must be sorted by name, case-insensitively"
    );

    for _ in 0..5 {
        let again: Value =
            serde_json::from_str(&result_text(&app.call_tool("hifi_zones", json!({})).await))
                .expect("hifi_zones must return JSON");
        assert_eq!(first, again, "hifi_zones order must not vary between calls");
    }

    aggregator_task.abort();
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn listening_history_reads_committed_roon_plays_without_leaking_profile_or_replaying_hints() {
    use unified_hifi_control::adapters::roon::history::{RoonHistoryPlay, HISTORY_KEY};
    use unified_hifi_control::bus::runtime::{
        build_runtime, ProjectionCommit, ProjectionEntry, ProjectionKind, ProjectionPayload,
        ProjectionSource, ProjectionUpdate,
    };
    use unified_hifi_control::bus::{NowPlaying, PlaybackState, Zone};
    let _settings = SettingsFixture::with_hidden_zones(&["roon:hidden"]);
    let state = build_state(None).await;
    // No broadcast subscriber: the authoritative commit alone must be sufficient.
    let runtime = build_runtime(state.aggregator.clone(), 1, 1);
    let actor = tokio::spawn(runtime.projection_actor.run());
    let ingress = runtime.projection_ingress;
    let app = TestApp::with_state(state);
    let name = "hifi_listening_history";
    let projection =
        |epoch, sequence, instance: Option<&str>, key: &str, payload| ProjectionUpdate {
            source: ProjectionSource {
                adapter: "roon".into(),
                instance: instance.map(str::to_owned),
                epoch,
            },
            sequence,
            kind: ProjectionKind::Snapshot,
            caused_by: None,
            entries: vec![ProjectionEntry {
                key: key.into(),
                payload,
            }],
        };
    for (sequence, id, title) in [
        (1, "roon:room", "Live"),
        (2, "roon:room", "Live"),
        (3, "roon:hidden", "Private"),
    ] {
        let zone = Zone {
            zone_id: id.into(),
            zone_name: id.into(),
            source: "roon".into(),
            state: PlaybackState::Playing,
            now_playing: Some(NowPlaying {
                title: title.into(),
                artist: "Artist".into(),
                album: "Record".into(),
                image_key: None,
                metadata: None,
                seek_position: Some(sequence as f64),
                duration: None,
                repeat_mode: None,
                shuffle: None,
            }),
            volume_control: None,
            is_controllable: true,
            is_seekable: false,
            last_updated: 0,
            is_play_allowed: true,
            is_pause_allowed: true,
            is_next_allowed: true,
            is_previous_allowed: true,
        };
        ingress
            .submit(projection(
                1,
                sequence,
                None,
                &format!("zone:{id}"),
                ProjectionPayload::Zone(Box::new(zone)),
            ))
            .await
            .unwrap();
    }
    let now = chrono::Utc::now().timestamp() as u64;
    let export = |title: &str, age| RoonHistoryPlay {
        started_at: now - age,
        title: title.into(),
        artist: "Artist".into(),
        album: Some("Record".into()),
        track_id: Some("private-track-ID".into()),
        completion_pct: Some(85.0),
        genres: vec!["Jazz".into()],
    };
    let history = |epoch, seq, rows: Option<Vec<_>>| {
        projection(
            epoch,
            seq,
            Some("history"),
            HISTORY_KEY,
            ProjectionPayload::RoonHistory(rows.map(Arc::new)),
        )
    };
    let rows = vec![export("Live", 0), export("Past", 3600)];
    for seq in 1..=2 {
        ingress
            .submit(history(1, seq, Some(rows.clone())))
            .await
            .unwrap();
    }
    let read = app.call_tool(name, json!({"provider":"roon"})).await;
    let data = &read["structuredContent"]["data"];
    assert_eq!(data["matched_plays"], 2, "{read}");
    assert_eq!(data["coverage"]["unknown_zone_plays"], 1);
    assert_eq!(data["plays"][0]["source"], "aggregator+roon_history");
    assert_eq!(data["plays"][0]["completion_pct"], 85.0);
    assert_eq!(data["plays"][1]["started_at"], now - 3600);
    assert!(data["plays"][1]["zone_id"].is_null());
    assert!(data["plays"][1]["observed_seconds"].is_null());
    assert!(!read.to_string().contains("private-track-ID"));
    for args in [json!({}), json!({"zone_id":"roon:room"})] {
        let result = app.call_tool(name, args).await;
        let data = &result["structuredContent"]["data"];
        assert_eq!(data["matched_plays"], 1);
        assert_eq!(data["plays"][0]["source"], "aggregator");
        assert!(data["plays"][0]["completion_pct"].is_null());
        assert_eq!(data["coverage"]["unknown_zone_plays"], 0);
    }
    let summary = app
        .call_tool(
            name,
            json!({"provider":"roon","genre":"jazz","group_by":"album"}),
        )
        .await;
    assert_eq!(
        summary["structuredContent"]["data"]["groups"][0]["play_count"],
        2
    );
    ingress.submit(history(2, 1, None)).await.unwrap();
    assert!(matches!(
        ingress.submit(history(1, 3, Some(rows))).await.unwrap(),
        ProjectionCommit::StaleIgnored { .. }
    ));
    let revoked = app.call_tool(name, json!({"provider":"roon"})).await;
    let data = &revoked["structuredContent"]["data"];
    assert_eq!(data["coverage"]["roon_backfill"], "unavailable");
    assert_eq!(data["matched_plays"], 1);
    assert_eq!(data["plays"][0]["title"], "Live");
    assert!(data["plays"][0]["recording_id"].is_null());
    drop(ingress);
    actor.await.unwrap();
}

async fn history_with_apple_play() -> TestApp {
    use unified_hifi_control::bus::{BusEvent, NowPlaying, PlaybackState};
    use unified_hifi_control::mcp::feedback::{
        FeedbackConfidence, FeedbackRecord, FeedbackSignal, FeedbackSource,
    };

    let bus = create_bus();
    let mut state = build_state_with_bus(bus.clone(), None, None).await;
    state.apple_feedback = Default::default();
    let aggregator = state.aggregator.clone();
    let task = tokio::spawn(async move { aggregator.run().await });
    let owner = "applemusic:owner";
    seed_zone(&bus, &state, owner, "Owner").await;
    seed_zone(&bus, &state, "applemusic:other", "Other").await;
    state
        .apple_feedback
        .record(FeedbackRecord {
            event_id: "internal-event".into(),
            zone_id: owner.into(),
            reference: "unverified-ref".into(),
            signal: FeedbackSignal::Rating,
            source: FeedbackSource::User,
            rating: Some(4),
            reason: Some("private note".into()),
            explicit: true,
            confidence: FeedbackConfidence::Explicit,
            recorded_at: 123,
        })
        .await
        .unwrap();
    let mut zone = state.aggregator.get_zone(owner).await.unwrap();
    zone.state = PlaybackState::Playing;
    zone.now_playing = Some(NowPlaying {
        title: "Private track".into(),
        artist: "Private artist".into(),
        album: "Private album".into(),
        image_key: None,
        seek_position: Some(0.0),
        duration: Some(180.0),
        metadata: None,
        repeat_mode: None,
        shuffle: None,
    });
    bus.publish(BusEvent::ZoneDiscovered { zone });
    for _ in 0..100 {
        if state.aggregator.get_now_playing(owner).await.is_some() {
            task.abort();
            return TestApp::with_state(state);
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    task.abort();
    panic!("Apple Music playback never reached the aggregator")
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn listening_history_is_a_scoped_read_not_a_cross_owner_feed() {
    let _settings = SettingsFixture::with_hqplayer(false);
    let app = history_with_apple_play().await;
    let name = "hifi_listening_history";
    let listed = app.list_tools().await;
    let tool = listed["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == name)
        .unwrap();
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    assert_eq!(tool["annotations"]["destructiveHint"], false);
    let result = app
        .call_tool(
            name,
            json!({"zone_id":"applemusic:owner", "provider":"applemusic"}),
        )
        .await;
    let env = &result["structuredContent"];
    assert_eq!(env["tool"], name);
    assert_eq!(env["outcome"], "ok", "{result}");
    assert_eq!(env["scope"]["zone_id"], "applemusic:owner");
    assert_eq!(env["data"]["plays"][0]["title"], "Private track");
    assert_eq!(env["data"]["matched_plays"], 1);
    assert_eq!(
        serde_json::from_str::<Value>(&result_text(&result)).unwrap(),
        env["data"]
    );
    assert_eq!(
        env["data"]["explicit_feedback"],
        json!([{"signal":"rating","rating":4,"recorded_at":123}])
    );
    for args in [
        json!({"zone_id":"applemusic:owner","group_by":"artist"}),
        json!({"zone_id":"applemusic:owner","recording":"Private track"}),
    ] {
        let result = app.call_tool(name, args).await;
        let data = &result["structuredContent"]["data"];
        assert_eq!(data["matched_plays"], 1);
        assert!(data.get("explicit_feedback").is_none());
    }
    for args in [json!({}), json!({"zone_id":"applemusic:other"})] {
        let result = app.call_tool(name, args).await;
        let data = &result["structuredContent"]["data"];
        assert_eq!(data["plays"], json!([]), "{result}");
        assert_eq!(data["matched_plays"], 0);
        assert!(data["coverage"]["newest_play_at"].is_null());
        assert!(data.get("explicit_feedback").is_none());
    }
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn listening_history_invalid_filters_never_expand_the_scope() {
    let app = TestApp::new().await;
    for (args, parameter) in [
        (json!({"provider":"applemusic"}), "zone_id"),
        (json!({"zone_id":"applemusic:owner:child"}), "zone_id"),
        (json!({"zone_id":"roon:absent"}), "zone_id"),
        (json!({"provider":"made-up"}), "provider"),
        (json!({"zone_id":"roon:x","provider":"lms"}), "provider"),
        (json!({"timezone":"Not/AZone"}), "timezone"),
        (json!({"limit":101}), "limit"),
    ] {
        let result = app.call_tool("hifi_listening_history", args).await;
        assert_eq!(result["isError"], true, "{result}");
        let env = &result["structuredContent"];
        assert_eq!(env["outcome"], "invalid");
        assert_eq!(env["refusal"]["parameter"], parameter);
        assert!(env.get("data").is_none());
    }
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn music_details_is_explicit_read_only_open_world_and_returns_machine_refusals() {
    let app = TestApp::new().await;
    let listed = app.list_tools().await;
    let tool = listed["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "hifi_music_details")
        .expect("explicit music context read must be advertised");
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    assert_eq!(tool["annotations"]["destructiveHint"], false);
    assert_eq!(tool["annotations"]["openWorldHint"], true);
    let description = tool["description"].as_str().expect("tool description");
    assert!(description.contains("first read can be slow"));
    assert!(description.contains("ambiguous candidate facts as certain"));
    assert!(description.contains("source facts with provenance and attribution"));
    let result = app
        .call_tool(
            "hifi_music_details",
            json!({"zone_id": UNKNOWN_ROON_ZONE, "language": "en"}),
        )
        .await;
    assert_eq!(result["isError"], true);
    assert_eq!(
        result["structuredContent"]["refusal"]["code"],
        "ZONE_NOT_FOUND"
    );
    assert_eq!(
        result["structuredContent"]["params"]["zone_id"],
        UNKNOWN_ROON_ZONE
    );
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn music_details_invalid_requests_keep_contract_code() {
    let app = TestApp::new().await;
    for args in [
        json!({"zone_id":"roon:test"}),
        json!({"zone_id":"roon:test","language":"en","endpoint":"http://attacker"}),
        json!({"zone_id":"roon:test","language":"not-a-wiki-language"}),
    ] {
        let result = app.call_tool("hifi_music_details", args).await;
        assert_eq!(result["isError"], true);
        assert_eq!(
            result["structuredContent"]["refusal"]["code"],
            "INVALID_REQUEST"
        );
        assert_eq!(result["structuredContent"]["outcome"], "invalid");
    }
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn music_details_consumer_preserves_cloud_attribution_and_uncertainty() {
    use unified_hifi_control::{
        cloud_connector::music::{MusicDetails, MusicError, MusicIdentity},
        mcp::tools::music_details::{handle_music_details_with_service, HifiMusicDetailsTool},
        music_context::{MusicContextService, MusicDetailsReader},
    };
    struct Reader {
        status: &'static str,
    }
    impl MusicDetailsReader for Reader {
        fn fetch<'a>(
            &'a self,
            _: &'a std::path::Path,
            _: &'a MusicIdentity,
            token: &'a str,
            language: &'a str,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<MusicDetails, MusicError>> + Send + 'a>,
        > {
            Box::pin(async move {
                if self.status == "not_paired" {
                    return Err(MusicError::NotPaired);
                }
                if self.status == "refused" {
                    return Err(MusicError::Refused(401));
                }
                // Shape comes from hiphi-cloud edge/src/music/details.ts publicSource/packet,
                // types.ts SourceDocument/SourceLicense and catalog.ts MusicCatalogResult.
                // Values are bounded sample evidence, not a claim of deployed catalog coverage.
                let mut packet = json!({"version":1,"item_token":token,"status":self.status,
                    "catalog":[{"generationId":"sample-generation","snapshot":"20261001-000000","candidates":[{"kind":"artist","mbid":"11111111-1111-1111-1111-111111111111","name":"Example artist","wikidataIds":["Q123"],"facts":[]}],"ambiguous":false,"truncated":false,"source":"musicbrainz-snapshot","basis":"metadata-candidates"}],
                    "sources":[{"status":"stale","document":{
                        "source":"wikipedia","canonicalId":"en:123","sourceUrl":"https://en.wikipedia.org/wiki/Example","sourceRevision":"456","retrievedAt":"2026-10-01T00:00:00Z",
                        "rawHash":{"algorithm":"sha256","scope":"http-response-body","value":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"},
                        "mediaType":"application/json","rawText":"Sample attributed extract","entityScope":"artist","extractorVersion":"sample-extractor-v1","policyVersion":"sample-policy-v1",
                        "license":{"id":"CC-BY-SA-4.0","url":"https://creativecommons.org/licenses/by-sa/4.0/","attribution":"Wikipedia contributors","historyUrl":"https://en.wikipedia.org/w/index.php?title=Example&action=history","modification":"extracted","modificationsShareAlike":{"id":"CC-BY-SA-4.0","url":"https://creativecommons.org/licenses/by-sa/4.0/"}},
                        "facts":[{"field":"summary","value":"Sample attributed extract","scope":"artist"}],"presentationTruncated":false
                    }}],
                    "entities":[{"kind":"artist","mbid":"11111111-1111-1111-1111-111111111111","qid":"Q123","basis":"metadata-candidates"}],
                    "genres":[{"id":"Q8341","label":"jazz","source":"https://www.wikidata.org/wiki/Q8341"}],
                    "unavailable":["listenbrainz:outage"],"language":language,"stale":true,"presentationTruncated":false,
                    "future_section":{"provenance":"retained"}});
                if self.status == "ambiguous" {
                    packet["catalog"].as_array_mut().unwrap().push(json!({
                        "generationId":"sample-generation", "snapshot":"20261001-000000",
                        "candidates":[
                            {"kind":"recording","mbid":"22222222-2222-2222-2222-222222222222","name":"Example track","facts":[]},
                            {"kind":"recording","mbid":"33333333-3333-3333-3333-333333333333","name":"Example track","facts":[]}
                        ], "ambiguous":true,"truncated":false,"source":"musicbrainz-snapshot","basis":"metadata-candidates"
                    }));
                }
                if self.status == "unavailable" {
                    for section in ["catalog", "sources", "entities", "genres"] {
                        packet[section] = json!([]);
                    }
                    packet["unavailable"] = json!(["musicbrainz-snapshot", "wikipedia:outage"]);
                    packet["stale"] = json!(false);
                }
                Ok(serde_json::from_value(packet).unwrap())
            })
        }
    }
    let bus = create_bus();
    let state = build_state_with_bus(bus.clone(), None, None).await;
    let aggregator = state.aggregator.clone();
    let task = tokio::spawn(async move { aggregator.run().await });
    seed_zone(&bus, &state, "roon:context", "Context").await;
    let mut zone = state.aggregator.get_zone("roon:context").await.unwrap();
    zone.now_playing = Some(unified_hifi_control::bus::NowPlaying {
        title: "Example track".into(),
        artist: "Example artist".into(),
        album: "Example album".into(),
        image_key: None,
        seek_position: None,
        duration: Some(180.0),
        metadata: None,
        repeat_mode: None,
        shuffle: None,
    });
    for _ in 0..100 {
        bus.publish(unified_hifi_control::bus::BusEvent::ZoneDiscovered { zone: zone.clone() });
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        if state
            .aggregator
            .get_now_playing("roon:context")
            .await
            .is_some()
        {
            break;
        }
    }
    assert!(state
        .aggregator
        .get_now_playing("roon:context")
        .await
        .is_some());
    for status in ["partial", "ambiguous", "unavailable"] {
        let service = MusicContextService::new(
            Arc::new(Reader { status }),
            1,
            std::time::Duration::from_secs(1),
        );
        let result = handle_music_details_with_service(
            &state,
            HifiMusicDetailsTool {
                zone_id: "roon:context".into(),
                language: "en".into(),
            },
            &service,
        )
        .await
        .unwrap();
        let result = serde_json::to_value(result).unwrap();
        assert_ne!(result["isError"], true);
        assert_eq!(result["structuredContent"]["outcome"], "ok");
        let data = &result["structuredContent"]["data"];
        // Context association fields are consumed by caller selection checks; the details
        // subtree is the extensible upstream Cloud contract, displayed with its provenance.
        assert_eq!(
            data.as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["details", "identity", "language", "version", "zone_id"]
        );
        assert_eq!(data["zone_id"], "roon:context");
        assert_eq!(data["language"], "en");
        assert_eq!(data["identity"]["title"], "Example track");
        assert_eq!(data["details"]["status"], status);
        assert!(data["details"]["catalog"].is_array());
        if status == "unavailable" {
            assert_eq!(data["details"]["sources"], json!([]));
        } else {
            let source = &data["details"]["sources"][0];
            assert_eq!(source["status"], "stale");
            assert_eq!(source["document"]["sourceRevision"], "456");
            assert_eq!(source["document"]["license"]["id"], "CC-BY-SA-4.0");
            assert_eq!(
                source["document"]["license"]["attribution"],
                "Wikipedia contributors"
            );
            assert_eq!(source["document"]["license"]["modification"], "extracted");
            assert_eq!(
                source["document"]["license"]["modificationsShareAlike"]["id"],
                "CC-BY-SA-4.0"
            );
            assert!(source["document"].get("raw").is_none());
            assert_eq!(source["document"]["rawHash"]["scope"], "http-response-body");
        }
        assert_eq!(data["details"]["future_section"]["provenance"], "retained");
        assert_eq!(data["details"]["stale"], status != "unavailable");
        assert_eq!(
            serde_json::from_str::<Value>(&result_text(&result)).unwrap(),
            *data
        );
        let http = unified_hifi_control::api::music_details::response(
            &service,
            &state.aggregator,
            &unified_hifi_control::config::get_config_dir(),
            "roon:context",
            Ok(axum::extract::Query(
                serde_json::from_value(json!({"language":"en"})).unwrap(),
            )),
        )
        .await;
        assert_eq!(http.status(), axum::http::StatusCode::OK);
        assert_eq!(http.headers()["cache-control"], "private, no-store");
        let mut http_data: Value = serde_json::from_slice(
            &axum::body::to_bytes(http.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        let mut mcp_data = data.clone();
        for payload in [&mut http_data, &mut mcp_data] {
            let token = payload["details"]["item_token"].as_str().unwrap();
            assert!(!token.is_empty() && token.len() <= 128);
            assert!(token
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'));
            payload["details"]["item_token"] = json!("independent-request-token");
        }
        assert_eq!(
            http_data, mcp_data,
            "both transports preserve exactly the same attributed context"
        );
    }
    for (status, code) in [
        ("not_paired", "CLOUD_NOT_PAIRED"),
        ("refused", "MUSIC_DETAILS_UNAVAILABLE"),
    ] {
        let service = MusicContextService::new(
            Arc::new(Reader { status }),
            1,
            std::time::Duration::from_secs(1),
        );
        let result = serde_json::to_value(
            handle_music_details_with_service(
                &state,
                HifiMusicDetailsTool {
                    zone_id: "roon:context".into(),
                    language: "en".into(),
                },
                &service,
            )
            .await
            .unwrap(),
        )
        .unwrap();
        assert_eq!(result["isError"], true);
        assert_eq!(result["structuredContent"]["refusal"]["code"], code);
        let http = unified_hifi_control::api::music_details::response(
            &service,
            &state.aggregator,
            &unified_hifi_control::config::get_config_dir(),
            "roon:context",
            Ok(axum::extract::Query(
                serde_json::from_value(json!({"language":"en"})).unwrap(),
            )),
        )
        .await;
        assert_eq!(http.status(), axum::http::StatusCode::SERVICE_UNAVAILABLE);
        let body: Value = serde_json::from_slice(
            &axum::body::to_bytes(http.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(body["code"], code);
        assert_eq!(
            body["error"],
            result["structuredContent"]["refusal"]["detail"]
        );
        assert!(
            !result_text(&result).contains("401"),
            "upstream authorization must not become local authorization"
        );
    }
    task.abort();
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn music_details_both_transports_refuse_late_context_for_changed_music() {
    use unified_hifi_control::{
        cloud_connector::music::{MusicDetails, MusicError, MusicIdentity},
        mcp::tools::music_details::{handle_music_details_with_service, HifiMusicDetailsTool},
        music_context::{MusicContextService, MusicDetailsReader},
    };
    struct ChangingReader {
        bus: unified_hifi_control::bus::SharedBus,
        aggregator: Arc<ZoneAggregator>,
    }
    impl MusicDetailsReader for ChangingReader {
        fn fetch<'a>(
            &'a self,
            _: &'a std::path::Path,
            _: &'a MusicIdentity,
            token: &'a str,
            _: &'a str,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<MusicDetails, MusicError>> + Send + 'a>,
        > {
            Box::pin(async move {
                let mut zone = self
                    .aggregator
                    .get_zone("roon:changing-context")
                    .await
                    .unwrap();
                zone.now_playing.as_mut().unwrap().title = "B".into();
                self.bus
                    .publish(unified_hifi_control::bus::BusEvent::ZoneDiscovered { zone });
                tokio::time::timeout(std::time::Duration::from_secs(1), async {
                    while self
                        .aggregator
                        .get_now_playing("roon:changing-context")
                        .await
                        .unwrap()
                        .title
                        != "B"
                    {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .unwrap();
                Ok(MusicDetails {
                    version: 1,
                    item_token: token.into(),
                    status: "partial".into(),
                    sections: Default::default(),
                })
            })
        }
    }
    let bus = create_bus();
    let state = build_state_with_bus(bus.clone(), None, None).await;
    let aggregator = state.aggregator.clone();
    let task = tokio::spawn(async move { aggregator.run().await });
    seed_zone(&bus, &state, "roon:changing-context", "Changing").await;
    let mut original = state
        .aggregator
        .get_zone("roon:changing-context")
        .await
        .unwrap();
    original.now_playing = Some(unified_hifi_control::bus::NowPlaying {
        title: "A".into(),
        artist: "Artist".into(),
        album: "Album".into(),
        image_key: None,
        seek_position: None,
        duration: None,
        metadata: None,
        repeat_mode: None,
        shuffle: None,
    });
    let service = MusicContextService::new(
        Arc::new(ChangingReader {
            bus: bus.clone(),
            aggregator: state.aggregator.clone(),
        }),
        1,
        std::time::Duration::from_secs(2),
    );
    for use_http in [false, true] {
        bus.publish(unified_hifi_control::bus::BusEvent::ZoneDiscovered {
            zone: original.clone(),
        });
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while !state
                .aggregator
                .get_now_playing("roon:changing-context")
                .await
                .is_some_and(|item| item.title == "A")
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        if use_http {
            let result = unified_hifi_control::api::music_details::response(
                &service,
                &state.aggregator,
                &unified_hifi_control::config::get_config_dir(),
                "roon:changing-context",
                Ok(axum::extract::Query(
                    serde_json::from_value(json!({"language":"en"})).unwrap(),
                )),
            )
            .await;
            assert_eq!(result.status(), axum::http::StatusCode::CONFLICT);
            let body: Value = serde_json::from_slice(
                &axum::body::to_bytes(result.into_body(), usize::MAX)
                    .await
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(body["code"], "MUSIC_CHANGED");
            assert!(body.get("details").is_none());
        } else {
            let result = serde_json::to_value(
                handle_music_details_with_service(
                    &state,
                    HifiMusicDetailsTool {
                        zone_id: "roon:changing-context".into(),
                        language: "en".into(),
                    },
                    &service,
                )
                .await
                .unwrap(),
            )
            .unwrap();
            assert_eq!(result["isError"], true);
            assert_eq!(
                result["structuredContent"]["refusal"]["code"],
                "MUSIC_CHANGED"
            );
            assert!(result["structuredContent"].get("data").is_none());
        }
    }
    task.abort();
}

// #833: exercise explicit notification subscriptions, including the quiet period that
// distinguishes an unchanged listing from a merely throttled false hint.
struct ResourceStream {
    body: Body,
    pending: String,
}

async fn resource_stream(app: &TestApp) -> ResourceStream {
    // SDK retirement is detected by its keep-alive, not immediately by Body drop.
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let response = app
                .router
                .clone()
                .oneshot(
                    Request::builder()
                        .method(Method::POST)
                        .uri("/mcp")
                        .header(header::ACCEPT, "application/json, text/event-stream")
                        .header(header::CONTENT_TYPE, "application/json")
                        .header("MCP-Protocol-Version", SERVER_PROTOCOL_VERSION)
                        .header("Mcp-Method", "subscriptions/listen")
                        .body(Body::from(json!({"jsonrpc":"2.0","id":834,"method":"subscriptions/listen","params":{
                            "notifications":{"resourcesListChanged":true},
                            "_meta":{"io.modelcontextprotocol/protocolVersion":SERVER_PROTOCOL_VERSION,"io.modelcontextprotocol/clientCapabilities":{}}
                        }}).to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            if response.status() == axum::http::StatusCode::CONFLICT {
                tokio::time::sleep(Duration::from_millis(20)).await;
                continue;
            }
            assert!(
                response.status().is_success(),
                "SSE status {}",
                response.status()
            );
            return ResourceStream {
                body: response.into_body(),
                pending: String::new(),
            };
        }
    })
    .await
    .expect("old SSE transport must be retired before reopening")
}
fn take_resource_hint(pending: &mut String) -> Option<Value> {
    while let Some(end) = pending.find('\n') {
        let line: String = pending.drain(..=end).collect();
        if let Some(data) = line.strip_prefix("data:") {
            if let Ok(value) = serde_json::from_str::<Value>(data.trim()) {
                if value["method"] == "notifications/resources/list_changed" {
                    return Some(value);
                }
            }
        }
    }
    None
}

async fn resource_hint(stream: &mut ResourceStream, wait: Duration) -> Option<Value> {
    use http_body_util::BodyExt;
    tokio::time::timeout(wait, async {
        loop {
            if let Some(value) = take_resource_hint(&mut stream.pending) {
                return value;
            }
            let frame = stream
                .body
                .frame()
                .await
                .expect("notification stream remains open")
                .unwrap();
            if let Ok(data) = frame.into_data() {
                stream.pending.push_str(&String::from_utf8_lossy(&data));
            }
        }
    })
    .await
    .ok()
}

#[test]
fn resource_hint_parser_preserves_duplicates_and_partial_frames() {
    let hint = "data: {\"method\":\"notifications/resources/list_changed\"}\n\n";
    let mut pending = format!("{hint}{hint}data: {{");
    assert!(take_resource_hint(&mut pending).is_some());
    assert!(take_resource_hint(&mut pending).is_some());
    assert!(take_resource_hint(&mut pending).is_none());
    assert_eq!(pending, "data: {");
    pending.push_str("\"method\":\"notifications/resources/list_changed\"}\n");
    assert!(take_resource_hint(&mut pending).is_some());
}
async fn resource_list(app: &TestApp) -> Value {
    let (_, response) = app
        .post(json!({"jsonrpc":"2.0","id":833,"method":"resources/list"}))
        .await;
    response.unwrap()["result"].clone()
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn explicit_resource_subscriptions_track_distinct_list_changes() {
    use unified_hifi_control::bus::BusEvent;
    let _settings = SettingsFixture::with_hqplayer(false);
    let bus = create_bus();
    let state = build_state_with_bus(bus.clone(), None, None).await;
    let aggregator = state.aggregator.clone();
    let running = tokio::spawn(async move { aggregator.run().await });
    seed_zone(&bus, &state, "roon:kitchen", "Kitchen").await;
    let app = TestApp::with_state(state.clone());
    let mut stream_a = resource_stream(&app).await;
    let original = resource_list(&app).await;
    for i in 1..=18 {
        let mut zone = state.aggregator.get_zone("roon:kitchen").await.unwrap();
        zone.last_updated = i;
        zone.state = unified_hifi_control::bus::PlaybackState::Playing;
        bus.publish(BusEvent::ZoneDiscovered { zone });
    }
    // More than one reconciliation interval: timing suppression alone fails.
    assert!(resource_hint(&mut stream_a, Duration::from_millis(1200))
        .await
        .is_none());
    assert_eq!(resource_list(&app).await, original);

    seed_zone(&bus, &state, "roon:study", "Study").await;
    assert!(resource_hint(&mut stream_a, Duration::from_secs(3))
        .await
        .is_some());
    // A distinct listing change gets its own hint without retaining session state.
    seed_zone(&bus, &state, "roon:attic", "Attic").await;
    let hint = resource_hint(&mut stream_a, Duration::from_secs(3))
        .await
        .unwrap();
    assert_eq!(
        hint.pointer("/params/_meta/io.modelcontextprotocol~1subscriptionId"),
        Some(&json!(834))
    );
    let mut stream_b = resource_stream(&app).await;
    let fresh_b = resource_list(&app).await;
    assert_eq!(fresh_b["resources"].as_array().unwrap().len(), 5);
    assert!(resource_hint(&mut stream_b, Duration::from_millis(1100))
        .await
        .is_none());
    assert_eq!(resource_list(&app).await, fresh_b);

    // Provider rename preserves membership but changes advertised metadata.
    let mut renamed = state.aggregator.get_zone("roon:kitchen").await.unwrap();
    renamed.zone_name = "New Kitchen".into();
    bus.publish(BusEvent::ZoneDiscovered { zone: renamed });
    assert!(resource_hint(&mut stream_a, Duration::from_secs(3))
        .await
        .is_some());
    assert!(resource_hint(&mut stream_b, Duration::from_secs(3))
        .await
        .is_some());
    let renamed_list = resource_list(&app).await;
    assert!(renamed_list["resources"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["title"] == "Now playing: New Kitchen"));

    // Policy changes without bus events (bind-mounted settings edits) still reconcile.
    let settings_path = _settings._dir.path().join("app-settings.json");
    let mut settings: Value =
        serde_json::from_slice(&std::fs::read(&settings_path).unwrap()).unwrap();
    settings["hidden_zones"] = json!(["roon:study"]);
    settings["adapters"]["hqplayer"] = json!(true);
    std::fs::write(&settings_path, serde_json::to_vec(&settings).unwrap()).unwrap();
    assert!(resource_hint(&mut stream_a, Duration::from_secs(3))
        .await
        .is_some());
    let policy_list = resource_list(&app).await;
    assert!(!policy_list["resources"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["uri"] == "hifi://zones/roon:study"));
    assert!(policy_list["resources"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["uri"] == "hifi://hqplayer/status"));

    bus.publish(BusEvent::ZoneRemoved {
        zone_id: unified_hifi_control::bus::PrefixedZoneId::roon("attic"),
    });
    assert!(resource_hint(&mut stream_a, Duration::from_secs(3))
        .await
        .is_some());
    assert_eq!(
        resource_list(&app).await["resources"]
            .as_array()
            .unwrap()
            .len(),
        5
    );
    // A new subscription owns a new baseline. Stateless reads always return
    // the current set after disconnect.
    drop(stream_a);
    assert_eq!(
        resource_list(&app).await["resources"]
            .as_array()
            .unwrap()
            .len(),
        5
    );
    settings["hidden_zones"] = json!([]);
    std::fs::write(&settings_path, serde_json::to_vec(&settings).unwrap()).unwrap();
    let mut reopened = resource_stream(&app).await;
    // No replay is promised: returning clients fetch the complete current set.
    assert_eq!(
        resource_list(&app).await["resources"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
    settings["adapters"]["hqplayer"] = json!(false);
    std::fs::write(&settings_path, serde_json::to_vec(&settings).unwrap()).unwrap();
    assert!(resource_hint(&mut reopened, Duration::from_secs(3))
        .await
        .is_some());
    let recovered = resource_list(&app).await;
    assert_eq!(recovered["resources"].as_array().unwrap().len(), 4);
    state.shutdown.cancel();
    bus.publish(BusEvent::ShuttingDown { reason: None });
    running.await.unwrap();
}

// Shared controller contract: a browse-only client can discover supported
// collections, follow opaque locations, and play the collection (not track 1).
// Provider fixtures retain their native wire shape; only client assertions are shared.
async fn contract_browse(
    app: &TestApp,
    zone: &str,
    location: Option<&str>,
    limit: u32,
    offset: u32,
) -> Value {
    let result = app
        .call_tool(
            "hifi_collections",
            json!({
                "zone_id":zone,"action":"browse","location":location,"limit":limit,"offset":offset
            }),
        )
        .await;
    assert_eq!(
        result["structuredContent"]["outcome"], "ok",
        "{zone}: {result}"
    );
    serde_json::from_str(&result_text(&result)).expect("collection page")
}

async fn contract_root(app: &TestApp, zone: &str) -> Vec<Value> {
    let mut rows = Vec::new();
    let mut offset = 0;
    loop {
        let page = contract_browse(app, zone, None, 1, offset).await;
        assert!(
            page["items"].as_array().unwrap().len() <= 1,
            "page limit: {page}"
        );
        rows.extend(page["items"].as_array().unwrap().iter().cloned());
        match page["next_offset"].as_u64() {
            Some(next) => {
                assert!(
                    next > offset as u64 && next < 100,
                    "pagination must advance: {page}"
                );
                offset = next as u32;
            }
            None => break,
        }
    }
    rows
}

fn contract_location<'a>(rows: &'a [Value], title: &str) -> &'a str {
    let row = rows
        .iter()
        .find(|row| row["title"] == title)
        .unwrap_or_else(|| {
            panic!("supported collection {title} is unreachable from browse root: {rows:?}")
        });
    let location = row["location"]
        .as_str()
        .expect("navigable collection requires location");
    assert!(location.starts_with("loc_"));
    location
}

async fn contract_playlist(
    app: &TestApp,
    zone: &str,
    root: &[Value],
    title: &str,
    browsable: bool,
) -> Value {
    let page = contract_browse(app, zone, Some(contract_location(root, "Playlists")), 12, 0).await;
    let row = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["title"] == title)
        .expect("saved playlist");
    let token = row["ref"]
        .as_str()
        .expect("saved playlist must expose whole-collection playback ref");
    assert!(token.starts_with("ref_"));
    if browsable {
        let location = row["location"]
            .as_str()
            .expect("playable collection must retain Open");
        assert_ne!(location, token);
        let tracks = contract_browse(app, zone, Some(location), 12, 0).await;
        assert!(tracks["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|track| track["title"] == "First Track"));
    }
    let played = app
        .call_tool(
            "hifi_play_ref",
            json!({"zone_id":zone,"ref":token,"action":"play"}),
        )
        .await;
    assert_eq!(
        played["structuredContent"]["outcome"], "accepted",
        "{played}"
    );
    played
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn shared_collection_contract_lms() {
    let h = LmsHarness::start().await;
    h.mock.set_library_playlists(vec![(77, "Evening")]).await;
    h.mock
        .set_playlist_tracks(
            77,
            vec![
                (42, "First Track", Some("Artist")),
                (43, "Second Track", Some("Artist")),
            ],
        )
        .await;
    h.mock
        .set_favorites(vec![("Favorite", "https://example.test/favorite")])
        .await;
    let zone = h.zone_id();
    let root = contract_root(&h.app, &zone).await;
    contract_playlist(&h.app, &zone, &root, "Evening", true).await;
    assert!(h
        .mock
        .write_commands(LmsHarness::PLAYER_ID)
        .await
        .contains(&vec![
            "playlistcontrol".into(),
            "cmd:load".into(),
            "playlist_id:77".into()
        ]));
    let favorites = contract_browse(
        &h.app,
        &zone,
        Some(contract_location(&root, "Favorites")),
        12,
        0,
    )
    .await;
    assert!(favorites["items"][0]["ref"].as_str().is_some());
    let radio = contract_browse(
        &h.app,
        &zone,
        Some(contract_location(&root, "Radio")),
        12,
        0,
    )
    .await;
    assert!(radio["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["title"] == "Local Radio"));
    h.stop().await;
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn shared_collection_contract_musicassistant() {
    let (app, mock, server) = musicassistant_mcp_app().await;
    let zone = "musicassistant:group-child";
    let root = contract_root(&app, zone).await;
    contract_playlist(&app, zone, &root, "Sunday Morning", false).await;
    let favorites = contract_browse(
        &app,
        zone,
        Some(contract_location(&root, "Favorites")),
        12,
        0,
    )
    .await;
    assert_eq!(favorites["items"][0]["title"], "My Favorite Track");
    assert!(favorites["items"][0]["ref"].as_str().is_some());
    let radio = contract_browse(&app, zone, Some(contract_location(&root, "Radio")), 12, 0).await;
    assert_eq!(radio["items"][0]["title"], "My Favorite Station");
    assert!(mock
        .requests
        .lock()
        .unwrap()
        .iter()
        .any(|r| r["command"] == "player_queues/play_media"
            && r["args"]["media"] == "library://playlist/7"));
    server.abort();
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn shared_collection_contract_roon() {
    use mock_servers::roon_core::{playlist_live, FakeItem, FakeLibrary, FakeRoonCore};
    let mut library = FakeLibrary::standard();
    library.root_items = vec![
        FakeItem::list("Playlists").with_children(vec![playlist_live(
            "Evening",
            &[("First Track", "Artist"), ("Second Track", "Artist")],
        )]),
        FakeItem::list("My Live Radio"),
    ];
    let core = FakeRoonCore::start_with(library).await;
    let app = roon_mcp_app(&core).await;
    let zone = "roon:zone_1";
    let root = contract_root(&app, zone).await;
    let played = contract_playlist(&app, zone, &root, "Evening", true).await;
    assert!(
        result_text(&played).contains("Play Playlist"),
        "must target playlist action, not a track: {played}"
    );
    contract_location(&root, "My Live Radio");
    assert!(!root.iter().any(|r| r["title"] == "Favorites"));
    let favorites = app
        .call_tool(
            "hifi_collections",
            json!({"zone_id":zone,"action":"favorites"}),
        )
        .await;
    assert_ne!(favorites["structuredContent"]["outcome"], "ok");
    core.stop().await;
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn shared_collection_contract_unwired_providers_are_explicit() {
    let _settings = SettingsFixture::with_hqplayer(true);
    let app = TestApp::new().await;
    for zone in [
        "spotify:player",
        "applemusic:player",
        "openhome:player",
        "upnp:player",
        "hqplayer:player",
    ] {
        assert!(
            unified_hifi_control::mcp::tools::collections::collections_tabs_for_zone(zone)
                .is_empty(),
            "{zone} must not advertise a working shared browser"
        );
        let result = app
            .call_tool(
                "hifi_collections",
                json!({"zone_id":zone,"action":"browse"}),
            )
            .await;
        assert_ne!(
            result["structuredContent"]["outcome"], "ok",
            "unsupported browsing must not fabricate a successful empty library: {zone}: {result}"
        );
    }
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn roon_queue_transfer_submits_only_valid_pairs_without_claiming_playback() {
    use mock_servers::roon_core::{default_zone, FakeRoonCore};

    let _settings = SettingsFixture::with_hqplayer(true);
    let core = FakeRoonCore::start().await;
    let mut source = default_zone("zone_a", "Front Family Room");
    source["state"] = json!("playing");
    source["now_playing"] = json!({
        "length": 180,
        "one_line": {"line1": "Queue track"},
        "two_line": {"line1": "Queue track", "line2": "Artist"},
        "three_line": {"line1": "Queue track", "line2": "Artist", "line3": "Album"}
    });
    core.set_zones(vec![source, default_zone("zone_b", "hqp")])
        .await;
    let app = roon_mcp_app(&core).await;
    let transfer = json!({
        "action": "transfer", "zone_id": "roon:zone_a", "target_zone_id": "roon:zone_b"
    });
    for (field, value) in [
        ("zone_id", json!("roon:")),
        ("zone_id", json!("zone_a")),
        ("zone_id", json!("musicassistant:a")),
        ("action", json!("copy")),
        ("action", json!("swap")),
        ("target_zone_id", Value::Null),
        ("target_zone_id", json!("roon: ")),
        ("target_zone_id", json!("roon:zone_a")),
        ("target_zone_id", json!("zone_b")),
        ("target_zone_id", json!("hqplayer:hqp")),
        ("target_zone_id", json!("musicassistant:b")),
        ("offset", json!(0)),
        ("limit", json!(1)),
        ("item_id", json!("42")),
        ("position", json!(0)),
        ("queue_ref", json!("ref")),
        ("queue_revision", json!("revision")),
        ("queue_item_id", json!(42)),
        ("queue_item_ids", json!([42])),
        ("placement", json!("end")),
        ("anchor_item_id", json!(42)),
    ] {
        let mut args = transfer.clone();
        args[field] = value;
        let result = app.call_tool("hifi_queue", args).await;
        assert_eq!(
            result["structuredContent"]["outcome"], "invalid",
            "{result}"
        );
        assert_eq!(result["isError"], true, "{result}");
    }

    let mut missing = transfer.clone();
    missing["target_zone_id"] = json!("roon:missing");
    let failed = app.call_tool("hifi_queue", missing).await;
    assert_eq!(failed["structuredContent"]["outcome"], "error", "{failed}");
    assert_eq!(failed["isError"], true);

    let result = app.call_tool("hifi_queue", transfer).await;
    let envelope = &result["structuredContent"];
    assert_eq!(envelope["outcome"], "accepted", "{result}");
    assert_eq!(envelope["operation"], "queue_transfer");
    assert_eq!(envelope["params"]["target_zone_id"], "roon:zone_b");
    assert_eq!(
        envelope["data"],
        json!({"zone_id": "roon:zone_a", "target_zone_id": "roon:zone_b"})
    );

    // A subsequent round trip lets the Core record the asynchronous send.
    let read = app
        .call_tool("hifi_queue", json!({"zone_id": "roon:zone_b"}))
        .await;
    assert_eq!(read["structuredContent"]["outcome"], "ok", "{read}");
    let requests = core
        .requests_named("com.roonlabs.transport:2/transfer_zone")
        .await;
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(
        requests[0].body,
        json!({"from_zone_or_output_id": "zone_a", "to_zone_or_output_id": "zone_b"})
    );
    core.assert_no_unhandled_requests().await;
    core.stop().await;
}

/// #877: a real Roon queue subscription reaches the existing MCP envelope
/// through the library registry. Transfer does not enable standard item edits.
#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn roon_queue_read_routes_through_mcp_and_reports_truthful_capabilities() {
    use mock_servers::roon_core::FakeRoonCore;
    let _settings = SettingsFixture::with_hqplayer(true);
    let core = FakeRoonCore::start().await;
    core.set_queue(
        "zone_fake_1",
        vec![json!({
            "queue_item_id": 42, "length": 180,
            "one_line": {"line1": "Queue track"},
            "two_line": {"line1": "Queue track", "line2": "Artist"},
            "three_line": {"line1": "Queue track", "line2": "Artist", "line3": "Album"},
        })],
    )
    .await;
    let app = roon_mcp_app(&core).await;
    let result = app
        .call_tool(
            "hifi_queue",
            json!({"zone_id": "roon:zone_fake_1", "action": "read"}),
        )
        .await;
    let envelope = &result["structuredContent"];
    assert_eq!(envelope["outcome"], "ok", "{result}");
    assert_eq!(envelope["operation"], "queue_read");
    assert_eq!(envelope["data"]["items"][0]["title"], "Queue track");
    assert_eq!(envelope["data"]["truncated"], false);
    assert!(!envelope["data"].to_string().contains("queue_item_id"));
    let payload = capability_payload(&app.call_tool("hifi_capabilities", json!({})).await);
    let caps = capabilities_of(&payload, "roon");
    assert_eq!(support_of(&caps["queue_read"]), SUPPORTED);
    assert_eq!(support_of(&caps["queue_transfer"]), SUPPORTED);
    assert_eq!(support_of(&caps["queue_jump"]), NOT_IMPLEMENTED);
    for action in ["jump", "reorder", "remove", "clear"] {
        let result = app
            .call_tool(
                "hifi_queue",
                json!({"zone_id": "roon:zone_fake_1", "action": action, "item_id": "42"}),
            )
            .await;
        assert_eq!(result["isError"], true, "{action}: {result}");
    }
    core.assert_no_unhandled_requests().await;
}
