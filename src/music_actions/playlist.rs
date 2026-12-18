//! Typed MCP inputs for native playlist operations.

use crate::{
    api::AppState,
    mcp::envelope::{Envelope, Refusal},
    music_actions::native,
};
use rust_mcp_sdk::{
    macros::{mcp_tool, JsonSchema},
    schema::{schema_utils::CallToolError, CallToolResult},
};
use serde::{Deserialize, Serialize};

pub(crate) mod lyrion;

const TOOL: &str = "hifi_playlist";

pub const ACTIONS: &[(&str, &str)] = &[
    ("list", "list_playlists"),
    ("get", "get_playlist"),
    ("items", "list_playlist_items"),
    ("artists", "get_playlist_artists"),
    ("genres", "list_playlist_genres"),
    ("folders", "list_playlist_folders"),
    ("create", "create_playlist"),
    ("rename", "rename_playlist"),
    ("delete", "delete_playlist"),
    ("append_tracks", "append_playlist_tracks"),
    ("append_albums", "append_playlist_albums"),
    ("move_items", "move_playlist_items"),
    ("remove_items", "remove_playlist_items"),
    ("create_smart", "create_smart_playlist"),
    ("import_smart", "import_smart_playlist"),
    ("update_smart", "update_smart_playlist"),
    ("preview_smart", "preview_smart_playlist"),
    ("preview_smart_update", "preview_smart_playlist_update"),
];

#[mcp_tool(
    name = "hifi_playlist",
    description = "Read and edit native playlists. Use opaque refs from the same zone; refresh the playlist and affected rows before editing. Use previews to inspect smart playlist changes without writing.",
    read_only_hint = false,
    destructive_hint = true,
    open_world_hint = true
)]
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HifiPlaylistTool {
    /// Playback zone ID from hifi_zones.
    pub zone_id: String,
    /// list, get, items, artists, genres, folders, create, rename, delete, append_tracks, append_albums, move_items, remove_items, create_smart, import_smart, update_smart, preview_smart, preview_smart_update. import_smart reuses an exact match and rejects a namesake with different settings.
    pub action: String,
    /// Profile ID for list, genres, folders, create, create_smart, import_smart, or preview_smart.
    pub profile_id: Option<String>,
    /// Opaque playlist_ref from a recent playlist result; required for actions targeting an existing playlist.
    pub playlist_ref: Option<String>,
    /// Playlist kind: Plain, Smart, or External. Optional for list; required for delete (Plain or Smart only).
    pub kind: Option<String>,
    /// Zero-based page offset for list, items, or genres; defaults to 0.
    pub offset: Option<u32>,
    /// Page size (1–100) for list, items, or genres; defaults to 100.
    pub limit: Option<u32>,
    /// Optional titles to align for artists; omit to sample playlist tracks.
    pub titles: Option<Vec<String>>,
    /// Maximum tracks to sample for artists; defaults to 100.
    pub max_tracks: Option<u32>,
    /// Playlist name for create, rename (plain playlists only), create_smart, import_smart, or preview_smart.
    pub name: Option<String>,
    /// Ordered opaque track refs for append_tracks.
    pub track_refs: Option<Vec<String>>,
    /// Ordered opaque album refs for append_albums.
    pub album_refs: Option<Vec<String>>,
    /// Observed total number of playlist items before move_items or remove_items.
    pub count: Option<u32>,
    /// Playlist rows for move_items or remove_items, in ascending offset order.
    pub items: Option<Vec<PlaylistItemPosition>>,
    /// Place moved rows before or after the relative row.
    pub placement: Option<String>,
    /// Anchor row for move_items; it must not be one of the moved rows.
    pub relative: Option<PlaylistItemPosition>,
    /// Smart playlist criteria for create_smart, import_smart, or preview_smart. An empty object uses defaults.
    pub focus: Option<PlaylistFocus>,
    /// Smart playlist edit for update_smart or preview_smart_update.
    pub change: Option<PlaylistChange>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlaylistItemPosition {
    /// Zero-based position from the playlist item row.
    pub offset: u32,
    /// Opaque item_ref from that row, not a track ref.
    pub item_ref: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlaylistFocus {
    /// Sort order; defaults to Album, Ascending.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order: Option<PlaylistOrder>,
    /// Require or exclude opaque genre refs from genres.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub genres: Option<TextFilter>,
    /// Match All or Any required genres; defaults to Any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub genres_mode: Option<String>,
    /// Require or exclude label names.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<TextFilter>,
    /// Match All or Any required labels; defaults to Any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels_mode: Option<String>,
    /// Flac, Aac, Alac, Mpeg, Wave, Ogg, Aiff, Wma, Tidal, Dsf, Dsdiff, Qobuz, or Kkbox. Required formats cannot be combined with streaming-only sources.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub formats: Option<TextFilter>,
    /// Album, Single, Live, Compilation, Other, Ep, or Soundtrack.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub types: Option<TextFilter>,
    /// Local, Tidal, or Qobuz.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sources: Option<TextFilter>,
    /// Sample rates in Hz.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample_rates: Option<IntegerFilter>,
    /// Audio bit depths.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bits: Option<IntegerFilter>,
    /// Last-played day windows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub played: Option<DayWindow>,
    /// Import day windows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imported: Option<DayWindow>,
    /// Inclusive range of release decades.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decades: Option<PlaylistDecades>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TextFilter {
    /// Values to include.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require: Option<Vec<String>>,
    /// Values to exclude.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclude: Option<Vec<String>>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IntegerFilter {
    /// Values to include.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require: Option<Vec<i32>>,
    /// Values to exclude.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclude: Option<Vec<i32>>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DayWindow {
    /// Include events within this many days (positive integer).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require: Option<i32>,
    /// Exclude events within this many days (positive integer).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclude: Option<i32>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlaylistDecades {
    /// First decade start, e.g. 1970.
    pub first: u16,
    /// Last decade start, e.g. 1980 includes years through 1989.
    pub last: u16,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlaylistOrder {
    /// Artist, Added, Year, Album, or Random.
    pub sort: String,
    /// Default, Ascending, or Descending.
    pub direction: String,
    /// Optional random seed; only valid with Random.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<i32>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlaylistChange {
    /// replace (name and focus), order (order), genres (genres and mode), rename (name), or move (folder).
    pub kind: String,
    /// New name for replace or rename.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Replacement criteria for replace.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus: Option<PlaylistFocus>,
    /// New sort order for order.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order: Option<PlaylistOrder>,
    /// New filter of opaque genre refs for genres.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub genres: Option<TextFilter>,
    /// Match All or Any required genres for genres.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Destination for move.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<PlaylistFolder>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlaylistFolder {
    /// root (no ref), existing (folder_ref), or same_as (playlist_ref).
    pub kind: String,
    /// Opaque folder ref from folders for existing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder_ref: Option<String>,
    /// Opaque ref of a playlist already in the destination folder for same_as.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playlist_ref: Option<String>,
}

pub async fn handle_playlist(
    state: &AppState,
    args: HifiPlaylistTool,
) -> Result<CallToolResult, CallToolError> {
    let action = args.action.as_str();
    let Some(&(_, native_action)) = ACTIONS.iter().find(|&&(external, _)| external == action)
    else {
        let accepted: Vec<_> = ACTIONS.iter().map(|&(external, _)| external).collect();
        return Envelope::read(TOOL, "invalid_action")
            .param("zone_id", args.zone_id.as_str())
            .param("action", action)
            .refused(
                "Unknown playlist action",
                Refusal::invalid_parameter("action", &accepted, "Choose a listed playlist action."),
            );
    };

    let mut payload = serde_json::to_value(&args).map_err(CallToolError::new)?;
    if let Some(fields) = payload.as_object_mut() {
        fields.remove("zone_id");
        fields.remove("action");
    }
    if args.zone_id.starts_with("lms:") {
        return lyrion::handle(state, action, native_action, &args.zone_id, payload).await;
    }
    native(state, TOOL, action, &args.zone_id, native_action, payload).await
}
