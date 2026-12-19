//! Dioxus fullstack application entry point.
//!
//! This module provides the main App component that serves as the root
//! of the Dioxus application with client-side hydration.

// The standalone phone shares request and settings types, not the browser UI or its assets.
pub mod api;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod base_path;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod cloud_connection;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod components;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod controller_auth;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod embedded_assets;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod pages;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod settings_context;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod sse;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub mod theme;

#[cfg(not(any(target_os = "ios", target_os = "android")))]
use self::{
    components::BootstrapPrompt,
    pages::{
        Devices, HqPlayer, Knobs, LibraryHome, LibraryLocation, LibrarySource, LibraryView, Lms,
        Settings, Spotify, Zones,
    },
    settings_context::use_settings_provider,
    sse::use_sse_provider,
    theme::use_theme_provider,
};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
use dioxus::prelude::*;

/// Secure origin required by the browser's Web Serial firmware flasher.
pub const KNOB_FLASHER_URL: &str = "https://firmware.hiphi.audio/";

/// MCP connection details injected by the server during SSR.
#[derive(Clone, Debug, PartialEq)]
pub struct McpEndpoint {
    pub url: String,
}

impl McpEndpoint {
    pub fn new(host: &str, port: u16) -> Self {
        let host = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.to_string()
        };

        Self {
            url: format!("http://{host}:{port}/mcp"),
        }
    }

    pub fn agent_config(&self) -> String {
        serde_json::to_string_pretty(&serde_json::json!({
            "mcpServers": {
                "unified-hifi-control": {
                    "type": "http",
                    "url": self.url,
                }
            }
        }))
        .unwrap_or_default()
    }

    #[cfg(target_arch = "wasm32")]
    fn from_document() -> Option<Self> {
        const META_SELECTOR: &str = "meta[name=\"uhc-mcp-endpoint\"]";

        let document = web_sys::window()?.document()?;
        let element = document.query_selector(META_SELECTOR).ok()??;
        let url = element.get_attribute("content")?;
        Some(Self { url })
    }
}

impl Default for McpEndpoint {
    fn default() -> Self {
        Self::new("your-bridge-host", 8088)
    }
}

/// Root app component with routing
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[component]
pub fn App() -> Element {
    // SSR injects a reachable LAN endpoint. During hydration, read the same
    // value from the rendered document so client and server markup agree.
    #[cfg(target_arch = "wasm32")]
    let mcp_endpoint = try_consume_context::<McpEndpoint>()
        .or_else(McpEndpoint::from_document)
        .unwrap_or_default();
    #[cfg(not(target_arch = "wasm32"))]
    let mcp_endpoint = try_consume_context::<McpEndpoint>().unwrap_or_default();
    use_context_provider(|| mcp_endpoint.clone());

    // HA Ingress (#581): when the document was served behind a subpath
    // proxy (the server injected a uhc-base-path meta tag), the router must
    // treat that prefix as its base path -- Link hrefs, pushes, and route
    // parsing all include it. Provided before Router mounts so it shadows
    // the default (prefixless) WebHistory the web launch installs at the
    // root. Direct mode has no meta tag and keeps the default history.
    #[cfg(all(target_arch = "wasm32", feature = "web"))]
    use_hook(|| {
        let base = base_path::base_path();
        if !base.is_empty() {
            provide_context::<std::rc::Rc<dyn dioxus::history::History>>(std::rc::Rc::new(
                dioxus::web::WebHistory::new(Some(base), true),
            ));
        }
    });

    // Initialize SSE context at app root (single EventSource for all pages)
    use_sse_provider();
    cloud_connection::use_cloud_connection_provider();

    // Initialize theme context at app root (handles localStorage + DOM class)
    use_theme_provider();

    // Initialize navigation visibility from the persisted server snapshot. The
    // same snapshot is emitted below so WASM hydrates the exact tab set that
    // SSR rendered, before its asynchronous settings refresh begins.
    let navigation_visibility = use_settings_provider();
    let navigation_visibility_json =
        serde_json::to_string(&navigation_visibility).unwrap_or_else(|_| "{}".to_string());
    let settings_bootstrap_json = settings_context::settings_bootstrap_json();

    rsx! {
        document::Meta {
            name: "uhc-mcp-endpoint",
            content: "{mcp_endpoint.url}"
        }
        document::Meta {
            name: "uhc-navigation-visibility",
            content: "{navigation_visibility_json}"
        }
        document::Meta {
            name: "uhc-settings-bootstrap",
            content: "{settings_bootstrap_json}"
        }
        Router::<Route> {}
        // Mounted once at the app root so any page's owner-gated fetch can
        // open it via `crate::app::controller_auth::open_bootstrap_prompt`
        // without threading state through every route (#570).
        BootstrapPrompt {}
    }
}

/// One nonempty, decoded Library URL component. Dioxus escapes it on display.
/// A real parse error also lets Routable report malformed paths rather than
/// constructing a route error from String's uninhabited `Infallible`.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[derive(Clone, Debug, PartialEq)]
pub struct LibrarySegment(pub String);

#[cfg(not(any(target_os = "ios", target_os = "android")))]
impl std::str::FromStr for LibrarySegment {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value.is_empty() {
            return Err("empty library path segment");
        }
        Ok(Self(value.into()))
    }
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
impl std::fmt::Display for LibrarySegment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Application routes.
///
/// Library is the home page (#550). Source, view, and durable collection
/// location use one readable path grammar for every provider. The armed
/// playback zone is client preference, not content identity, so it never
/// appears in these URLs.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[derive(Clone, Routable, Debug, PartialEq)]
pub enum Route {
    #[route("/")]
    LibraryHome {},
    #[route("/library/:source")]
    LibrarySource { source: LibrarySegment },
    #[route("/library/:source/:view")]
    LibraryView {
        source: LibrarySegment,
        view: LibrarySegment,
    },
    #[route("/library/:source/:view/:location")]
    LibraryLocation {
        source: LibrarySegment,
        view: LibrarySegment,
        location: LibrarySegment,
    },
    // #560: was `/zones`, which collides with the JSON protocol route
    // `GET /zones` (knobs::knob_zones_handler, registered in main.rs) --
    // that API route wins the axum route table, so the SPA page was
    // unreachable (the URL just served raw JSON). Moved to a path the API
    // doesn't own; the API route itself is untouched.
    #[route("/ui/zones")]
    Zones {},
    #[route("/hqplayer")]
    HqPlayer {},
    #[route("/lms")]
    Lms {},
    #[route("/spotify")]
    Spotify {},
    // `GET /devices` is the (frozen) JSON API and would shadow the page, so like
    // /ui/zones (#560) the page lives under /ui.
    #[route("/ui/devices")]
    Devices {},
    #[route("/knobs")]
    Knobs {},
    #[route("/settings")]
    Settings {},
}

#[cfg(test)]
mod tests {
    use super::{McpEndpoint, Route};

    #[test]
    fn library_routes_are_canonical_and_provider_neutral() {
        assert_eq!(Route::LibraryHome {}.to_string(), "/");
        for path in [
            "/library/roon",
            "/library/lms/playlists",
            "/library/musicassistant/browse/loc_4fNE3TqO1n0Yzg",
        ] {
            assert_eq!(path.parse::<Route>().unwrap().to_string(), path);
        }
        assert!("/library/roon//loc_123".parse::<Route>().is_err());
    }

    #[test]
    fn mcp_endpoint_uses_reachable_ipv4_address_in_agent_config() {
        let endpoint = McpEndpoint::new("192.168.1.24", 8088);

        assert_eq!(endpoint.url, "http://192.168.1.24:8088/mcp");
        assert_eq!(
            endpoint.agent_config(),
            r#"{
  "mcpServers": {
    "unified-hifi-control": {
      "type": "http",
      "url": "http://192.168.1.24:8088/mcp"
    }
  }
}"#
        );
    }

    #[test]
    fn mcp_endpoint_brackets_ipv6_addresses() {
        let endpoint = McpEndpoint::new("fd00::24", 9000);

        assert_eq!(endpoint.url, "http://[fd00::24]:9000/mcp");
    }
}
