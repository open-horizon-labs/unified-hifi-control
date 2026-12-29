//! In-process operations for native companions. No HTTP listener or shadow player state.
//! Keep the provider handlers and their refusal paths common to every host.
use crate::adapters::{
    lms::{LmsPlayTarget, LmsSearchResultType},
    musicassistant,
};
use crate::bus::{PlaybackState, Zone};
use crate::mcp::{
    capabilities::{support, Capability, Support},
    refs::{RefTarget, RoonRefTarget},
    routing::ZoneTarget,
    tools::{devices, library, queue, transport},
};
use crate::standalone::StandaloneEngine;
use anyhow::{anyhow, bail, ensure, Result};
use rust_mcp_sdk::schema::{schema_utils::CallToolError, CallToolResult, ContentBlock};
use serde::Deserialize;
use serde_json::{json, Value};

mod collection;
mod direct;
mod history;
mod hqp;
pub(crate) mod memory;
pub(crate) mod performance;
pub use performance::ExpectedLineup;
mod playing;
mod volume;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
pub enum Request {
    Rooms,
    RefreshRoon,
    RoonConnection,
    RetryRoonRegistration,
    LibraryStatus,
    Volume {
        room: String,
        steps: i32,
        #[serde(rename = "outputID")]
        output_id: Option<String>,
        #[serde(rename = "expectedVolume")]
        expected_volume: Option<f32>,
    },
    Artwork {
        room: String,
        key: String,
    },
    Details {
        room: String,
    },
    History {
        room: String,
    },
    Queue {
        room: String,
        offset: u32,
    },
    Catalog {
        room: String,
        profile: String,
        query: String,
    },
    PlayCatalog {
        room: String,
        profile: String,
        id: String,
        enqueue: bool,
        expected: Option<ExpectedLineup>,
    },
    FavoriteCurrent {
        room: String,
        #[serde(default)]
        profile: String,
        track: Value,
        action: collection::Action,
    },
    Mark {
        room: String,
        profile: String,
        id: String,
        shelf: Shelf,
        action: collection::Action,
    },
    Profiles {
        room: String,
    },
    Albums {
        room: String,
        profile: String,
        shelf: Shelf,
        offset: u32,
    },
    Search {
        room: String,
        query: String,
    },
    Discovery {
        room: String,
        offset: Option<usize>,
    },
    Play {
        room: String,
        id: String,
        enqueue: bool,
        expected: Option<ExpectedLineup>,
    },
    Control {
        room: String,
        action: Control,
    },
    HqpLink {
        room: String,
        target: Option<String>,
        #[serde(deserialize_with = "Option::deserialize")]
        instance: Option<String>,
    },
    HqpStatus {
        room: String,
        target: String,
    },
    HqpProfiles {
        room: String,
        target: String,
    },
    HqpSet {
        room: String,
        target: String,
        setting: String,
        value: String,
    },
    HqpLoad {
        room: String,
        target: String,
        profile: String,
    },
    HqpControl {
        room: String,
        target: String,
        action: String,
        value: Option<f64>,
        track: Option<Value>,
    },
    Devices,
    Link {
        room: String,
        device: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Shelf {
    Favorites,
    ListenLater,
    Played,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Control {
    Play,
    Pause,
    Next,
    Previous,
    Seek { seconds: u32, track: Option<Value> },
}

fn payload(result: Result<CallToolResult, CallToolError>) -> Result<Value> {
    let mut result = result.map_err(|error| anyhow!("{error}"))?;
    if result.is_error == Some(true) {
        if let Some(ContentBlock::TextContent(text)) = result.content.first() {
            bail!("{}", text.text);
        }
        bail!("The player refused the request.");
    }
    Ok(result
        .structured_content
        .as_mut()
        .and_then(|v| v.get_mut("data"))
        .map(Value::take)
        .unwrap_or(Value::Null))
}

fn room_view(zone: Zone) -> Value {
    let target = ZoneTarget::classify(&zone.zone_id);
    let supported = |cap| matches!(support(target, cap), Support::Supported);
    let current = playing::track(&zone);
    let volume = zone
        .volume_control
        .as_ref()
        .filter(|v| v.max > v.min && v.step > 0.0);
    json!({
        "id":zone.zone_id, "name":zone.zone_name, "provider":zone.source,
        "state":zone.state, "playing":zone.state == PlaybackState::Playing, "current":current,
        "volume":volume.map(|v| v.value), "volumeScale":volume.map(|v| v.scale),
        "volumeMin":volume.map(|v| v.min), "volumeMax":volume.map(|v| v.max),
        "volumeStep":volume.map(|v| v.step), "outputID":volume.and_then(|v| v.output_id.as_deref()),
        "seekPosition":zone.now_playing.as_ref().and_then(|song| song.seek_position),
        "canSeek":zone.is_seekable && supported(Capability::Seek),
        "canReadQueue":supported(Capability::QueueRead),
        "canSearch":supported(Capability::Search), "canQueue":supported(Capability::PlayByRef),
        "canSkip":supported(Capability::TransportSkip),
    })
}

async fn queue_page(state: &crate::api::AppState, room: &str, offset: u32) -> Result<Value> {
    let args = json!({"zone_id":room, "offset":offset});
    // Only native Roon and LMS have paged MCP reads. Use the same registered
    // adapter for the other two, without changing the public tool contract.
    let extension = room.starts_with("roon:") && !state.aggregator.phone_direct();
    let data = if extension || room.starts_with("musicassistant:") {
        let provider = if extension { "roon" } else { "musicassistant" };
        state
            .adapter_registry
            .library_content(provider, "queue_read", &args)
            .await?
    } else {
        payload(queue::handle_queue(state, serde_json::from_value(args)?).await)?
    };
    let rows = data["items"]
        .as_array()
        .ok_or_else(|| anyhow!("No queue returned."))?;
    let end = u64::from(offset) + rows.len() as u64;
    let more = data["count"]
        .as_u64()
        .map_or_else(|| data["truncated"] == true, |count| end < count);
    let next = (more && !rows.is_empty()).then_some(end);
    let items: Vec<_> = rows
        .iter()
        .map(|row| {
            let media = &row["media_item"];
            let title = row["title"]
                .as_str()
                .or_else(|| media["name"].as_str())
                .or_else(|| row["name"].as_str())
                .unwrap_or("Untitled");
            let artist = row["artist"]
                .as_str()
                .or_else(|| media["artists"][0]["name"].as_str());
            let album = row["album"]
                .as_str()
                .or_else(|| media["album"]["name"].as_str());
            let duration = row["duration_seconds"]
                .as_f64()
                .or_else(|| row["duration"].as_f64());
            json!({"title":title,"artist":artist,"album":album,"duration":duration})
        })
        .collect();
    Ok(json!({"items":items,"next":next,"partial":more && rows.is_empty()}))
}

fn labels(value: &Value) -> Option<String> {
    let labels = value
        .as_array()?
        .iter()
        .filter_map(|v| v.as_str().or_else(|| v["name"].as_str()))
        .filter(|s| !s.trim().is_empty())
        .collect::<Vec<_>>();
    (!labels.is_empty()).then(|| labels.join(", "))
}

fn search_metadata(hit: &Value, title: &str, kind: Option<&str>) -> Value {
    let subtitle = hit["subtitle"].as_str().unwrap_or_default();
    let (label, credit) = [("Album by ", "album"), ("Track by ", "track")]
        .into_iter()
        .find_map(|(prefix, label)| {
            subtitle
                .strip_prefix(prefix)
                .map(|name| (Some(label), name))
        })
        .unwrap_or((None, subtitle));
    let artists = labels(&hit["artists"]);
    let artist = hit["artist"]
        .as_str()
        .or(artists.as_deref())
        .unwrap_or(credit);
    let album = hit["album"]
        .as_str()
        .or_else(|| hit["album"]["name"].as_str());
    let genre = hit["genre"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| labels(&hit["genres"]))
        .or_else(|| labels(&hit["metadata"]["genres"]));
    json!({
        "title":title, "artist":artist, "album":album, "genre":genre,
        "kind":kind.or_else(|| hit["kind"].as_str()).or(label),
        "duration":hit["duration"].as_f64().or_else(|| hit["duration_seconds"].as_f64()),
        "trackNumber":hit["track_number"].as_u64(), "discNumber":hit["disc_number"].as_u64(),
    })
}

fn search_hit(room: &str, hit: &Value) -> Option<Value> {
    // A navigation path, title or position isn't an exact play target.
    let token = hit["ref"].as_str().filter(|s| !s.trim().is_empty())?;
    // Roon can give an album both a play action and children. Don't let
    // that masquerade as a recording just because the titles match.
    let kind = (room.starts_with("roon:") && hit["path"].is_string()).then_some("collection");
    let mut row = search_metadata(hit, hit["title"].as_str()?, kind);
    row["id"] = format!("{room}|{token}").into();
    Some(row)
}

async fn discovery(
    state: &crate::api::AppState,
    room: &str,
    offset: Option<usize>,
) -> Result<Value> {
    ensure!(
        matches!(ZoneTarget::classify(room), ZoneTarget::Roon),
        "Choose a Roon room."
    );
    if state.aggregator.phone_direct() {
        return direct::discovery(state, room, offset).await;
    }
    let page = state
        .adapter_registry
        .library_content(
            "roon",
            "discovery_tracks",
            &json!({"zone_id":room, "offset":offset}),
        )
        .await?;
    let tracks = roon_selections(state, room, &page, true).await?;
    Ok(json!({"offset":page["offset"],"total":page["total"],
              "consumed":page["consumed"],"tracks":tracks}))
}

// Ungrouped artist hits carry an album count instead of a credit.
fn roon_album_count(subtitle: &str) -> Option<u64> {
    let (count, unit) = subtitle.trim().split_once(' ')?;
    if unit.eq_ignore_ascii_case("album") || unit.eq_ignore_ascii_case("albums") {
        count.parse().ok()
    } else {
        None
    }
}

async fn roon_selections(
    state: &crate::api::AppState,
    room: &str,
    page: &Value,
    tracks_only: bool,
) -> Result<Vec<Value>> {
    let session = page["session_key"]
        .as_str()
        .ok_or_else(|| anyhow!("Missing Roon session."))?;
    let group = page["group"].as_str();
    let mut tracks = Vec::new();
    for hit in page["items"]
        .as_array()
        .ok_or_else(|| anyhow!("Missing Roon tracks."))?
    {
        if hit["playable"] != true || (tracks_only && hit["navigable"] != false) {
            continue;
        }
        let key = hit["item_key"].as_str().filter(|key| !key.is_empty());
        let (Some(key), Some(title)) = (key, hit["title"].as_str()) else {
            continue;
        };
        let albums = hit["subtitle"].as_str().and_then(roon_album_count);
        let kind = match group {
            _ if tracks_only => Some("track"),
            Some("Artists") | None if albums == Some(0) => continue,
            Some("Artists") => Some("artist"),
            None if albums.is_some() => Some("artist"),
            Some("Albums") => Some("album"),
            _ if hit["navigable"] == true => Some("collection"),
            Some("Tracks") => Some("track"),
            Some(_) => Some("collection"),
            None => None,
        };
        // A title-only re-walk could play a different version. On expiration
        // require a fresh selection instead of guessing which row it was.
        let token = state
            .mcp_refs
            .mint(RefTarget::Roon {
                target: RoonRefTarget {
                    item_key: key.into(),
                    multi_session_key: session.into(),
                    trail: Vec::new(),
                    location: None,
                },
                title: title.into(),
            })
            .await;
        let mut track = search_metadata(hit, title, kind);
        if kind == Some("artist") {
            track["artist"] = "".into();
        }
        track["id"] = format!("{room}|{token}").into();
        tracks.push(track);
    }
    Ok(tracks)
}

async fn search(state: &crate::api::AppState, room: &str, query: String) -> Result<Value> {
    ensure!(!query.trim().is_empty(), "Enter a search term.");
    // Keep structured provider fields before the MCP display projection collapses
    // them to a subtitle. Use the same mintability rules and play-ref handler.
    let mut rows = Vec::new();
    match ZoneTarget::classify(room) {
        ZoneTarget::Roon if state.aggregator.phone_direct() => {
            return direct::search(state, room, &query).await;
        }
        ZoneTarget::Roon => {
            let pages = state
                .adapter_registry
                .library_content(
                    "roon",
                    "library_matches",
                    &json!({"zone_id":room,"query":query}),
                )
                .await?;
            for page in pages
                .as_array()
                .ok_or_else(|| anyhow!("Missing Roon search results."))?
            {
                rows.extend(roon_selections(state, room, page, false).await?);
            }
        }
        ZoneTarget::Lms => {
            let hits = state
                .adapter_registry
                .library_content(
                    "lms",
                    "library_matches",
                    &json!({"zone_id":room,"query":query}),
                )
                .await?;
            for hit in serde_json::from_value::<Vec<crate::adapters::lms::LmsSearchResult>>(hits)? {
                let Some(target) = LmsPlayTarget::mintable(&hit) else {
                    continue;
                };
                let kind = match hit.result_type {
                    LmsSearchResultType::Track => "track",
                    LmsSearchResultType::Album => "album",
                    LmsSearchResultType::Artist => "artist",
                };
                let token = state
                    .mcp_refs
                    .mint(RefTarget::Lms {
                        target,
                        title: hit.title.clone(),
                    })
                    .await;
                rows.push(json!({
                    "id":format!("{room}|{token}"), "kind":kind, "title":hit.title,
                    "artist":hit.artist.unwrap_or_default(), "album":hit.album,
                }));
            }
        }
        ZoneTarget::MusicAssistant => {
            let groups = state.musicassistant.search_groups(&query).await?;
            for (kind, hit, uri) in musicassistant::search_items(&groups) {
                let Some(title) = hit["name"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| hit["title"].as_str())
                else {
                    continue;
                };
                let token = state
                    .mcp_refs
                    .mint(RefTarget::MusicAssistant {
                        uri: uri.into(),
                        title: title.into(),
                    })
                    .await;
                let mut row = search_metadata(hit, title, Some(kind));
                row["id"] = format!("{room}|{token}").into();
                rows.push(row);
            }
        }
        _ => {
            let results = payload(
                library::handle_search(
                    state,
                    library::HifiSearchTool {
                        query,
                        zone_id: Some(room.into()),
                        source: None,
                        mode: None,
                        profile_id: None,
                    },
                )
                .await,
            )?;
            let hits = results
                .as_array()
                .ok_or_else(|| anyhow!("Unexpected search response."))?;
            rows.extend(hits.iter().filter_map(|hit| search_hit(room, hit)));
        }
    }
    Ok(Value::Array(rows))
}

/// Hosts with their own listening store (notably iOS) must not acquire a second
/// persistent journal just by refreshing their room list.
pub async fn companion_request(engine: &StandaloneEngine, request: Value) -> Result<Value> {
    match request["op"].as_str() {
        // A set nests several provider operations. Only pay for that large
        // future on a DJ request, not on every refresh, tap or artwork read.
        Some("cue") => Box::pin(performance::dispatch(engine, request)).await,
        Some("useDirectRoon" | "directRoonListener") => {
            engine.state().roon.direct_choice(request).await?;
            Ok(json!({}))
        }
        Some("journal" | "clearJournal" | "feedback" | "mix") => {
            ensure!(engine.journal_enabled, "Listening history is disabled.");
            memory::dispatch(engine, request).await
        }
        _ => dispatch(engine, serde_json::from_value(request)?).await,
    }
}

pub async fn dispatch(engine: &StandaloneEngine, request: Request) -> Result<Value> {
    let state = engine.state();
    let room = match &request {
        Request::Rooms => {
            let rooms = engine.rooms().await;
            if engine.journal_enabled {
                memory::observe(engine, &rooms);
            }
            return Ok(hqp::rooms(engine, rooms).await);
        }
        Request::RoonConnection if engine.roon_issue.is_some() => {
            return Ok(
                json!({"state":"offline","extension":crate::adapters::roon::PHONE_EXTENSION_NAME}),
            );
        }
        Request::RoonConnection => return Ok(state.roon.phone_connection().await),
        Request::LibraryStatus => return Ok(json!(engine.roon_library_status().await)),
        Request::RetryRoonRegistration => {
            state.roon.retry_registration().await?;
            return Ok(Value::Null);
        }
        Request::RefreshRoon => {
            if engine.roon_issue.is_some() {
                return Ok(json!("offline"));
            }
            return Ok(json!(state.roon.refresh_rooms().await?));
        }
        Request::Devices => return Ok(crate::api::devices::device_inventory(state).await),
        Request::HqpLink { .. }
        | Request::HqpStatus { .. }
        | Request::HqpProfiles { .. }
        | Request::HqpSet { .. }
        | Request::HqpLoad { .. }
        | Request::HqpControl { .. } => return hqp::run(engine, request).await,
        Request::Link { room, .. }
        | Request::Volume { room, .. }
        | Request::Artwork { room, .. }
        | Request::Details { room }
        | Request::History { room }
        | Request::Queue { room, .. }
        | Request::Catalog { room, .. }
        | Request::PlayCatalog { room, .. }
        | Request::FavoriteCurrent { room, .. }
        | Request::Mark { room, .. }
        | Request::Profiles { room }
        | Request::Albums { room, .. }
        | Request::Search { room, .. }
        | Request::Discovery { room, .. }
        | Request::Play { room, .. }
        | Request::Control { room, .. } => room,
    };
    let zone = state
        .aggregator
        .get_zone(room)
        .await
        .ok_or_else(|| anyhow!("The pinned room is no longer available."))?;
    match request {
        Request::Volume {
            steps,
            output_id,
            expected_volume,
            ..
        } => {
            ensure!(
                zone.volume_control
                    .as_ref()
                    .and_then(|v| v.output_id.as_ref())
                    == output_id.as_ref(),
                "The volume output changed. Check the room and try again."
            );
            if let Some(expected) = expected_volume {
                ensure!(
                    zone.volume_control
                        .as_ref()
                        .is_some_and(|v| v.value == expected),
                    "The volume changed. Check the current level and try again."
                );
            }
            volume::adjust(state, &zone, steps).await
        }
        Request::Artwork { key, .. } => playing::artwork(state, &zone, &key).await,
        Request::Details { .. } => playing::details(state, &zone).await,
        Request::History { room } => history::read(state, &room).await,
        Request::Queue { room, offset } => queue_page(state, &room, offset).await,
        Request::Profiles { room } => collection::profiles(state, &room).await,
        Request::Albums {
            room,
            profile,
            shelf,
            offset,
        } => collection::albums(state, &room, &profile, shelf, offset).await,
        Request::Catalog {
            room,
            profile,
            query,
        } => collection::catalog(state, &room, &profile, &query).await,
        Request::PlayCatalog {
            room,
            profile,
            id,
            enqueue,
            expected,
        } => {
            if let Some(expected) = expected {
                Box::pin(expected.check(engine, &room)).await?;
            }
            collection::play(state, &room, &profile, &id, enqueue).await
        }
        Request::FavoriteCurrent {
            profile,
            track,
            action,
            ..
        } => {
            playing::check_recording(&zone, Some(&track))?;
            Box::pin(collection::favorite_current(
                state, zone, profile, track, action,
            ))
            .await
        }
        Request::Mark {
            room,
            profile,
            id,
            shelf,
            action,
        } => collection::mark(state, &room, &profile, &id, shelf, action).await,
        Request::Search { room, query } => search(state, &room, query).await,
        Request::Discovery { room, offset } => discovery(state, &room, offset).await,
        Request::Play {
            room,
            id,
            enqueue,
            expected,
        } => {
            if let Some(expected) = expected {
                Box::pin(expected.check(engine, &room)).await?;
            }
            if room.starts_with("roon:") && state.aggregator.phone_direct() {
                return direct::play(state, &room, &id, enqueue).await;
            }
            let token = id
                .strip_prefix(&room)
                .and_then(|id| id.strip_prefix('|'))
                .ok_or_else(|| anyhow!("Search again in the selected room."))?;
            payload(
                library::handle_play_ref(
                    state,
                    library::HifiPlayRefTool {
                        zone_id: room,
                        r#ref: token.to_owned(),
                        action: Some(if enqueue { "queue" } else { "play" }.into()),
                        kind: None,
                        profile_id: None,
                        album_ref: None,
                    },
                )
                .await,
            )
        }
        Request::Control { room, action } => {
            let (action, seconds) = match action {
                Control::Play => ("play", None),
                Control::Pause => ("pause", None),
                Control::Next => ("next", None),
                Control::Previous => ("previous", None),
                Control::Seek { seconds, track } => {
                    playing::check_recording(&zone, track.as_ref())?;
                    ensure!(zone.is_seekable, "This track is not seekable.");
                    ("seek", Some(seconds))
                }
            };
            let data = payload(
                transport::handle_control(
                    state,
                    transport::HifiControlTool {
                        zone_id: room,
                        action: action.into(),
                        value: None,
                        seconds,
                        minutes: None,
                        mode: None,
                        enabled: None,
                    },
                )
                .await,
            )?;
            ensure!(
                !matches!(data["status"].as_str(), Some("submitted" | "accepted")),
                "Roon did not confirm the command. Check the room before trying again."
            );
            Ok(data)
        }
        Request::Link { room, device } => {
            let args = serde_json::from_value(
                json!({"action": if device.is_some() {"link"} else {"unlink"},
                "zone_id":room, "device_id":device}),
            )?;
            payload(devices::handle_devices(state, args).await)
        }
        Request::Rooms
        | Request::HqpLink { .. }
        | Request::HqpStatus { .. }
        | Request::HqpProfiles { .. }
        | Request::HqpSet { .. }
        | Request::HqpLoad { .. }
        | Request::HqpControl { .. }
        | Request::RefreshRoon
        | Request::RoonConnection
        | Request::RetryRoonRegistration
        | Request::LibraryStatus
        | Request::Devices => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_preserves_metadata_without_turning_paths_into_play_targets() {
        let hit = json!({"title":"Blue","artist":"A - B","album":"Record","genre":"Jazz",
            "subtitle":"A - B - Record","kind":"track","duration":160,"ref":"token"});
        let view = search_hit("lms:room", &hit).unwrap();
        assert_eq!(view["id"], "lms:room|token");
        assert_eq!(view["artist"], "A - B");
        assert_eq!(view["album"], "Record");
        assert_eq!(view["genre"], "Jazz");
        assert_eq!(view["kind"], "track");
        assert_eq!(view["duration"].as_f64(), Some(160.0));
        let album = json!({"title":"Blue","subtitle":"Album by Singer","ref":"album"});
        let view = search_hit("roon:room", &album).unwrap();
        assert_eq!(view["kind"], "album");
        assert_eq!(view["artist"], "Singer");
        assert!(search_hit("roon:room", &json!({"title":"Blue","path":"p"})).is_none());
    }

    #[test]
    fn grouped_hits_keep_recording_fields_but_not_provider_uris() {
        let groups = json!({
            "tracks":[{"name":"Blue", "uri":"private://track/1",
                "artists":[{"name":"A"},{"name":"B"}], "album":{"name":"Record"},
                "metadata":{"genres":["Jazz","Vocal"]}}],
            "albums":[{"name":"Blue", "uri":"private://album/2"}]
        });
        let rows: Vec<_> = musicassistant::search_items(&groups)
            .map(|(kind, hit, _)| search_metadata(hit, "Blue", Some(kind)))
            .collect();
        assert_eq!(rows[0]["kind"], "track");
        assert_eq!(rows[0]["artist"], "A, B");
        assert_eq!(rows[0]["album"], "Record");
        assert_eq!(rows[0]["genre"], "Jazz, Vocal");
        assert_eq!(rows[1]["kind"], "album");
        assert!(!json!(rows).to_string().contains("private"));
    }
}
