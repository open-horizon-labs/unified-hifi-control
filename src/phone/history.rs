//! Only the embedded engine's selected room, never a profile-wide history export.
use crate::{
    adapters::roon::native::{playback::Action, Request},
    api::AppState,
    bus::runtime::CommandDeadlines,
    mcp::observation_history::ListeningPlay,
};
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use tokio::time::{Duration, Instant};

fn observation(room: &str, play: &ListeningPlay) -> Option<Value> {
    if play.zone_id.as_deref() != Some(room) {
        return None;
    }
    Some(json!({
        "roomID":room, "source":"aggregator", "startedAt":play.started_at,
        "observedSeconds":play.observed_seconds, "title":play.title,
        "artist":play.artist, "album":play.album,
        "genre":(!play.genres.is_empty()).then(|| play.genres.join(", ")),
    }))
}

// Use the same epoch-pinned, aggregator-committed request lane as a queue read.
// The optional native session may be absent even on an active Roon extension.
async fn past_queue(state: &AppState, room: &str) -> Option<Value> {
    let zone_id = room.strip_prefix("roon:")?;
    let gateway = state.reliable_commands.as_ref()?;
    let now = Instant::now();
    let response = gateway
        .request_roon_native(
            &state.aggregator,
            Request::Playback(Action::PastQueue {
                zone_id: zone_id.into(),
            }),
            CommandDeadlines {
                dispatch_by: now + Duration::from_secs(2),
                confirm_by: now + Duration::from_secs(20),
            },
        )
        .await
        .ok()?;
    Some(response.data)
}

pub(super) async fn read(state: &AppState, room: &str) -> Result<Value> {
    let past = past_queue(state, room).await;
    ensure!(
        state.aggregator.get_zone(room).await.is_some(),
        "The pinned room is no longer available."
    );
    let snapshot = state
        .aggregator
        .listening_history(Some(room), None, |id| id == room);
    let mut rows: Vec<_> = snapshot
        .plays
        .iter()
        .filter_map(|play| observation(room, play))
        .collect();
    if let Some(Value::Array(items)) = past {
        rows.extend(items.into_iter().map(|mut item| {
            item["roomID"] = room.into();
            item["source"] = "pastQueue".into();
            item
        }));
    }
    Ok(Value::Array(rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_history_excludes_unscoped_imports_other_rooms_and_private_ids() {
        let mut play = ListeningPlay {
            zone_id: Some("roon:desk".into()),
            provider: "roon".into(),
            started_at: 100,
            title: "Blue".into(),
            artist: Some("Singer".into()),
            album: Some("Songbook".into()),
            genres: vec!["Jazz".into(), "Vocal".into()],
            genre_source: Some("provider".into()),
            observed_seconds: Some(15),
            completion_pct: None,
            source: "aggregator".into(),
            recording_id: Some("private".into()),
        };
        assert_eq!(
            observation("roon:desk", &play),
            Some(json!({
                "roomID":"roon:desk","title":"Blue","artist":"Singer","album":"Songbook",
                "genre":"Jazz, Vocal","source":"aggregator","startedAt":100,"observedSeconds":15
            }))
        );
        assert!(observation("roon:elsewhere", &play).is_none());
        play.zone_id = None;
        assert!(observation("roon:desk", &play).is_none());
    }
}
