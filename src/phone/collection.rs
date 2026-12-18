//! Profile-bound native library selections. These are not extension search/play IDs.
use super::{payload, Shelf};
use crate::{
    adapters::roon::native::{playback, Request as NativeRequest},
    api::AppState,
    bus::{runtime::CommandDeadlines, Zone},
    mcp::tools::library,
    music_actions::{self, domains},
};
use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::time::{Duration, Instant};

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum Action {
    Status,
    Add,
    Played,
    Remove,
}

pub(super) async fn profiles(state: &AppState, room: &str) -> Result<Value> {
    let mut data = payload(
        domains::handle_profiles(
            state,
            domains::HifiProfilesTool {
                zone_id: room.into(),
            },
        )
        .await,
    )?;
    ensure!(
        data["profiles"].is_array(),
        "Roon did not return listeners."
    );
    Ok(data["profiles"].take())
}

fn scope(room: &str, profile: &str) -> Result<()> {
    ensure!(
        room.strip_prefix("roon:")
            .is_some_and(|id| !id.trim().is_empty()),
        "Select a Roon room."
    );
    ensure!(!profile.trim().is_empty(), "Choose a Roon listener.");
    Ok(())
}

// The shared music layer authenticates the opaque token against the room and
// checks the session and object type. Also reject stale UI selections locally
// after switching rooms or listeners, even on the same Core.
pub(super) fn selection<'a>(room: &str, profile: &str, id: &'a str) -> Result<(&'a str, &'a str)> {
    scope(room, profile)?;
    id.strip_prefix(room)
        .and_then(|id| id.strip_prefix('|'))
        .and_then(|id| id.strip_prefix(profile))
        .and_then(|id| id.strip_prefix('|'))
        .and_then(|id| id.split_once('|'))
        .filter(|(kind, token)| matches!(*kind, "album" | "track") && !token.trim().is_empty())
        .context("Choose the item again for this room and listener.")
}

pub(super) async fn play(
    state: &AppState,
    room: &str,
    profile: &str,
    id: &str,
    enqueue: bool,
) -> Result<Value> {
    let (kind, token) = selection(room, profile, id)?;
    let data = payload(
        library::handle_play_ref(
            state,
            library::HifiPlayRefTool {
                zone_id: room.into(),
                r#ref: token.into(),
                action: Some(if enqueue { "queue" } else { "play" }.into()),
                kind: Some(kind.into()),
                profile_id: Some(profile.into()),
                album_ref: None,
            },
        )
        .await,
    )?;
    ensure!(
        data["status"] == "confirmed",
        "Roon did not confirm playback or queue placement. Check the room before trying again."
    );
    Ok(data)
}

fn text(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| !s.trim().is_empty())
}

pub(super) fn media(
    room: &str,
    profile: &str,
    kind: &str,
    row: &Value,
    album: &Value,
) -> Result<Value> {
    let token = text(&row["item_ref"]).context("Roon did not return an exact item reference.")?;
    let title = text(&row["Title"])
        .or_else(|| text(&row["title"]))
        .context("Roon returned an untitled item.")?;
    let artist = text(&row["PerformedBy"])
        .or_else(|| text(&row["artist"]))
        .or_else(|| text(&album["PerformedBy"]))
        .or_else(|| text(&album["artist"]))
        .unwrap_or_default();
    static CREDIT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\[\[\d+\|([^\]]*)\]\]").expect("valid Roon credit pattern")
    });
    Ok(json!({
        "id":format!("{room}|{profile}|{kind}|{token}"), "kind":kind,
        "title":title, "artist":CREDIT.replace_all(artist, "$1"),
        "album":text(&album["Title"]).or_else(|| text(&album["title"])),
    }))
}

fn item(room: &str, profile: &str, kind: &str, row: &Value, album: &Value) -> Result<Value> {
    let mut item = media(room, profile, kind, row, album)?;
    let version = text(&row["Version"])
        .or_else(|| text(&album["Version"]))
        .or_else(|| {
            match row["ContentSource"]
                .as_u64()
                .or_else(|| row["content_source"].as_u64())
                .or_else(|| album["ContentSource"].as_u64())
                .or_else(|| album["content_source"].as_u64())
            {
                Some(1) => Some("Library"),
                Some(128) => Some("TIDAL"),
                Some(256) => Some("Qobuz"),
                _ => None,
            }
        });
    item["version"] = json!(version);
    Ok(item)
}

pub(super) async fn catalog(
    state: &AppState,
    room: &str,
    profile: &str,
    query: &str,
) -> Result<Value> {
    let data = catalog_data(state, room, profile, query).await?;
    catalog_page(&data, room, profile)
}

pub(super) async fn catalog_data(
    state: &AppState,
    room: &str,
    profile: &str,
    query: &str,
) -> Result<Value> {
    scope(room, profile)?;
    ensure!(!query.trim().is_empty(), "Enter a search term.");
    // UnifiedSearch has no offset. Request its full supported count per group,
    // rather than the smaller default used for conversational search.
    payload(
        music_actions::native(
            state,
            "hifi_search",
            "catalog_search",
            room,
            "catalog_search",
            json!({"profile_id":profile, "terms":query, "count":50}),
        )
        .await,
    )
}

fn page(items: Vec<Value>, next: Option<u64>) -> Value {
    let mut result = json!({"next":next});
    result["items"] = Value::Array(items);
    result
}

fn catalog_page(data: &Value, room: &str, profile: &str) -> Result<Value> {
    let items = catalog_items(data, |kind, row| {
        item(room, profile, kind, row, &row["Album"])
    })?;
    Ok(page(items, None))
}

pub(super) fn catalog_items<'a>(
    data: &'a Value,
    project: impl Fn(&str, &Value) -> Result<Value>,
) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    for (kind, key, id, tops, fields) in [
        (
            "album",
            "Albums",
            "AlbumId",
            ["TopAlbum", "TopLibraryAlbum"],
            ["Album", "LibraryAlbum"],
        ),
        (
            "track",
            "Tracks",
            "TrackId",
            ["TopTrack", "TopLibraryTrack"],
            ["Track", "LibraryTrack"],
        ),
    ] {
        // Top hits can repeat a grouped result with a newly sealed token.
        // Never merge on display text or pick one edition for the listener.
        let mut seen = std::collections::HashSet::new();
        let mut add = |row: &'a Value| -> Result<()> {
            if let Some(number) = row[id].as_u64().filter(|n| *n != 0) {
                if !seen.insert((number, row["ContentSource"].as_u64(), text(&row["Version"]))) {
                    return Ok(());
                }
            }
            items.push(project(kind, row)?);
            Ok(())
        };
        let groups = data[key]
            .as_array()
            .context("Unexpected Roon catalog response.")?;
        for group in groups
            .iter()
            .chain(tops.iter().filter_map(|k| data.get(*k)))
        {
            for row in group[key]
                .as_array()
                .context("Missing Roon search versions.")?
            {
                add(row)?;
            }
        }
        // The supplemental top list may also include plain AlbumLite/TrackLite
        // objects. A shallow wrapper handle is not itself a media reference.
        for top in data["TopSearchResults"].as_array().into_iter().flatten() {
            for field in fields {
                let hit = &top[field];
                if text(&hit["Title"]).is_some() {
                    add(hit)?;
                } else if let Some(versions) = hit[key].as_array() {
                    for row in versions.iter().filter(|row| text(&row["Title"]).is_some()) {
                        add(row)?;
                    }
                }
            }
        }
    }
    Ok(items)
}

enum Operation<'a> {
    List(u32),
    Mark(Action, &'a str),
}

async fn request(
    state: &AppState,
    room: &str,
    profile: &str,
    shelf: &Shelf,
    op: Operation<'_>,
) -> Result<Value> {
    let (action, offset, token) = match op {
        Operation::List(offset) => (
            if matches!(shelf, Shelf::Favorites) {
                "albums"
            } else {
                "list"
            },
            Some(offset),
            None,
        ),
        Operation::Mark(action, token) => (
            match action {
                Action::Status => "status",
                Action::Add => "add",
                Action::Played => "played",
                Action::Remove => "remove",
            },
            None,
            Some(token.to_owned()),
        ),
    };
    // Match the Core's virtual query page size. There is no limit on pages.
    let limit = offset.map(|_| 100);
    let zone_id = room.into();
    let profile_id = profile.into();
    let action = action.into();
    match shelf {
        Shelf::Favorites => payload(
            domains::handle_favorites(
                state,
                domains::HifiFavoritesTool {
                    zone_id,
                    profile_id,
                    action,
                    r#ref: token,
                    offset,
                    limit,
                },
            )
            .await,
        ),
        Shelf::ListenLater | Shelf::Played => payload(
            domains::handle_listen_later(
                state,
                domains::HifiListenLaterTool {
                    zone_id,
                    profile_id,
                    action,
                    r#ref: token,
                    offset,
                    limit,
                    filter: offset.map(|_| {
                        if matches!(shelf, Shelf::Played) {
                            "played"
                        } else {
                            "pending"
                        }
                        .into()
                    }),
                    language: None,
                },
            )
            .await,
        ),
    }
}

pub(super) async fn albums(
    state: &AppState,
    room: &str,
    profile: &str,
    shelf: Shelf,
    offset: u32,
) -> Result<Value> {
    scope(room, profile)?;
    let data = request(state, room, profile, &shelf, Operation::List(offset)).await?;
    album_page(&data, room, profile, shelf, offset)
}

fn album_page(data: &Value, room: &str, profile: &str, shelf: Shelf, offset: u32) -> Result<Value> {
    let rows = data["items"]
        .as_array()
        .context("Roon did not return a collection.")?;
    let favorites = matches!(shelf, Shelf::Favorites);
    if !favorites {
        ensure!(
            data["profile_id"] == profile,
            "Roon returned another listener’s collection."
        );
    }
    let total = data[if favorites { "total" } else { "count" }]
        .as_u64()
        .context("Roon did not return the size of the collection.")?;
    let end = u64::from(offset) + rows.len() as u64;
    ensure!(
        data["offset"] == offset && (!rows.is_empty() || end >= total),
        "Roon returned an incomplete collection page."
    );
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        if favorites {
            items.push(item(room, profile, "album", row, &Value::Null)?);
        } else {
            let kind = text(&row["type"]).context("Roon did not identify a Listen Later item.")?;
            if kind.eq_ignore_ascii_case("album") {
                items.push(item(room, profile, "album", &row["album"], &Value::Null)?);
            } else if kind.eq_ignore_ascii_case("track") {
                items.push(item(room, profile, "track", &row["track"], &row["album"])?);
            }
        }
    }
    // Advance by provider rows, including other kinds such as performers.
    Ok(page(items, (end < total).then_some(end)))
}

/// Current-track Favorites never take a search hit or provider URL from the host.
pub(super) async fn favorite_current(
    state: &AppState,
    zone: Zone,
    profile: String,
    track: Value,
    action: Action,
) -> Result<Value> {
    let enabled = match action {
        Action::Status => None,
        Action::Add => Some(true),
        Action::Remove => Some(false),
        Action::Played => bail!("Favorites cannot be marked played."),
    };
    let room = &zone.zone_id;
    let (data, listener) = if let Some(id) = room.strip_prefix("roon:") {
        let gateway = state
            .reliable_commands
            .as_ref()
            .context("Connect the Roon library first.")?;
        let now = Instant::now();
        let response = gateway
            .request_roon_native(
                &state.aggregator,
                NativeRequest::Playback(playback::Action::CurrentFavorite {
                    zone_id: id.into(),
                    profile_id: profile.clone(),
                    expected: Box::new(zone.now_playing.context("No track in this room.")?),
                    enabled,
                }),
                CommandDeadlines {
                    dispatch_by: now + Duration::from_secs(2),
                    confirm_by: now + Duration::from_secs(20),
                },
            )
            .await?;
        (response.data, profile)
    } else if room.starts_with("lms:") {
        ensure!(
            profile.is_empty() || profile == "server",
            "LMS uses shared Favorites."
        );
        let data = state
            .adapter_registry
            .library_content(
                "lms",
                "current_favorite",
                &json!({"zone_id":room, "track":track, "enabled":enabled}),
            )
            .await?;
        (data, "server".to_owned())
    } else {
        bail!("This player doesn’t support Favorites.");
    };
    let owner = text(&data["profile_id"]).context("No Favorites profile was returned.")?;
    ensure!(
        listener.is_empty() || listener == owner,
        "The Favorites profile changed."
    );
    let required = if enabled.is_some() {
        "confirmed"
    } else {
        "observed"
    };
    ensure!(
        data["status"] == required
            && data["favorite"].is_boolean()
            && enabled.is_none_or(|want| data["favorite"] == want && data["banned"] != true),
        "Check Favorites in the player. I couldn’t confirm the change."
    );
    Ok(json!({"profile":owner, "favorite":data["favorite"], "banned":data["banned"]}))
}

pub(super) async fn mark(
    state: &AppState,
    room: &str,
    profile: &str,
    id: &str,
    shelf: Shelf,
    action: Action,
) -> Result<Value> {
    let token = mark_target(room, profile, id, &shelf, action)?;
    let data = request(state, room, profile, &shelf, Operation::Mark(action, token)).await?;
    mark_view(&data, profile, &shelf, action)
}

fn mark_target<'a>(
    room: &str,
    profile: &str,
    id: &'a str,
    shelf: &Shelf,
    action: Action,
) -> Result<&'a str> {
    let (kind, token) = selection(room, profile, id)?;
    match shelf {
        Shelf::Favorites => ensure!(
            action != Action::Played,
            "Favorites cannot be marked played."
        ),
        Shelf::ListenLater => ensure!(
            kind == "album",
            "Roon supports Listen Later changes only for albums."
        ),
        Shelf::Played => bail!("Use Listen Later to inspect or change a played album."),
    }
    Ok(token)
}

// The native worker reads back the selected object's profile flags or the
// listener's complete Listen Later list. An accepted callback alone is not proof.
fn mark_view(data: &Value, profile: &str, shelf: &Shelf, action: Action) -> Result<Value> {
    ensure!(
        data["profile_id"] == profile,
        "Roon returned another listener’s marks."
    );
    if action == Action::Status {
        ensure!(
            data["status"] == "observed",
            "Roon did not report this item’s state."
        );
    } else {
        ensure!(
            data["status"] == "confirmed",
            "Roon did not confirm the change. Refresh the item before trying again."
        );
    }
    if matches!(shelf, Shelf::Favorites) {
        let favorite = data["favorite"]
            .as_bool()
            .context("Roon did not report a favorite state.")?;
        let banned = data["banned"].as_bool();
        ensure!(
            action == Action::Status
                || (favorite == (action == Action::Add) && banned != Some(true)),
            "Roon reported a different favorite state."
        );
        Ok(json!({"favorite":favorite, "banned":banned}))
    } else {
        let (state, expected) = match data["state"].as_u64() {
            Some(0) => ("removed", Action::Remove),
            Some(1) => ("pending", Action::Add),
            Some(2) => ("played", Action::Played),
            _ => bail!("Roon did not report a Listen Later state."),
        };
        ensure!(
            action == Action::Status || action == expected,
            "Roon reported a different Listen Later state."
        );
        Ok(json!({"later":state}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOM: &str = "roon:den";

    #[test]
    fn later_pages_count_provider_rows_and_target_the_actual_media() -> Result<()> {
        let data = json!({"profile_id":"aa", "offset":100, "count":104, "items":[
            {"type":"Performer", "artist":{"name":"One", "item_ref":"artist"}},
            {"type":"Track", "track":{"title":"Blue", "item_ref":"track"},
             "album":{"title":"Blue", "artist":"Joni Mitchell", "item_ref":"not-the-track",
                      "content_source":256}},
            {"type":"Album", "album":{"title":"Blue", "artist":"Joni Mitchell", "item_ref":"album"}}
        ]});
        let page = album_page(&data, ROOM, "aa", Shelf::ListenLater, 100)?;
        assert_eq!(page["next"], 103);
        let rows = page["items"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["kind"], "track");
        assert_eq!(rows[0]["album"], "Blue");
        assert_eq!(rows[0]["artist"], "Joni Mitchell");
        assert_eq!(rows[0]["version"], "Qobuz");
        let id = rows[0]["id"].as_str().unwrap();
        assert_eq!(selection(ROOM, "aa", id)?, ("track", "track"));
        assert!(selection(ROOM, "bb", id).is_err());
        assert!(selection("roon:office", "aa", id).is_err());
        assert!(selection(ROOM, "", id).is_err());
        assert!(album_page(&data, ROOM, "bb", Shelf::ListenLater, 100).is_err());
        let album = rows[1]["id"].as_str().unwrap();
        assert_eq!(selection(ROOM, "aa", album)?, ("album", "album"));
        Ok(())
    }

    #[test]
    fn favorites_require_the_album_reference_not_a_title_or_nested_artist() -> Result<()> {
        let mut data = json!({"offset":500, "total":501, "items":[{
            "Title":"Blue", "PerformedBy":"[[77|Joni Mitchell]]", "item_ref":"exact",
            "Performer":{"item_ref":"artist"}
        }]});
        let page = album_page(&data, ROOM, "aa", Shelf::Favorites, 500)?;
        assert_eq!(page["next"], Value::Null);
        let row = &page["items"][0];
        assert_eq!(row["artist"], "Joni Mitchell");
        assert_eq!(
            selection(ROOM, "aa", row["id"].as_str().unwrap())?,
            ("album", "exact")
        );
        data["items"][0]["item_ref"] = Value::Null;
        assert!(album_page(&data, ROOM, "aa", Shelf::Favorites, 500).is_err());
        assert!(selection(ROOM, "aa", "Blue").is_err());
        Ok(())
    }

    #[test]
    fn catalog_preserves_editions_track_refs_and_top_only_results() -> Result<()> {
        let data = json!({
            "Albums":[{"Albums":[
                {"Title":"Blue", "Version":"Original", "item_ref":"a"},
                {"Title":"Blue", "Version":"Remaster", "item_ref":"b"}
            ]}],
            "Tracks":[{"Tracks":[{"Title":"Blue", "item_ref":"c",
                "Album":{"Title":"Blue", "PerformedBy":"Joni Mitchell", "item_ref":"d"}}]}],
            "TopLibraryTrack":{"Tracks":[{"Title":"River", "item_ref":"e"}]}
        });
        let page = catalog_page(&data, ROOM, "aa")?;
        let rows = page["items"].as_array().unwrap();
        let refs = rows
            .iter()
            .map(|row| selection(ROOM, "aa", row["id"].as_str().unwrap()))
            .collect::<Result<Vec<_>>>()?;
        assert_eq!(
            refs,
            [
                ("album", "a"),
                ("album", "b"),
                ("track", "c"),
                ("track", "e")
            ]
        );
        assert_eq!(rows[1]["version"], "Remaster");
        assert_eq!(rows[2]["artist"], "Joni Mitchell");
        Ok(())
    }

    #[test]
    fn top_results_can_repeat_a_release_but_are_not_an_edition_selector() -> Result<()> {
        let data = json!({
            "Albums":[], "Tracks":[],
            "TopAlbum":{"Albums":[{"AlbumId":12, "Title":"Blue", "item_ref":"original"}]},
            "TopSearchResults":[
                {"Album":{"AlbumId":12, "Title":"Blue", "item_ref":"second-token"}},
                {"LibraryAlbum":{"AlbumId":13, "Title":"Blue", "item_ref":"another-edition"}},
                {"Track":{"TrackId":12, "Title":"Blue", "item_ref":"track"}}
            ]
        });
        let page = catalog_page(&data, ROOM, "aa")?;
        let rows = page["items"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(
            selection(ROOM, "aa", rows[1]["id"].as_str().unwrap())?,
            ("album", "another-edition")
        );
        assert_eq!(
            selection(ROOM, "aa", rows[2]["id"].as_str().unwrap())?,
            ("track", "track")
        );
        Ok(())
    }

    #[test]
    fn invalid_actions_do_not_become_writes_for_a_different_item_or_shelf() {
        assert!(mark_target(
            ROOM,
            "aa",
            "roon:den|aa|track|song",
            &Shelf::ListenLater,
            Action::Add
        )
        .is_err());
        assert!(mark_target(
            ROOM,
            "aa",
            "roon:den|aa|album|record",
            &Shelf::Favorites,
            Action::Played
        )
        .is_err());
        assert!(mark_target(
            ROOM,
            "aa",
            "roon:den|aa|track|",
            &Shelf::Favorites,
            Action::Remove
        )
        .is_err());
    }

    #[test]
    fn acceptance_is_not_confirmation_and_reads_never_substitute_for_a_write() -> Result<()> {
        let mut data =
            json!({"profile_id":"aa", "favorite":true, "banned":false, "status":"observed"});
        let read = mark_view(&data, "aa", &Shelf::Favorites, Action::Status)?;
        assert_eq!(read["favorite"], true);
        for status in ["observed", "accepted"] {
            data["status"] = json!(status);
            assert!(mark_view(&data, "aa", &Shelf::Favorites, Action::Add).is_err());
        }
        data["status"] = json!("confirmed");
        assert!(mark_view(&data, "aa", &Shelf::Favorites, Action::Remove).is_err());
        assert!(mark_view(&data, "bb", &Shelf::Favorites, Action::Add).is_err());
        assert_eq!(
            mark_view(&data, "aa", &Shelf::Favorites, Action::Add)?["favorite"],
            true
        );
        for (action, state, label) in [
            (Action::Add, 1, "pending"),
            (Action::Played, 2, "played"),
            (Action::Remove, 0, "removed"),
        ] {
            let later = json!({"profile_id":"aa", "status":"confirmed", "state":state});
            assert_eq!(
                mark_view(&later, "aa", &Shelf::ListenLater, action)?["later"],
                label
            );
        }
        let pending = json!({"profile_id":"aa", "status":"confirmed", "state":1});
        assert!(mark_view(&pending, "aa", &Shelf::ListenLater, Action::Played).is_err());
        Ok(())
    }
}
