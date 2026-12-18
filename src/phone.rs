//! Narrow, in-process surface for the iOS host. The phone never needs to bind a socket or
//! issue an MCP request over HTTP. Reuse the same handlers (including their refusal paths).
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
mod history;
mod hqp;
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
    Seek { seconds: u32 },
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
        "playing":zone.state == PlaybackState::Playing, "current":current,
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
    let mut args = json!({"zone_id":room});
    if offset != 0 {
        args["offset"] = offset.into();
    }
    let data = payload(queue::handle_queue(state, serde_json::from_value(args)?).await)?;
    let rows = data["items"]
        .as_array()
        .ok_or_else(|| anyhow!("No queue returned."))?;
    let end = u64::from(offset) + rows.len() as u64;
    let next = data["count"]
        .as_u64()
        .filter(|&count| end < count && !rows.is_empty())
        .map(|_| end);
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
    Ok(json!({"items":items,"next":next,
        "partial":data["count"].is_null() && (data["truncated"] == true ||
            data["queue"]["items"].as_u64().is_some_and(|count| count > end))}))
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
    let page = state
        .adapter_registry
        .library_content(
            "roon",
            "discovery_tracks",
            &json!({"zone_id":room, "offset":offset}),
        )
        .await?;
    let session = page["session_key"]
        .as_str()
        .ok_or_else(|| anyhow!("Missing Roon session."))?;
    let mut tracks = Vec::new();
    for hit in page["items"]
        .as_array()
        .ok_or_else(|| anyhow!("Missing Roon tracks."))?
    {
        if hit["playable"] != true || hit["navigable"] != false {
            continue;
        }
        let (Some(key), Some(title)) = (hit["item_key"].as_str(), hit["title"].as_str()) else {
            continue;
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
        let mut track = search_metadata(hit, title, Some("track"));
        track["id"] = format!("{room}|{token}").into();
        tracks.push(track);
    }
    Ok(json!({"offset":page["offset"],"total":page["total"],
              "consumed":page["consumed"],"tracks":tracks}))
}

async fn search(state: &crate::api::AppState, room: &str, query: String) -> Result<Value> {
    ensure!(!query.trim().is_empty(), "Enter a search term.");
    // Keep structured provider fields before the MCP display projection collapses
    // them to a subtitle. Use the same mintability rules and play-ref handler.
    let mut rows = Vec::new();
    match ZoneTarget::classify(room) {
        ZoneTarget::Lms => {
            for hit in state.lms.search(&query, Some(room), None).await? {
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

pub async fn dispatch(engine: &StandaloneEngine, request: Request) -> Result<Value> {
    let state = engine.state();
    let room = match &request {
        Request::Rooms => return Ok(hqp::rooms(engine).await),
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
            steps, output_id, ..
        } => {
            ensure!(
                zone.volume_control
                    .as_ref()
                    .and_then(|v| v.output_id.as_ref())
                    == output_id.as_ref(),
                "The volume output changed. Check the room and try again."
            );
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
        } => collection::play(state, &room, &profile, &id, enqueue).await,
        Request::Mark {
            room,
            profile,
            id,
            shelf,
            action,
        } => collection::mark(state, &room, &profile, &id, shelf, action).await,
        Request::Search { room, query } => search(state, &room, query).await,
        Request::Discovery { room, offset } => discovery(state, &room, offset).await,
        Request::Play { room, id, enqueue } => {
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
                Control::Seek { seconds } => {
                    ensure!(zone.is_seekable, "This track is not seekable.");
                    ("seek", Some(seconds))
                }
            };
            payload(
                transport::handle_control(
                    state,
                    transport::HifiControlTool {
                        zone_id: room,
                        action: action.into(),
                        value: None,
                        seconds,
                        mode: None,
                        enabled: None,
                    },
                )
                .await,
            )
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
