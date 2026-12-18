use super::payload;
use crate::{
    api::AppState,
    bus::{NowPlaying, Zone},
    mcp::{routing::ZoneTarget, tools::zones},
};
use anyhow::{ensure, Context, Result};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::time::{timeout, Duration};

// Match the remote source ceiling in api::AppState before expanding bytes for the phone.
const MAX_SOURCE_BYTES: usize = 10 * 1024 * 1024;

fn image_key(zone: &Zone) -> Option<&str> {
    let key = zone.now_playing.as_ref()?.image_key.as_deref()?;
    match ZoneTarget::classify(&zone.zone_id) {
        ZoneTarget::Upnp | ZoneTarget::Unprefixed | ZoneTarget::Unknown => None,
        _ if key.trim().is_empty() => None,
        _ => Some(key),
    }
}

// Some providers use signed URLs. Only this room-scoped digest goes into listening history.
fn artwork_token(zone: &Zone, key: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(zone.zone_id.as_bytes());
    digest.update([0]);
    digest.update(key.as_bytes());
    URL_SAFE_NO_PAD.encode(digest.finalize())
}

fn requested_image<'a>(zone: &'a Zone, token: &str) -> Option<&'a str> {
    image_key(zone).filter(|key| artwork_token(zone, key) == token)
}

/// Compare the room sample the user saw, not later catalog enrichment. For
/// HQPlayer the cover key also incorporates the daemon's track ID.
pub(super) fn check_recording(zone: &Zone, expected: Option<&Value>) -> Result<()> {
    let Some(expected) = expected else {
        return Ok(());
    };
    ensure!(
        zone.now_playing.as_ref().is_some_and(|song| {
            expected["title"] == song.title
                && expected["artist"] == song.artist
                && expected["album"] == song.album
                && expected["duration"].as_f64() == song.duration
                && expected["artworkKey"].as_str()
                    == image_key(zone)
                        .map(|key| artwork_token(zone, key))
                        .as_deref()
        }),
        "The track changed. Check what’s playing and try again."
    );
    Ok(())
}

pub(super) async fn artwork(state: &AppState, zone: &Zone, key: &str) -> Result<Value> {
    let Some(source) = requested_image(zone, key) else {
        return Ok(Value::Null);
    };
    // An unresponsive artwork host must not hold the phone's request queue indefinitely.
    // Match the other bounded artwork lane and never send a provider URL in a failure.
    let Ok(Ok(image)) = timeout(
        Duration::from_secs(10),
        state.get_image_bounded(&zone.zone_id, source, MAX_SOURCE_BYTES),
    )
    .await
    else {
        return Ok(Value::Null);
    };
    // HQPlayer serves the current cover rather than a resource identified by its key.
    let latest = state.aggregator.get_zone(&zone.zone_id).await;
    if latest.as_ref().and_then(image_key) != Some(source) || image.data.is_empty() {
        return Ok(Value::Null);
    }
    Ok(Value::String(STANDARD.encode(image.data)))
}

pub(super) fn track(zone: &Zone) -> Value {
    let Some(song) = &zone.now_playing else {
        return Value::Null;
    };
    let metadata = song.metadata.as_ref();
    let mut result = json!({
        "id":"", "title":song.title, "artist":song.artist, "album":song.album,
        "duration":song.duration,
        "genre":metadata.and_then(|m| m.genre.as_deref()),
        "composer":metadata.and_then(|m| m.composer.as_deref()),
        "format":metadata.and_then(|m| m.format.as_deref()),
        "sampleRate":metadata.and_then(|m| m.sample_rate),
        "bitDepth":metadata.and_then(|m| m.bit_depth),
        "bitrate":metadata.and_then(|m| m.bitrate),
        "trackNumber":metadata.and_then(|m| m.track_number),
        "discNumber":metadata.and_then(|m| m.disc_number),
    });
    if let Some(key) = image_key(zone) {
        result["artworkKey"] = Value::String(artwork_token(zone, key));
    }
    result
}

// Native playback joins distinct names with " / ". Order can differ, but a shared
// collaborator isn't enough: both lists must contain the same complete names.
fn same_artists(a: &str, b: &str) -> bool {
    let contains_all = |list: &str, names: &str| {
        names.split(" / ").all(|name| {
            list.split(" / ")
                .any(|other| name.trim().eq_ignore_ascii_case(other.trim()))
        })
    };
    contains_all(a, b) && contains_all(b, a)
}

fn matches_native(song: &NowPlaying, native: &Value) -> bool {
    // Roon's extension publishes three display lines and integer seconds. Native metadata
    // includes unabridged fields and fractional seconds for the current movement.
    let matches = |field: &str, line: &str, expected: &str| {
        [native.get(field), native["three_line"].get(line)]
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|s| s.trim().eq_ignore_ascii_case(expected.trim()))
    };
    // Extension artwork tokens and native broker image keys are unrelated. Compare
    // the recording instead; the extension key still guards the read in details().
    let duration = song.duration.zip(native["duration_seconds"].as_f64());
    let enough_detail = match (song.artist.trim(), song.album.trim()) {
        ("", "") => false,
        ("", _) | (_, "") => duration.is_some_and(|(seconds, _)| seconds > 0.0),
        _ => true,
    };
    enough_detail
        && !song.title.trim().is_empty()
        && matches("title", "line1", &song.title)
        && matches("album", "line3", &song.album)
        && duration.is_none_or(|(expected, actual)| (expected - actual).abs() < 1.0)
        && (matches("artist", "line2", &song.artist)
            || native["artist"]
                .as_str()
                .is_some_and(|names| same_artists(&song.artist, names)))
}

fn details_view(zone: &Zone, native: Option<Value>) -> Result<Value> {
    let song = zone
        .now_playing
        .as_ref()
        .context("No track in this room.")?;
    let mut view = json!({
        "year":null, "label":null, "genres":[], "credits":[],
        "lyrics":null, "lyricsUnavailable":null, "hasRoonDetails":false
    });
    view["track"] = track(zone);
    let reason = match native.filter(|data| !data.is_null()) {
        None if ZoneTarget::classify(&zone.zone_id) == ZoneTarget::Roon => {
            "No track details from Roon yet. Try again in a moment."
        }
        None => "This player doesn’t share lyrics with HiPhi DJ.",
        Some(data) if !matches_native(song, &data) => {
            "I couldn’t match Roon’s details to this track. Try again in a moment."
        }
        Some(mut data) => {
            view["hasRoonDetails"] = true.into();
            for field in ["year", "label", "genres", "credits", "lyrics"] {
                if let Some(value) = data.get_mut(field) {
                    view[field] = value.take();
                }
            }
            if view["track"]["genre"].is_null() {
                view["track"]["genre"] = view["genres"][0].clone();
            }
            if view["track"]["duration"].is_null() {
                view["track"]["duration"] = data["duration_seconds"].take();
            }
            if !view["lyrics"].is_null() {
                return Ok(view);
            }
            "Roon didn’t send lyrics for this track."
        }
    };
    view["lyricsUnavailable"] = reason.into();
    Ok(view)
}

pub(super) async fn details(state: &AppState, zone: &Zone) -> Result<Value> {
    if ZoneTarget::classify(&zone.zone_id) != ZoneTarget::Roon {
        return details_view(zone, None);
    }
    let song = zone
        .now_playing
        .as_ref()
        .context("No track in this room.")?;
    let native = payload(
        zones::handle_now_playing(
            state,
            zones::HifiNowPlayingTool {
                zone_id: zone.zone_id.clone(),
                extended: Some(true),
            },
        )
        .await,
    );
    // The native reader guards its own graph. The extension can still advance independently.
    let latest = state.aggregator.get_zone(&zone.zone_id).await;
    ensure!(
        latest
            .as_ref()
            .and_then(|z| z.now_playing.as_ref())
            .is_some_and(|now| {
                now.title == song.title
                    && now.artist == song.artist
                    && now.album == song.album
                    && now.image_key == song.image_key
                    && now.duration == song.duration
            }),
        "The track changed. Open its details again."
    );
    details_view(zone, native.ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room() -> Zone {
        serde_json::from_value(json!({
            "zone_id":"roon:kitchen", "zone_name":"Kitchen", "source":"roon",
            "state":"playing", "last_updated":1, "is_controllable":true, "is_seekable":true,
            "is_play_allowed":false, "is_pause_allowed":true, "is_next_allowed":true,
            "is_previous_allowed":true,
            "now_playing":{
                "title":"Blue", "artist":"A Singer", "album":"Morning", "duration":190,
                "seek_position":10, "image_key":"cover", "metadata":{"format":"FLAC", "sample_rate":96000}
            }
        }))
        .unwrap()
    }

    #[test]
    fn history_and_artwork_requests_never_use_a_provider_url_as_a_token() {
        let mut zone = room();
        zone.zone_id = "openhome:desk".into();
        zone.source = "openhome".into();
        let url = "http://music.local/cover?token=private";
        zone.now_playing.as_mut().unwrap().image_key = Some(url.into());
        let song = track(&zone);
        assert!(!song.to_string().contains("private"));
        let token = song["artworkKey"].as_str().unwrap();
        assert_eq!(requested_image(&zone, url), None);
        assert_eq!(requested_image(&zone, token), Some(url));
        zone.now_playing.as_mut().unwrap().seek_position = Some(45.0);
        assert_eq!(track(&zone), song);
        zone.zone_id = "openhome:other".into();
        assert_eq!(requested_image(&zone, token), None);
        zone.zone_id = "openhome:desk".into();
        zone.now_playing.as_mut().unwrap().image_key = Some("next".into());
        assert_eq!(requested_image(&zone, token), None);
        zone.now_playing = None;
        assert!(track(&zone).is_null());
        assert_eq!(requested_image(&zone, token), None);
    }

    #[test]
    fn album_and_lyrics_belong_only_to_the_current_recording() {
        let zone = room();
        let native = json!({
            "title":"Blue", "artist":"A Singer", "album":"Morning", "duration_seconds":190.4,
            "year":1998, "genres":["Soul"], "label":"Records", "image_key":"broker-art",
            "credits":[{"name":"A Singer", "role":2}],
            "lyrics":{"lrc":"[00:11]First line", "author":"Writer"}
        });
        let view = details_view(&zone, Some(native.clone())).unwrap();
        assert_eq!(view["lyrics"], native["lyrics"]);
        assert_eq!(view["track"]["artworkKey"], track(&zone)["artworkKey"]);
        assert_eq!(view["credits"], native["credits"]);
        assert_eq!(view["year"], 1998);
        assert_eq!(view["track"]["genre"], "Soul");
        assert!(view["lyricsUnavailable"].is_null());
        let mut instrumental = native.clone();
        instrumental.as_object_mut().unwrap().remove("lyrics");
        let view = details_view(&zone, Some(instrumental)).unwrap();
        assert_eq!(view["label"], "Records");
        assert_eq!(view["hasRoonDetails"], true);
        assert_eq!(view["genres"], native["genres"]);
        assert_eq!(
            view["lyricsUnavailable"],
            "Roon didn’t send lyrics for this track."
        );
        for (field, other) in [
            ("title", json!("Red")),
            ("artist", json!("Another Singer")),
            ("album", json!("Morning (Live)")),
            ("duration_seconds", json!(210)),
        ] {
            let mut stale = native.clone();
            stale[field] = other;
            let view = details_view(&zone, Some(stale)).unwrap();
            assert!(view["lyrics"].is_null(), "{field}");
            assert!(view["year"].is_null());
            assert_eq!(view["hasRoonDetails"], false);
            assert_eq!(
                view["lyricsUnavailable"],
                "I couldn’t match Roon’s details to this track. Try again in a moment."
            );
        }
    }

    #[test]
    fn reordered_performers_are_not_a_different_recording_but_changed_names_are() {
        let mut zone = room();
        zone.now_playing.as_mut().unwrap().artist = "A Singer / The Trio".into();
        let mut native = json!({
            "title":"Blue", "artist":"The Trio / A Singer", "album":"Morning",
            "duration_seconds":190.4, "lyrics":{"text":"First line"}
        });
        let view = details_view(&zone, Some(native.clone())).unwrap();
        assert_eq!(view["lyrics"]["text"], "First line");
        for other in ["The Trio / Another Singer", "A Singer", ""] {
            native["artist"] = json!(other);
            let view = details_view(&zone, Some(native.clone())).unwrap();
            assert!(view["lyrics"].is_null(), "{other}");
        }
    }

    #[test]
    fn sparse_names_need_more_than_a_title_or_shared_cover() {
        let mut zone = room();
        let song = zone.now_playing.as_mut().unwrap();
        song.artist.clear();
        let mut native = json!({
            "title":"Blue", "artist":"", "album":"Morning", "image_key":"cover",
            "duration_seconds":190.4, "lyrics":{"text":"First line"}
        });
        assert!(matches_native(song, &native));
        native["duration_seconds"] = Value::Null;
        assert!(!matches_native(song, &native));
        song.album.clear();
        native["album"] = json!("");
        native["duration_seconds"] = json!(190.4);
        assert!(!matches_native(song, &native));
    }

    #[test]
    fn local_track_details_survive_without_a_native_session() {
        let view = details_view(&room(), None).unwrap();
        let idle = details_view(&room(), Some(Value::Null)).unwrap();
        assert_eq!(idle["lyricsUnavailable"], view["lyricsUnavailable"]);
        assert_eq!(view["track"]["duration"], 190.0);
        assert_eq!(view["track"]["format"], "FLAC");
        assert_eq!(view["track"]["sampleRate"], 96000);
        assert!(view["lyrics"].is_null());
        assert!(view["lyricsUnavailable"].is_string());
        assert_eq!(view["genres"], json!([]));
    }
}
