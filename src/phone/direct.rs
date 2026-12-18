//! Standalone search and discovery while waiting for extension approval.
//! Play uses the exact same sealed, session-bound media refs as Library.
use super::{collection, labels, payload};
use crate::{api::AppState, music_actions};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

fn listener<'a>(profiles: &'a Value, selected: Option<&str>) -> Result<&'a str> {
    let profiles = profiles.as_array().context("Missing Roon listeners.")?;
    let profile = match (selected, profiles.as_slice()) {
        (None | Some(""), [only]) => Some(only),
        (Some(id), rows) => rows.iter().find(|p| p["id"] == id),
        _ => None,
    };
    profile
        .and_then(|p| p["id"].as_str())
        .filter(|id| !id.is_empty())
        .context("Choose a Roon listener in Library.")
}

async fn profile(state: &AppState, room: &str) -> Result<String> {
    let profiles = collection::profiles(state, room).await?;
    ensure!(
        state.roon.phone_direct().await,
        "The Roon connection changed. Select the music again."
    );
    let selected = state.roon.direct_listener().await;
    let id = listener(&profiles, selected.as_deref())?;
    Ok(id.to_owned())
}

fn hit(room: &str, profile: &str, kind: &str, row: &Value) -> Result<Value> {
    let album = &row["Album"];
    let mut hit = collection::media(room, profile, kind, row, album)?;
    hit["genre"] = json!(labels(&row["Genres"]).or_else(|| labels(&album["Genres"])));
    hit["duration"] = json!(row["LengthSeconds"].as_f64());
    hit["trackNumber"] = json!(row["TrackNumber"].as_u64());
    hit["discNumber"] = json!(row["MediaNumber"].as_u64());
    Ok(hit)
}

fn search_rows(data: &Value, room: &str, profile: &str) -> Result<Value> {
    collection::catalog_items(data, |kind, row| hit(room, profile, kind, row)).map(Value::Array)
}

pub(super) async fn search(state: &AppState, room: &str, query: &str) -> Result<Value> {
    let profile = profile(state, room).await?;
    let data = collection::catalog_data(state, room, &profile, query).await?;
    search_rows(&data, room, &profile)
}

async fn tracks(
    state: &AppState,
    room: &str,
    profile: &str,
    offset: usize,
    limit: usize,
) -> Result<Value> {
    payload(
        music_actions::native(
            state,
            "hifi_library",
            "tracks",
            room,
            "library_tracks",
            json!({"profile_id":profile, "offset":offset, "limit":limit}),
        )
        .await,
    )
}

fn track_count(data: &Value) -> Result<usize> {
    let count = data["total"]
        .as_u64()
        .context("Missing Roon track count.")?;
    Ok(usize::try_from(count)?)
}

fn discovery_page(data: &Value, room: &str, profile: &str, offset: usize) -> Result<Value> {
    let total = track_count(data)?;
    let rows = data["items"].as_array().context("Missing Roon tracks.")?;
    ensure!(
        data["offset"] == offset
            && offset <= total
            && rows.len() <= total - offset
            && (total == 0 || !rows.is_empty()),
        "The Roon library changed. Try again."
    );
    let tracks = rows
        .iter()
        .map(|row| hit(room, profile, "track", row))
        .collect::<Result<Vec<_>>>()?;
    let mut page = json!({"offset":offset, "total":total, "consumed":rows.len()});
    page["tracks"] = Value::Array(tracks);
    Ok(page)
}

pub(super) async fn discovery(
    state: &AppState,
    room: &str,
    offset: Option<usize>,
) -> Result<Value> {
    let profile = profile(state, room).await?;
    let offset = match offset {
        Some(offset) => offset,
        None => {
            // Native queries report the count with the page, not upfront.
            // Match extension discovery: start at a uniformly random track.
            let first = tracks(state, room, &profile, 0, 1).await?;
            let total = track_count(&first)?;
            if total <= 1 {
                return discovery_page(&first, room, &profile, 0);
            }
            rand::random_range(0..total)
        }
    };
    let data = tracks(state, room, &profile, offset, 100).await?;
    discovery_page(&data, room, &profile, offset)
}

pub(super) async fn play(state: &AppState, room: &str, id: &str, enqueue: bool) -> Result<Value> {
    // Recheck the listener at the point of use, not just when minting a row.
    let profile = profile(state, room).await?;
    collection::play(state, room, &profile, id, enqueue).await
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOM: &str = "roon:den";

    #[test]
    fn ambiguous_or_stale_listeners_never_fall_back_to_first() -> Result<()> {
        let profiles = json!([{"id":"aa","name":"Lee"},{"id":"bb","name":"Lee"}]);
        assert!(listener(&profiles, None).is_err());
        assert_eq!(listener(&profiles, Some("bb"))?, "bb");
        let remaining = json!([{"id":"aa"}]);
        assert!(listener(&remaining, Some("bb")).is_err());
        assert_eq!(listener(&remaining, None)?, "aa");
        assert_eq!(listener(&remaining, Some(""))?, "aa");
        assert!(listener(&json!([]), None).is_err());
        Ok(())
    }

    #[test]
    fn search_preserves_separate_album_and_track_targets_and_rejects_listener_changes() -> Result<()>
    {
        let data = json!({
            "Albums":[{"Albums":[{"Title":"Blue", "item_ref":"album"}]}],
            "Tracks":[{"Tracks":[{"Title":"Blue", "item_ref":"song",
                "LengthSeconds":180, "TrackNumber":4, "MediaNumber":2,
                "Album":{"Title":"Blue", "PerformedBy":"[[77|Joni Mitchell]]", "Genres":["Folk"], "item_ref":"nested"}}]}]
        });
        let rows = search_rows(&data, ROOM, "aa")?;
        assert_eq!(rows[0]["id"], "roon:den|aa|album|album");
        assert_eq!(
            rows[1],
            json!({
                "id":"roon:den|aa|track|song", "kind":"track", "title":"Blue",
                "artist":"Joni Mitchell", "album":"Blue", "genre":"Folk",
                "duration":180.0, "trackNumber":4, "discNumber":2
            })
        );
        let id = rows[1]["id"].as_str().unwrap();
        assert!(collection::selection(ROOM, "bb", id).is_err());
        assert!(collection::selection("roon:other", "aa", id).is_err());
        assert!(collection::selection(ROOM, "aa", "roon:den|extension-ref").is_err());
        Ok(())
    }

    #[test]
    fn discovery_counts_provider_rows_and_never_plays_a_nested_album() -> Result<()> {
        let mut data = json!({"total":101,"offset":100,"items":[{
            "Title":"River", "item_ref":"exact", "Album":{"Title":"Blue","item_ref":"album"}
        }]});
        let page = discovery_page(&data, ROOM, "aa", 100)?;
        assert_eq!(page["offset"], 100);
        assert_eq!(page["consumed"], 1);
        assert_eq!(page["total"], 101);
        assert_eq!(page["tracks"][0]["id"], "roon:den|aa|track|exact");
        assert!(discovery_page(&data, ROOM, "aa", 0).is_err());
        data["items"][0]["item_ref"] = Value::Null;
        assert!(discovery_page(&data, ROOM, "aa", 100).is_err());
        data["items"] = json!([]);
        data["total"] = json!(100);
        assert!(discovery_page(&data, ROOM, "aa", 100).is_err());
        data["offset"] = json!(0);
        data["total"] = json!(0);
        assert_eq!(
            discovery_page(&data, ROOM, "aa", 0)?,
            json!({"total":0, "offset":0, "consumed":0, "tracks":[]})
        );
        Ok(())
    }
}
