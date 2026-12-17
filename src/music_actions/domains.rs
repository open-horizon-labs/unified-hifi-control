//! Public music vocabulary. The second name of each pair stays inside UHC.
use super::{native, playlist, ready, FAMILIES};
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
fn actions(writes: bool) -> MusicActions {
    let mut map = MusicActions::new();
    for &(tool, routes) in EXTENSIONS {
        for &(name, op) in routes {
            if FAMILIES
                .iter()
                .any(|f| f.read.contains(&op) || writes && f.write.contains(&op))
            {
                map.entry(tool).or_default().push(name);
            }
        }
    }
    map
}
pub(crate) async fn extensions(state: &AppState, zone: &str) -> MusicActions {
    ready(state, zone).await.map(actions).unwrap_or_default()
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
    description = "Browse a library or add an album. Supply profile_id except for genres."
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
    description = "List provider listeners. Use the selected id as profile_id.",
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
            native(state, $tool, action, &args.zone_id, op, value).await
        }
    };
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
    fn discovery_covers_all_operations_and_excludes_writes_when_disabled() {
        let off = actions(false);
        let on = actions(true);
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
                                f.read.contains(op),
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
