//! Public music vocabulary. The second name of each pair stays inside UHC.
use super::{
    discovery::{self, LibraryFilters},
    native, playlist, ready, FAMILIES,
};
use crate::api::AppState;
use rust_mcp_sdk::{
    macros::{mcp_tool, JsonSchema},
    schema::{schema_utils::CallToolError, CallToolResult},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

type Routes = &'static [(&'static str, &'static str)];
const ALBUM: Routes = &[
    ("details", "album_details"),
    ("versions", "album_versions"),
    ("tracks", "album_tracks"),
    ("track_times", "album_track_times"),
    ("credits", "album_credits"),
    ("review", "album_review"),
    ("description", "album_description"),
    ("find", "find_album"),
];
const ARTIST: Routes = &[
    ("details", "artist_details"),
    ("appearances", "artist_appearances"),
];
const LIBRARY: Routes = &[
    ("status", "library_status"),
    ("add", "add_to_library"),
    ("albums", "library_albums"),
    ("tracks", "library_tracks"),
    ("tags", "library_tags"),
    ("genres", "library_genres"),
];
const FAVORITES: Routes = &[
    ("albums", "favorite_albums"),
    ("status", "marks"),
    ("add", "set_favorite"),
    ("remove", "set_favorite"),
];
const LATER: Routes = &[
    ("list", "listen_later"),
    ("status", "listen_later_state"),
    ("add", "set_listen_later"),
    ("played", "set_listen_later"),
    ("remove", "set_listen_later"),
];
const EXTENSIONS: &[(&str, Routes)] = &[
    ("hifi_album", ALBUM),
    ("hifi_artist", ARTIST),
    ("hifi_library", LIBRARY),
    ("hifi_favorites", FAVORITES),
    ("hifi_listen_later", LATER),
    ("hifi_profiles", &[("list", "profiles")]),
    ("hifi_playlist", playlist::ACTIONS),
    (
        "hifi_search",
        &[
            ("catalog", "catalog_search"),
            ("streaming", "streaming_search"),
        ],
    ),
    (
        "hifi_collections",
        &[
            ("streaming_services", "streaming_services"),
            ("streaming_browse", "streaming_browse"),
            ("streaming_album", "streaming_album"),
            ("streaming_playlist", "streaming_playlist"),
            ("streaming_artist_albums", "streaming_artist_albums"),
            (
                "streaming_search_artist_albums",
                "streaming_search_artist_albums",
            ),
        ],
    ),
    ("hifi_now_playing", &[("extended", "now_playing")]),
    (
        "hifi_queue",
        &[
            ("read", "queue_read"),
            ("jump", "queue_jump"),
            ("remove", "queue_remove"),
            ("reorder", "queue_reorder"),
            ("clear", "queue_clear"),
            ("transfer", "queue_transfer"),
            ("copy", "queue_copy"),
            ("swap", "queue_swap"),
        ],
    ),
    (
        "hifi_control",
        &[
            ("status", "zone_status"),
            ("play", "play"),
            ("pause", "pause"),
            ("playpause", "play_pause"),
            ("stop", "stop"),
            ("previous", "previous"),
            ("next", "next"),
            ("seek", "seek"),
            ("repeat_off", "set_repeat"),
            ("repeat_context", "set_repeat"),
            ("repeat_track", "set_repeat"),
            ("shuffle_on", "set_shuffle"),
            ("shuffle_off", "set_shuffle"),
            ("set_repeat", "set_repeat"),
            ("set_shuffle", "set_shuffle"),
            ("set_auto_radio", "set_auto_radio"),
            ("sleep_timer", "sleep_timer"),
            ("set_sleep_timer", "set_sleep_timer"),
            ("crossfade", "crossfade"),
            ("set_crossfade", "set_crossfade"),
        ],
    ),
    (
        "hifi_play_ref",
        &[
            ("play", "play_media"),
            ("queue", "play_media"),
            ("next", "play_media"),
            ("shuffle", "play_media"),
            ("radio", "play_media"),
        ],
    ),
];
pub type MusicActions = BTreeMap<&'static str, Vec<&'static str>>;

// A playback-only lease covers a timer, not persistent crossfade preferences.
pub(super) fn temporary_write(tool: &str, op: &str) -> bool {
    matches!(tool, "hifi_control" | "hifi_play_ref") && op != "set_crossfade"
}

fn actions(writes: bool, temporary: bool) -> MusicActions {
    let mut map = MusicActions::new();
    for &(tool, routes) in EXTENSIONS {
        for &(name, op) in routes {
            let extension =
                tool == "hifi_control" && !matches!(op, "set_sleep_timer" | "set_crossfade");
            let writable = writes || extension || (temporary && temporary_write(tool, op));
            if FAMILIES
                .iter()
                .any(|f| f.read.contains(&op) || writable && f.write.contains(&op))
            {
                map.entry(tool).or_default().push(name);
            }
        }
    }
    map
}
pub(crate) async fn extensions(
    state: &AppState,
    zone: &str,
) -> (MusicActions, Option<&'static discovery::LibraryOptions>) {
    if !zone.starts_with("lms:") {
        return ready(state, zone)
            .await
            .map(|access| {
                (
                    actions(access.writes, access.temporary),
                    discovery::options(crate::mcp::routing::ZoneTarget::Roon),
                )
            })
            .unwrap_or_default();
    }

    // These facilities belong to the shared Lyrion server. A disabled plugin
    // or a slow server must not hide the player's independent transport.
    let params = json!({"zone_id": zone});
    let probe = |operation| {
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            state
                .adapter_registry
                .library_content("lms", operation, &params),
        )
    };
    let (favorites, saved, statistics) = tokio::join!(
        probe("favorites_probe"),
        probe("saved_writes_available"),
        probe("statistics_available")
    );
    let statistics = matches!(statistics, Ok(Ok(Value::Bool(true))));
    let saved_writes = matches!(saved, Ok(Ok(ref data)) if data["writes_enabled"] == true);
    let mut map = MusicActions::new();
    for &(tool, routes) in EXTENSIONS {
        for &(name, op) in routes {
            let available = match tool {
                "hifi_profiles" | "hifi_now_playing" | "hifi_queue" => true,
                "hifi_favorites" => matches!(favorites, Ok(Ok(_))),
                // The per-player probe adds crossfade after server-wide discovery.
                "hifi_control" => !matches!(op, "set_auto_radio" | "crossfade" | "set_crossfade"),
                "hifi_playlist" => {
                    playlist::lyrion::READ.contains(&op)
                        || saved_writes && playlist::lyrion::WRITE.contains(&op)
                }
                "hifi_play_ref" => matches!(name, "play" | "queue" | "next"),
                _ => super::lyrion::READ.contains(&op),
            };
            if available {
                map.entry(tool).or_default().push(name);
            }
        }
    }
    map.insert("hifi_play", vec!["play", "queue", "next", "insert"]);
    (map, Some(discovery::lyrion(statistics)))
}

#[mcp_tool(
    name = "hifi_album",
    description = "Album editions and credits. Use a catalog ref; find takes profile_id, title, service and optional artist.",
    read_only_hint = true
)]
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HifiAlbumTool {
    /// Playback zone.
    pub zone_id: String,
    /// details, versions, credits, tracks, track_times, review, description, find.
    pub action: String,
    /// Album item_ref.
    #[serde(rename = "ref")]
    pub r#ref: Option<String>,
    /// Listener ID for find.
    pub profile_id: Option<String>,
    /// Album title.
    pub title: Option<String>,
    /// Album artist.
    pub artist: Option<String>,
    /// tidal or qobuz.
    pub service: Option<String>,
    /// Description locale, e.g. en-US.
    pub language: Option<String>,
    /// Include hidden tracks.
    pub include_hidden: Option<bool>,
}
#[mcp_tool(
    name = "hifi_artist",
    description = "Artist metadata, similar artists and album appearances.",
    read_only_hint = true
)]
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HifiArtistTool {
    /// Playback zone.
    pub zone_id: String,
    /// details or appearances.
    pub action: String,
    /// Artist item_ref.
    #[serde(rename = "ref")]
    pub r#ref: String,
    /// Required for appearances.
    pub profile_id: Option<String>,
}
#[mcp_tool(
    name = "hifi_library",
    description = "Browse or add albums. Roon needs profile_id except for genres. LMS statistics are server-wide."
)]
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HifiLibraryTool {
    /// Playback zone.
    pub zone_id: String,
    /// albums, tracks, tags, genres, status, add.
    pub action: String,
    /// Listener ID.
    pub profile_id: Option<String>,
    /// Album item_ref for status/add.
    #[serde(rename = "ref")]
    pub r#ref: Option<String>,
    /// Album search text.
    pub terms: Option<String>,
    /// Track title.
    pub title: Option<String>,
    /// Track album.
    pub album: Option<String>,
    /// Track album artist.
    pub album_artist: Option<String>,
    /// Albums/tracks: AND between filters, OR within lists. Use hifi_capabilities for supported fields. Sample rates in Hz; favorite accepts true only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filters: Option<LibraryFilters>,
    /// Albums/tracks: artist, title, year, added, random, play_count or last_played. Check library_sorts per room.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort: Option<String>,
    /// First row, zero based.
    pub offset: Option<u32>,
    /// Page size.
    pub limit: Option<u32>,
}
#[mcp_tool(
    name = "hifi_favorites",
    description = "List favorite albums or inspect and change album/track favorites."
)]
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HifiFavoritesTool {
    /// Playback zone.
    pub zone_id: String,
    /// albums, status, add, remove.
    pub action: String,
    /// Listener ID.
    pub profile_id: String,
    /// Album or track item_ref except for albums.
    #[serde(rename = "ref")]
    pub r#ref: Option<String>,
    /// First row, zero based.
    pub offset: Option<u32>,
    /// Page size.
    pub limit: Option<u32>,
}
#[mcp_tool(
    name = "hifi_listen_later",
    description = "Manage albums saved for later listening."
)]
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HifiListenLaterTool {
    /// Playback zone.
    pub zone_id: String,
    /// list, status, add, played, remove.
    pub action: String,
    /// Listener ID.
    pub profile_id: String,
    /// Album item_ref except for list.
    #[serde(rename = "ref")]
    pub r#ref: Option<String>,
    /// all, pending or played.
    pub filter: Option<String>,
    /// Display language.
    pub language: Option<String>,
    /// First row, zero based.
    pub offset: Option<u32>,
    /// Page size.
    pub limit: Option<u32>,
}
#[mcp_tool(
    name = "hifi_profiles",
    description = "List listeners for profile_id. Lyrion uses a shared server profile.",
    read_only_hint = true
)]
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HifiProfilesTool {
    /// Playback zone.
    pub zone_id: String,
}

type Reply = Result<CallToolResult, CallToolError>;
pub async fn handle_profiles(state: &AppState, args: HifiProfilesTool) -> Reply {
    if args.zone_id.starts_with("lms:") {
        use crate::mcp::envelope::{Envelope, Provider, Refusal, Scope};
        let scope = Scope::for_zone(state, &args.zone_id, Provider::Lms).await;
        let known = scope.zone_name.is_some();
        let env = Envelope::read("hifi_profiles", "list")
            .param("zone_id", &*args.zone_id)
            .scope(scope);
        if !known {
            let detail = "Unknown LMS zone; call hifi_zones";
            return env.refused(
                detail,
                Refusal::UnknownTarget {
                    parameter: "zone_id",
                    discover_with: "hifi_zones",
                    detail: detail.into(),
                },
            );
        }
        return Ok(env.json_result(&json!({
            "profiles": [{"id": "server", "name": "Shared Lyrion library"}]
        })));
    }
    native(
        state,
        "hifi_profiles",
        "list",
        &args.zone_id,
        "profiles",
        json!({}),
    )
    .await
}
macro_rules! handler {
    ($func:ident,$ty:ty,$tool:literal,$routes:ident) => {
        pub async fn $func(state: &AppState, args: $ty) -> Reply {
            let mut value = serde_json::to_value(&args).map_err(CallToolError::new)?;
            let action = args.action.as_str();
            let op = $routes
                .iter()
                .find(|(name, _)| *name == action)
                .map_or("", |(_, op)| *op);
            normalize(&mut value, op, action);
            dispatch(state, $tool, action, &args.zone_id, op, value).await
        }
    };
}
async fn dispatch(
    state: &AppState,
    tool: &'static str,
    action: &str,
    zone: &str,
    op: &str,
    value: Value,
) -> Reply {
    if tool == "hifi_library" {
        use crate::mcp::{
            envelope::{Envelope, Refusal, Scope},
            routing::ZoneTarget,
        };
        let target = ZoneTarget::classify(zone);
        if let Err(reason) = discovery::validate(target, action, &value) {
            let message = match &reason {
                Refusal::InvalidParameter { detail, .. }
                | Refusal::ProviderLimitation { detail, .. } => detail.clone(),
                _ => "Invalid library query".to_owned(),
            };
            return Envelope::read(tool, action)
                .param("zone_id", zone)
                .param("action", action)
                .scope(Scope::for_zone(state, zone, target.provider()).await)
                .refused(message, reason);
        }
    }
    if zone.starts_with("lms:") {
        match tool {
            "hifi_album" | "hifi_artist" | "hifi_library" => {
                return super::lyrion::handle(state, tool, action, zone, op, value).await;
            }
            "hifi_favorites" => {
                return super::lms_favorites::handle(state, tool, action, zone, op, value).await;
            }
            _ => {}
        }
    }
    native(state, tool, action, zone, op, value).await
}

fn normalize(value: &mut Value, op: &str, action: &str) {
    if let Value::Object(fields) = value {
        fields.remove("zone_id");
        fields.remove("action");
        if let Some(r) = fields.remove("ref") {
            fields.insert("item_ref".into(), r);
        }
    }
    match op {
        "set_favorite" => value["enabled"] = json!(action == "add"),
        "set_listen_later" => {
            value["state"] = json!(match action {
                "add" => "pending",
                "remove" => "removed",
                _ => "played",
            })
        }
        _ => {}
    }
}
handler!(handle_album, HifiAlbumTool, "hifi_album", ALBUM);
handler!(handle_artist, HifiArtistTool, "hifi_artist", ARTIST);
handler!(handle_library, HifiLibraryTool, "hifi_library", LIBRARY);
handler!(
    handle_favorites,
    HifiFavoritesTool,
    "hifi_favorites",
    FAVORITES
);
handler!(
    handle_listen_later,
    HifiListenLaterTool,
    "hifi_listen_later",
    LATER
);

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn discovery_keeps_official_controls_independent_of_direct_write_permission() {
        let off = actions(false, false);
        let on = actions(true, false);
        for f in FAMILIES {
            for op in f.read.iter().chain(f.write) {
                let mut found = false;
                for &(tool, routes) in EXTENSIONS {
                    for &(name, native) in routes {
                        if native == *op {
                            found = true;
                            assert!(on[tool].contains(&name));
                            assert_eq!(
                                off.get(tool).is_some_and(|v| v.contains(&name)),
                                f.read.contains(op)
                                    || (tool == "hifi_control"
                                        && !matches!(name, "set_sleep_timer" | "set_crossfade")),
                                "{tool}.{name}"
                            );
                        }
                    }
                }
                assert!(found, "missing {op}");
            }
        }
    }
}
