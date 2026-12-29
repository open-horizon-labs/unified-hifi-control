//! The tool registry: which tools exist, and which are advertised.
//!
//! Each family module below holds its tools' `#[mcp_tool]` definitions *and*
//! their handlers, so a tool's advertised contract (name, description, input
//! schema) sits next to the behavior that has to match it.
//!
//! # Adding a tool
//!
//! 1. Define it, with its handler, in the family module it belongs to (or a new
//!    one).
//! 2. **Append** it to the [`tool_box!`] list below.
//! 3. Add a dispatch arm in [`crate::mcp::handler`].
//! 4. Regenerate `tests/fixtures/mcp_tools.json` deliberately, and add the
//!    tool's parameters to `EXPECTED_TOOL_PARAMS` and any new returned fields to
//!    `FIELD_ROLES`, both in `tests/mcp_contract.rs`.
//!
//! Append rather than insert: `tools/list` order follows this list, and the
//! fixture pins it. Appending leaves the existing entries untouched, so the diff
//! reads as additive. Inserting mid-list shifts everything below it.

pub mod admin;
pub mod apple_music;
pub mod capabilities;
pub mod collections;
pub mod devices;
pub mod groups;
pub mod hqp_outputs;
pub mod hqplayer;
pub mod library;
pub mod listening_history;
pub mod music_details;
pub mod queue;
pub mod roon_connection;
pub mod spotify;
pub mod status;
pub mod transport;
pub mod zone_metadata;
pub mod zones;

use rust_mcp_sdk::schema::Tool;
use rust_mcp_sdk::tool_box;

pub use crate::music_actions::{
    domains::{
        HifiAlbumTool, HifiArtistTool, HifiFavoritesTool, HifiLibraryTool, HifiListenLaterTool,
        HifiProfilesTool,
    },
    playlist::HifiPlaylistTool,
};
pub use admin::HifiAdminTool;
pub use apple_music::HifiAppleMusicTool;
pub use capabilities::HifiCapabilitiesTool;
pub use collections::HifiCollectionsTool;
pub use devices::HifiDevicesTool;
pub use groups::HifiZoneGroupTool;
pub use hqp_outputs::{HifiHqplayerOutputControlTool, HifiHqplayerOutputsTool};
pub use hqplayer::{
    HifiHqplayerLoadProfileTool, HifiHqplayerProfilesTool, HifiHqplayerSetPipelineTool,
    HifiHqplayerStatusTool,
};
pub use library::{HifiPlayRefTool, HifiPlayTool, HifiSearchTool};
pub use listening_history::HifiListeningHistoryTool;
pub use music_details::HifiMusicDetailsTool;
pub use queue::HifiQueueTool;
pub use roon_connection::HifiRoonConnectionTool;
pub use spotify::HifiSpotifyTool;
pub use status::HifiStatusTool;
pub use transport::HifiControlTool;
pub use zone_metadata::HifiZoneMetadataTool;
pub use zones::{HifiNowPlayingTool, HifiZonesTool};

// Generate the toolbox enum with all tools.
//
// This also generates `HifiTools::tools()` and
// `TryFrom<CallToolRequestParams>`, which together produce the exact
// `tools/list` bytes (via the `JsonSchema` derive) and parse incoming calls.
// Do not hand-roll either: `tests/fixtures/mcp_tools.json` pins the output.
tool_box!(
    HifiTools,
    [
        HifiZonesTool,
        HifiNowPlayingTool,
        HifiControlTool,
        HifiSearchTool,
        HifiPlayTool,
        HifiStatusTool,
        HifiHqplayerStatusTool,
        HifiHqplayerProfilesTool,
        HifiHqplayerLoadProfileTool,
        HifiHqplayerSetPipelineTool,
        // Appended by #398. Appending is the whole rule: the ten above keep
        // their positions, so `tools/list` reads as an additive diff.
        HifiCapabilitiesTool,
        // Appended by #396 (opaque content refs): the one consumer of
        // hifi_search's new `ref` field.
        HifiPlayRefTool,
        HifiQueueTool,
        HifiSpotifyTool,
        HifiAppleMusicTool,
        HifiCollectionsTool,
        HifiZoneGroupTool,
        // Appended for the HQPlayer output-routing (NAA managed relay) contract: read the
        // committed document / one operation, and mutate it. Both call the same shared command
        // service the HTTP `/hqplayer/outputs*` surface calls.
        HifiHqplayerOutputsTool,
        HifiHqplayerOutputControlTool,
        HifiMusicDetailsTool,
        // Appended by #774 (alpha): playback devices linked to zones.
        HifiDevicesTool,
        HifiListeningHistoryTool,
        HifiAlbumTool,
        HifiArtistTool,
        HifiLibraryTool,
        HifiFavoritesTool,
        HifiListenLaterTool,
        HifiPlaylistTool,
        HifiProfilesTool,
        HifiZoneMetadataTool,
        HifiRoonConnectionTool,
        HifiAdminTool,
    ]
);

/// Every tool name, as a `'static` string.
///
/// `HifiTools::tools()` yields owned `String`s, but the envelope's `tool` field is
/// `&'static str` — so a call that fails *before* dispatch (see
/// [`crate::mcp::handler`]) needs this to name the tool it was aimed at.
///
/// A hand-written match rather than a derived list because there is nothing to
/// derive it from at compile time; [`tests::static_names_match_the_advertised_tools`]
/// checks it against `list_tools(true)`, so it cannot drift.
pub fn static_name(name: &str) -> Option<&'static str> {
    Some(match name {
        "hifi_zones" => "hifi_zones",
        "hifi_now_playing" => "hifi_now_playing",
        "hifi_music_details" => "hifi_music_details",
        "hifi_control" => "hifi_control",
        "hifi_search" => "hifi_search",
        "hifi_play" => "hifi_play",
        "hifi_status" => "hifi_status",
        "hifi_hqplayer_status" => "hifi_hqplayer_status",
        "hifi_hqplayer_profiles" => "hifi_hqplayer_profiles",
        "hifi_hqplayer_load_profile" => "hifi_hqplayer_load_profile",
        "hifi_hqplayer_set_pipeline" => "hifi_hqplayer_set_pipeline",
        "hifi_capabilities" => "hifi_capabilities",
        "hifi_play_ref" => "hifi_play_ref",
        "hifi_queue" => "hifi_queue",
        "hifi_spotify" => "hifi_spotify",
        "hifi_apple_music" => "hifi_apple_music",
        "hifi_devices" => "hifi_devices",
        "hifi_listening_history" => "hifi_listening_history",
        "hifi_album" => "hifi_album",
        "hifi_artist" => "hifi_artist",
        "hifi_library" => "hifi_library",
        "hifi_favorites" => "hifi_favorites",
        "hifi_listen_later" => "hifi_listen_later",
        "hifi_playlist" => "hifi_playlist",
        "hifi_profiles" => "hifi_profiles",
        zone_metadata::TOOL_NAME => zone_metadata::TOOL_NAME,
        roon_connection::TOOL_NAME => roon_connection::TOOL_NAME,
        admin::TOOL_NAME => admin::TOOL_NAME,
        "hifi_collections" => "hifi_collections",
        "hifi_zone_group" => "hifi_zone_group",
        "hifi_hqplayer_outputs" => "hifi_hqplayer_outputs",
        "hifi_hqplayer_output_control" => "hifi_hqplayer_output_control",
        _ => return None,
    })
}

/// The input parameters each tool declares, as `'static` strings.
///
/// Needed for the same reason as [`static_name`]: an envelope refusal names the
/// offending parameter as `&'static str`, and a pre-dispatch failure has no typed
/// arguments to read one from.
///
/// [`tests::declared_params_match_the_advertised_input_schemas`] checks this
/// against the `inputSchema` properties in `tools/list`, so it cannot drift from
/// what is advertised.
pub fn declared_params(tool: &str) -> &'static [&'static str] {
    match tool {
        "hifi_zones" | "hifi_status" => &[],
        "hifi_hqplayer_status" | "hifi_hqplayer_profiles" => &["zone_id"],
        "hifi_now_playing" => &["zone_id", "extended"],
        zone_metadata::TOOL_NAME => &["zone_id", "action", "metadata"],
        roon_connection::TOOL_NAME => &["action", "session_id"],
        admin::TOOL_NAME => &["action", "setting", "enabled", "confirm", "profile_id"],
        "hifi_music_details" => &["zone_id", "language"],
        "hifi_album" => &[
            "zone_id",
            "action",
            "ref",
            "profile_id",
            "title",
            "artist",
            "service",
            "language",
            "include_hidden",
        ],
        "hifi_artist" => &["zone_id", "action", "ref", "profile_id"],
        "hifi_library" => &[
            "zone_id",
            "action",
            "ref",
            "profile_id",
            "terms",
            "title",
            "album",
            "album_artist",
            "filters",
            "sort",
            "offset",
            "limit",
        ],
        "hifi_favorites" => &["zone_id", "action", "ref", "profile_id", "offset", "limit"],
        "hifi_listen_later" => &[
            "zone_id",
            "action",
            "ref",
            "profile_id",
            "offset",
            "limit",
            "language",
            "filter",
        ],
        "hifi_profiles" => &["zone_id"],
        "hifi_playlist" => &[
            "zone_id",
            "action",
            "profile_id",
            "playlist_ref",
            "kind",
            "offset",
            "limit",
            "titles",
            "max_tracks",
            "name",
            "track_refs",
            "album_refs",
            "count",
            "items",
            "placement",
            "relative",
            "focus",
            "change",
        ],
        "hifi_listening_history" => &[
            "zone_id",
            "provider",
            "start_date",
            "end_date",
            "start_time",
            "end_time",
            "weekdays",
            "timezone",
            "genre",
            "album",
            "artist",
            "recording",
            "group_by",
            "limit",
        ],
        "hifi_capabilities" => &["zone_id"],
        "hifi_control" => &[
            "zone_id", "action", "value", "seconds", "minutes", "mode", "enabled",
        ],
        "hifi_devices" => &[
            "action",
            "device_id",
            "zone_id",
            "source_id",
            "command",
            "value",
            "input",
            "muted",
            "ceiling",
            "enabled",
            "sections",
        ],
        "hifi_search" => &["query", "zone_id", "source", "profile_id", "mode"],
        "hifi_play" => &["query", "zone_id", "source", "action"],
        "hifi_play_ref" => &[
            "ref",
            "zone_id",
            "action",
            "profile_id",
            "kind",
            "album_ref",
        ],
        "hifi_queue" => &[
            "zone_id",
            "action",
            "item_id",
            "position",
            "target_zone_id",
            "offset",
            "limit",
            "queue_ref",
            "queue_revision",
            "queue_item_id",
            "queue_item_ids",
            "placement",
            "anchor_item_id",
        ],
        "hifi_collections" => &[
            "zone_id",
            "action",
            "path",
            "location",
            "media_type",
            "service",
            "section",
            "item_ref",
            "profile_id",
            "limit",
            "offset",
        ],
        "hifi_zone_group" => &[
            "action",
            "zone_id",
            "leader_zone_id",
            "member_zone_ids",
            "confirm",
        ],
        "hifi_spotify" => &[
            "action",
            "playlist_id",
            "category_id",
            "name",
            "description",
            "uri",
            "track_id",
            "public",
            "limit",
        ],
        "hifi_apple_music" => &[
            "action",
            "id",
            "query",
            "uri",
            "zone_id",
            "name",
            "description",
            "confirm",
            "idempotency_key",
            "limit",
            "offset",
            "items",
            "precondition",
            "signal",
            "rating",
            "reason",
            "source",
        ],
        "hifi_hqplayer_load_profile" => &["profile", "zone_id"],
        "hifi_hqplayer_set_pipeline" => &["setting", "value", "zone_id"],
        "hifi_hqplayer_outputs" => &["zone_id", "operation_id"],
        "hifi_hqplayer_output_control" => &[
            "zone_id",
            "action",
            "correlation_id",
            "expected_source_epoch",
            "expected_output_revision",
            "route_id",
            "name",
            "host",
            "port",
            "device_id",
            "routes_json",
            "preview_id",
            "enabled",
            "bind",
            "hqp_allow",
            "discovery_interface",
            "discovery_port",
            "adapter_name",
        ],
        _ => &[],
    }
}

/// Which declared parameter a deserializer message is about, if it can be told.
///
/// `serde`'s messages are prose (`"missing field \`zone_id\`"`), so this looks for
/// a declared parameter name in the text rather than parsing a field path the SDK
/// does not provide. `None` when nothing matches — reported as such rather than
/// guessed, because naming the wrong parameter sends a client to fix the wrong
/// thing.
pub fn static_param(tool: &str, message: &str) -> Option<&'static str> {
    declared_params(tool)
        .iter()
        .copied()
        .find(|param| message.contains(param))
}

/// The tools to advertise in `tools/list`.
///
/// HQPlayer tools are hidden when the adapter is disabled, because AGENTS.md
/// requires that every advertised tool work as documented — advertising the
/// HQPlayer surface with no HQPlayer behind it fails that.
///
/// Takes the flag rather than reading settings itself so the filter is testable
/// without touching the filesystem; the caller
/// ([`crate::mcp::handler::HifiMcpHandler::handle_list_tools_request`]) supplies
/// it from `load_app_settings()`.
pub fn list_tools(hqplayer_enabled: bool) -> Vec<Tool> {
    let mut tools = HifiTools::tools();
    if !hqplayer_enabled {
        tools.retain(|t| !t.name.starts_with("hifi_hqplayer"));
    }
    tools
}

#[cfg(test)]
mod tests {
    use super::*;

    /// HQPlayer settings must not affect access to other tools.
    #[test]
    fn hides_only_the_hqplayer_tools_when_disabled() {
        let enabled: Vec<String> = list_tools(true).into_iter().map(|t| t.name).collect();
        let disabled: Vec<String> = list_tools(false).into_iter().map(|t| t.name).collect();

        assert!(disabled.iter().any(|n| n == "hifi_listening_history"));
        assert!(enabled.iter().any(|n| n == "hifi_hqplayer_status"));

        // Relative order of the surviving tools is preserved.
        let surviving: Vec<&String> = enabled
            .iter()
            .filter(|n| !n.starts_with("hifi_hqplayer"))
            .collect();
        assert_eq!(surviving, disabled.iter().collect::<Vec<_>>());
    }

    /// [`static_name`] must recognise exactly the advertised tools — no more, no
    /// fewer. A tool added to `tool_box!` and forgotten here would silently lose
    /// its envelope on argument-parse failures.
    #[test]
    fn static_names_match_the_advertised_tools() {
        for tool in list_tools(true) {
            assert_eq!(
                static_name(&tool.name),
                Some(tool.name.as_str()),
                "static_name does not recognise the advertised tool {:?}; add it, or a \
                 malformed call to it loses its envelope",
                tool.name
            );
        }
        assert_eq!(static_name("hifi_frobnicate"), None);
        assert_eq!(static_name(""), None);
    }

    /// [`declared_params`] must match the `inputSchema` properties every tool
    /// advertises. Derived from `list_tools`, not restated, so a renamed parameter
    /// fails here instead of producing a refusal that blames a field the client
    /// cannot set.
    #[test]
    fn declared_params_match_the_advertised_input_schemas() {
        for tool in list_tools(true) {
            let schema = serde_json::to_value(&tool.input_schema).expect("serialize input schema");
            let advertised: std::collections::BTreeSet<String> = schema
                .get("properties")
                .and_then(serde_json::Value::as_object)
                .map(|props| props.keys().cloned().collect())
                .unwrap_or_default();
            let declared: std::collections::BTreeSet<String> = declared_params(&tool.name)
                .iter()
                .map(|p| (*p).to_string())
                .collect();
            assert_eq!(
                declared, advertised,
                "declared_params({:?}) disagrees with the advertised inputSchema",
                tool.name
            );
        }
    }

    /// The parameter is identified when the message names it, and reported as
    /// unidentified rather than guessed when it does not.
    #[test]
    fn static_param_identifies_only_what_the_message_names() {
        assert_eq!(
            static_param("hifi_control", "missing field `zone_id`"),
            Some("zone_id")
        );
        assert_eq!(
            static_param("hifi_hqplayer_set_pipeline", "missing field `setting`"),
            Some("setting")
        );
        // Nothing declared by this tool appears in the message.
        assert_eq!(
            static_param("hifi_control", "invalid type: expected a map"),
            None
        );
        // A parameter another tool declares must not be borrowed.
        assert_eq!(
            static_param("hifi_now_playing", "missing field `query`"),
            None
        );
    }
}
