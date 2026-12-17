//! A single player-scoped recording snapshot for extended now playing.
use super::{lms_i64, lms_player_id, LmsAdapter};
use crate::bus::RepeatMode;
use anyhow::{anyhow, ensure, Context, Result};
use serde_json::{json, Value};
use std::sync::LazyLock;

// Slim::Control::Queries (Lyrion 9.1): a artist, A per-role names, l album,
// d duration, y year, G all genres (g is only one), c cover ID, w lyrics.
// No u/K/L: file URLs, remote artwork, and track-info links are not needed.
const STATUS_TAGS: &str = "tags:aAldyGcw";
const MAX_METADATA_BYTES: usize = 4096;
const MAX_LYRICS_BYTES: usize = 64 * 1024;

impl LmsAdapter {
    pub(super) async fn recording_content(&self, operation: &str, params: &Value) -> Result<Value> {
        ensure!(
            operation == "now_playing",
            "Unknown LMS recording operation"
        );
        let zone = params["zone_id"]
            .as_str()
            .context("Expected an LMS zone ID")?;
        let player = lms_player_id(zone, "zone_id")?;
        ensure!(
            !player.chars().any(|c| c.is_whitespace() || c.is_control()),
            "Expected an LMS player ID from hifi_zones"
        );

        // `- 1` selects only the current queue slot, not the first slot. This
        // also reads the player's current index, playback state and track tags
        // together; a later songinfo read could race a skip or stream change.
        let status = self
            .rpc
            .execute(
                Some(&player),
                vec![json!("status"), json!("-"), json!(1), json!(STATUS_TAGS)],
            )
            .await
            // An invalid upstream body can be included in the raw RPC error.
            .map_err(|_| anyhow!("Lyrion player status request failed"))?;
        recording(&status)
    }
}

fn recording(status: &Value) -> Result<Value> {
    ensure!(
        lms_i64(status.get("player_connected")) == Some(1),
        "Lyrion did not report a connected player"
    );
    let state = match status["mode"].as_str() {
        Some("play") if lms_i64(status.get("waitingToPlay")) == Some(1) => "loading",
        Some("play") => "playing",
        Some("pause") => "paused",
        // A stopped player can still report the selected queue entry. Do not
        // present its metadata as a recording being played.
        Some("stop") => return Ok(Value::Null),
        _ => return Err(anyhow!("Lyrion did not report a recognized playback state")),
    };
    let row = match status.get("playlist_loop") {
        None => return Ok(Value::Null),
        Some(rows) => match rows.as_array().map(Vec::as_slice) {
            Some([]) => return Ok(Value::Null),
            Some([row]) => row,
            _ => {
                return Err(anyhow!(
                    "Lyrion did not return a single current queue entry"
                ))
            }
        },
    };
    let index = lms_i64(status.get("playlist_cur_index")).filter(|i| *i >= 0);
    ensure!(
        index.is_some() && index == lms_i64(row.get("playlist index")),
        "Lyrion did not identify the returned queue entry as current"
    );
    let Some(title) = display_text(&row["title"]) else {
        // A stream can use a source URL instead of having display metadata.
        return Ok(Value::Null);
    };
    let artist = display_text(&row["artist"]).unwrap_or_default();
    let album = display_text(&row["album"]).unwrap_or_default();
    let title_line = display_line(title);
    let artist_line = display_line(artist);
    let length = seconds(&status["duration"])
        .or_else(|| seconds(&row["duration"]))
        .unwrap_or(Value::Null);
    let genres: Vec<_> = display_text(&row["genres"])
        .into_iter()
        .flat_map(|genres| genres.split(", "))
        .filter_map(|genre| checked_text(genre, MAX_METADATA_BYTES))
        .collect();

    let mut out = json!({
        "title": title,
        "artist": artist,
        "album": album,
        "one_line": {"line1": display_line(&format!("{title} - {artist}"))},
        "two_line": {"line1": title_line, "line2": artist_line},
        "three_line": {"line1": title_line, "line2": artist_line, "line3": display_line(album)},
        "length": length,
        "duration_seconds": length,
        "seek_position": seconds(&status["time"]),
        "year": lms_i64(row.get("year")).filter(|year| *year > 0),
        "label": Value::Null, // Lyrion's track tag map does not expose a label.
        "genres": genres,
        "credits": credits(row),
        "state": state,
        "repeat_mode": match lms_i64(status.get("playlist repeat")) {
            Some(0) => Some(RepeatMode::Off),
            Some(1) => Some(RepeatMode::One),
            Some(2) => Some(RepeatMode::All),
            _ => None,
        },
        "shuffle": match lms_i64(status.get("playlist shuffle")) {
            Some(0) => Some(false),
            Some(1 | 2) => Some(true),
            _ => None,
        },
        "is_seek_allowed": lms_i64(status.get("can_seek")) == Some(1),
    });
    if let Some(key) = cover_key(&row["coverid"]) {
        out["image_key"] = key;
    }
    if state != "loading" {
        if let Some(lyrics) = lyrics(&row["lyrics"]) {
            out["lyrics"] = lyrics;
        }
    }
    Ok(out)
}

fn seconds(value: &Value) -> Option<Value> {
    let n = value
        .as_f64()
        .or_else(|| value.as_str()?.parse::<f64>().ok())?;
    if !n.is_finite() || n < 0.0 {
        return None;
    }
    Some(if n.fract() == 0.0 && n < u64::MAX as f64 {
        json!(n as u64)
    } else {
        json!(n)
    })
}

fn display_text(value: &Value) -> Option<&str> {
    checked_text(value.as_str()?.trim(), MAX_METADATA_BYTES)
}

// LMS can use a URL or a pathname as the fallback display title for an untagged
// source. Keep those out of metadata even when the source calls them a title.
fn checked_text(text: &str, limit: usize) -> Option<&str> {
    if text.len() > limit {
        return None;
    }
    let trimmed = text.trim();
    (!trimmed.is_empty()
        && !trimmed.contains("://")
        && !trimmed.starts_with(['/', '\\'])
        && !trimmed
            .get(..5)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file:"))
        && !trimmed
            .get(1..3)
            .is_some_and(|prefix| matches!(prefix, ":/" | ":\\")))
    .then_some(text)
}

fn display_line(text: &str) -> std::borrow::Cow<'_, str> {
    if text.encode_utf16().take(257).count() <= 256 {
        return text.into();
    }
    let mut remaining = 253;
    let end = text.char_indices().find_map(|(index, c)| {
        if c.len_utf16() > remaining {
            Some(index)
        } else {
            remaining -= c.len_utf16();
            None
        }
    });
    format!("{}...", &text[..end.unwrap_or(text.len())]).into()
}

fn credits(row: &Value) -> Vec<Value> {
    let main = display_text(&row["trackartist"]).or_else(|| display_text(&row["artist"]));
    // These are the DJ credit types, not the similarly named LMS role IDs.
    // LMS flattens each role to one comma-joined string, which cannot be safely
    // split (artist names can contain a comma). Album artist has no matching
    // track performer role, so don't guess a role number for it.
    [
        (display_text(&row["composer"]), Some(1)),
        (display_text(&row["conductor"]), Some(2)),
        (main, Some(3)),
        (display_text(&row["band"]), Some(5)),
        (
            display_text(&row["albumartist"]).filter(|name| Some(*name) != main),
            None,
        ),
    ]
    .into_iter()
    .filter_map(|(name, role)| Some(json!({"name": name?, "role": role})))
    .collect()
}

fn cover_key(value: &Value) -> Option<Value> {
    if let Some(key) = value.as_str() {
        return (!key.is_empty()
            && key.len() <= 128
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
        .then(|| json!(key));
    }
    lms_i64(Some(value))
        .filter(|id| *id > 0)
        .map(|id| json!(id.to_string()))
}

fn lyrics(value: &Value) -> Option<Value> {
    static TIMED_LINE: LazyLock<Option<regex::Regex>> = LazyLock::new(|| {
        regex::Regex::new(r"(?m)^[ \t]*\[[0-9]{1,3}:[0-5][0-9](?:[.:][0-9]{1,3})?\]").ok()
    });
    let text = checked_text(value.as_str()?, MAX_LYRICS_BYTES)?;
    Some(
        if TIMED_LINE
            .as_ref()
            .is_some_and(|timing| timing.is_match(text))
        {
            json!({"lrc": text})
        } else {
            json!({"text": text})
        },
    )
}
