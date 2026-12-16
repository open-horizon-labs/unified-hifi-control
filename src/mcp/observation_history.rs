//! Bounded, metadata-only playback observations owned by the aggregator.
//!
//! Apple Music's current bridge snapshot does not carry a trusted opaque
//! catalog reference. This store therefore records what the aggregator saw,
//! but never mints an identity from title/artist/album text. It is deliberately
//! separate from [`crate::mcp::listening_plan::ListeningPlan`], which records
//! UHC intent rather than provider observations.

use crate::bus::{NowPlaying, PlaybackState, Zone};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

mod plays;
pub(crate) mod query;
pub use plays::{ListeningPlay, ListeningSnapshot};

const MAX_ZONES: usize = 32;
const MAX_RECORDS_PER_ZONE: usize = 64;
const MAX_TEXT_LENGTH: usize = 512;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlaybackObservation {
    pub zone_id: String,
    pub state: String,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub image_key: Option<String>,
    /// None until a trusted provider reference arrives through the approved
    /// Apple content bridge. Text is never hashed or promoted to an identity.
    pub reference: Option<String>,
    pub source: String,
    pub confidence: String,
    pub observed_at: u64,
}

#[derive(Clone, Default)]
pub struct PlaybackObservationHistory {
    records: Arc<RwLock<HashMap<String, Vec<PlaybackObservation>>>>,
    plays: Arc<RwLock<plays::Store>>,
}

impl PlaybackObservationHistory {
    pub fn from_config() -> Self {
        // Raw listening metadata is intentionally process-scoped until an
        // explicit retention/clear contract exists. Restarting UHC drops it.
        Self::default()
    }

    pub fn new_for_test() -> Self {
        Self::default()
    }

    pub async fn record_zone(&self, zone: &Zone, observed_at: u64) {
        self.record_now_playing(
            &zone.zone_id,
            zone.state,
            zone.now_playing.as_ref(),
            observed_at,
        )
        .await;
    }

    pub async fn record_state(&self, zone_id: &str, state: PlaybackState, observed_at: u64) {
        self.plays.write().await.state(zone_id, state, observed_at);
        if !crate::bus::is_applemusic_zone_id(zone_id) {
            return;
        }
        self.record(zone_id, state, None, observed_at).await;
    }

    pub async fn record_now_playing(
        &self,
        zone_id: &str,
        state: PlaybackState,
        now_playing: Option<&NowPlaying>,
        observed_at: u64,
    ) {
        self.plays
            .write()
            .await
            .observe(zone_id, state, now_playing, observed_at);
        // The existing Apple companion context is a separate snapshot contract:
        // state-only events are useful there, but never count as plays.
        if !crate::bus::is_applemusic_zone_id(zone_id) {
            return;
        }
        self.record(zone_id, state, now_playing, observed_at).await;
    }

    pub async fn recent(&self, zone_id: &str, limit: usize) -> Vec<PlaybackObservation> {
        self.records
            .read()
            .await
            .get(zone_id)
            .into_iter()
            .flat_map(|records| records.iter().rev())
            .take(limit.min(MAX_RECORDS_PER_ZONE))
            .cloned()
            .collect()
    }

    /// Forget observations when an execution owner is removed or revoked.
    /// This prevents a new owner reusing the same player id from inheriting
    /// the previous owner's private listening context.
    pub async fn clear_zone(&self, zone_id: &str) {
        self.plays.write().await.zones.remove(zone_id);
        if !crate::bus::is_applemusic_zone_id(zone_id) {
            return;
        }
        self.records.write().await.remove(zone_id);
    }

    async fn record(
        &self,
        zone_id: &str,
        state: PlaybackState,
        now_playing: Option<&NowPlaying>,
        observed_at: u64,
    ) {
        let observation = PlaybackObservation {
            zone_id: zone_id.to_string(),
            state: state.to_string(),
            title: now_playing.and_then(|item| bounded(item.title.as_str())),
            artist: now_playing.and_then(|item| bounded(item.artist.as_str())),
            album: now_playing.and_then(|item| bounded(item.album.as_str())),
            image_key: now_playing.and_then(|item| item.image_key.as_deref().and_then(bounded)),
            reference: None,
            source: "aggregator".to_string(),
            confidence: "observed_unresolved".to_string(),
            observed_at,
        };
        let mut records = self.records.write().await;
        let per_zone = records.entry(zone_id.to_string()).or_default();
        if per_zone
            .last()
            .is_some_and(|previous| same_snapshot(previous, &observation))
        {
            return;
        }
        per_zone.push(observation);
        if per_zone.len() > MAX_RECORDS_PER_ZONE {
            per_zone.drain(0..per_zone.len() - MAX_RECORDS_PER_ZONE);
        }
        while records.len() > MAX_ZONES {
            let Some(oldest) = records
                .iter()
                .min_by_key(|(_, values)| values.last().map(|item| item.observed_at).unwrap_or(0))
                .map(|(zone_id, _)| zone_id.clone())
            else {
                break;
            };
            records.remove(&oldest);
        }
    }
}

fn same_snapshot(left: &PlaybackObservation, right: &PlaybackObservation) -> bool {
    left.state == right.state
        && left.title == right.title
        && left.artist == right.artist
        && left.album == right.album
        && left.image_key == right.image_key
        && left.reference == right.reference
}

fn bounded(value: &str) -> Option<String> {
    (!value.is_empty() && value.len() <= MAX_TEXT_LENGTH).then(|| value.to_string())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::bus::{PlaybackState, Zone};

    fn zone(id: &str, title: &str) -> Zone {
        Zone {
            zone_id: id.to_string(),
            zone_name: "Test".to_string(),
            state: PlaybackState::Playing,
            now_playing: Some(NowPlaying {
                title: title.to_string(),
                artist: "Artist".to_string(),
                album: "Album".to_string(),
                image_key: Some("art".to_string()),
                seek_position: None,
                duration: None,
                metadata: None,
                repeat_mode: None,
                shuffle: None,
            }),
            volume_control: None,
            source: "applemusic".to_string(),
            is_controllable: true,
            is_seekable: false,
            last_updated: 0,
            is_play_allowed: true,
            is_pause_allowed: true,
            is_next_allowed: true,
            is_previous_allowed: true,
        }
    }

    #[tokio::test]
    async fn listening_history_tracks_all_providers_without_turning_pauses_into_plays() {
        let history = PlaybackObservationHistory::new_for_test();
        for provider in [
            "roon",
            "lms",
            "openhome",
            "upnp",
            "hqplayer",
            "applemusic",
            "spotify",
            "musicassistant",
        ] {
            let id = format!("{provider}:room");
            let mut item = zone(&id, "First");
            item.source = provider.into();
            history.record_zone(&item, 100).await;
            history.record_zone(&item, 105).await;
            history.record_state(&id, PlaybackState::Paused, 110).await;
            history.record_zone(&item, 130).await;
            history.record_state(&id, PlaybackState::Stopped, 140).await;
            history.record_zone(&item, 141).await;
            let snapshot = history.snapshot(Some(&id), None, 141).await;
            assert_eq!(snapshot.plays.len(), 2, "{provider}");
            assert!(snapshot
                .plays
                .iter()
                .any(|play| play.started_at == 100 && play.observed_seconds == Some(20)));
        }
        let rooms = history.snapshot(None, None, 141).await;
        assert_eq!(rooms.plays.len(), 14);
        assert!(rooms.plays.iter().all(|play| play.provider != "applemusic"));
    }

    #[tokio::test]
    async fn history_expiry_and_owner_revocation_remove_private_context() {
        let history = PlaybackObservationHistory::new_for_test();
        for id in ["applemusic:phone", "applemusic:phone:invalid", "roon:one"] {
            history.record_zone(&zone(id, "Private"), 100).await;
        }
        history.clear_zone("applemusic:phone").await;
        assert!(history
            .snapshot(Some("applemusic:phone"), None, 101)
            .await
            .plays
            .is_empty());
        assert!(history
            .snapshot(Some("applemusic:phone:invalid"), None, 101)
            .await
            .plays
            .is_empty());
        assert!(history
            .snapshot(None, None, 101 + 28 * 86400)
            .await
            .plays
            .is_empty());
    }

    #[tokio::test]
    async fn seeks_missing_samples_and_end_to_start_repeats_are_distinct() {
        let history = PlaybackObservationHistory::new_for_test();
        let id = "lms:00:11:22:33:44:55";
        let mut item = zone(id, "Loop");
        item.source = "lms".into();
        for (at, position) in [(100, 50.), (105, 15.), (205, 178.), (207, 1.)] {
            let track = item.now_playing.as_mut().unwrap();
            track.duration = Some(180.);
            track.seek_position = Some(position);
            history.record_zone(&item, at).await;
        }
        let snapshot = history.snapshot(Some(id), None, 207).await;
        assert_eq!(snapshot.plays.len(), 2);
        let first = snapshot.plays.iter().find(|p| p.started_at == 100).unwrap();
        assert_eq!(
            first.observed_seconds,
            Some(7),
            "offline gap must not count"
        );
        assert_eq!(
            first.completion_pct, None,
            "seeking isn't evidence of completion"
        );
        assert!(snapshot.plays.iter().any(|p| p.started_at == 207));
    }

    #[tokio::test]
    async fn roon_reloads_merge_only_unambiguous_plays_and_revocation_undoes_the_join() {
        use crate::adapters::roon::history::RoonHistoryPlay;
        let history = PlaybackObservationHistory::new_for_test();
        let room = "roon:studio";
        let mut live = zone(room, "Take Five");
        live.source = "roon".into();
        history.record_zone(&live, 1000).await;
        let event = |at| RoonHistoryPlay {
            started_at: at,
            title: "Take Five".into(),
            artist: "Artist".into(),
            album: Some("Album".into()),
            track_id: Some("private-core-track-identifier".into()),
            completion_pct: Some(97.5),
            genres: vec!["Jazz".into()],
        };
        let rows = [event(1001), event(300), event(2000)];
        for _ in 0..2 {
            history.hydrate_roon(Some(&rows), 1010).await;
        }
        let profile = history.snapshot(None, Some("roon"), 1010).await;
        assert_eq!(profile.plays.len(), 2, "one earlier play and one overlap");
        assert_eq!(profile.coverage["unknown_zone_plays"], 1);
        let earlier = profile.plays.iter().find(|p| p.started_at == 300).unwrap();
        assert!(earlier.zone_id.is_none());
        assert_eq!(earlier.observed_seconds, None);
        assert_eq!(earlier.completion_pct, Some(97.5));
        let joined = profile.plays.iter().find(|p| p.zone_id.is_some()).unwrap();
        assert_eq!(joined.zone_id.as_deref(), Some(room));
        assert!(joined.recording_id.is_some());
        assert_eq!(joined.recording_id, earlier.recording_id);
        assert!(!serde_json::to_string(&**joined)
            .unwrap()
            .contains("private-core-track-identifier"));
        for scope in [Some(room), None] {
            let view = history.snapshot(scope, None, 1010).await;
            assert_eq!(view.plays.len(), 1);
            assert!(view.plays[0].recording_id.is_none());
        }

        live.zone_id = "roon:second".into();
        history.record_zone(&live, 1000).await;
        let shared = history.snapshot(None, Some("roon"), 1010).await;
        assert!(
            shared
                .plays
                .iter()
                .filter(|p| p.zone_id.is_some())
                .all(|p| p.completion_pct.is_none()),
            "do not attach a profile's completion to either of two candidate rooms"
        );
        history.hydrate_roon(Some(&[]), 1011).await;
        let empty = history.snapshot(None, Some("roon"), 1011).await;
        assert_eq!(empty.plays.len(), 2);
        history.hydrate_roon(None, 1012).await;
        let revoked = history.snapshot(None, Some("roon"), 1012).await;
        assert_ne!(
            empty.coverage["roon_backfill"],
            revoked.coverage["roon_backfill"]
        );
        assert_eq!(
            revoked.plays.len(),
            2,
            "extension observations survive profile loss"
        );
        assert!(revoked.plays.iter().all(|p| p.recording_id.is_none()));
    }

    #[tokio::test]
    async fn lifetime_and_visible_coverage_are_scoped_before_returning_plays() {
        let history = PlaybackObservationHistory::new_for_test();
        let now = 28 * 86400 + 100;
        for (id, title, when) in [
            ("upnp:a", "Old", 99),
            ("upnp:a", "Boundary", 100),
            ("upnp:hidden", "Private", now),
            ("spotify:player", "Old account", now),
        ] {
            let mut item = zone(id, title);
            item.source = id.split_once(':').unwrap().0.into();
            history.record_zone(&item, when).await;
        }
        history.clear_provider("spotify").await;
        let view = history
            .scoped_snapshot(None, None, now, |id| id != "upnp:hidden")
            .await;
        assert_eq!(view.plays.len(), 1);
        assert_eq!(view.plays[0].title, "Boundary");
        assert_eq!(view.coverage["oldest_play_at"], 100);
        assert_eq!(view.coverage["newest_play_at"], 100);
    }

    #[tokio::test]
    async fn observations_are_metadata_only_and_consecutive_duplicates_are_deduped() {
        let store = PlaybackObservationHistory::new_for_test();
        store
            .record_zone(&zone("applemusic:iphone", "One"), 1)
            .await;
        store
            .record_zone(&zone("applemusic:iphone", "One"), 2)
            .await;
        store
            .record_zone(&zone("applemusic:iphone", "Two"), 3)
            .await;
        let recent = store.recent("applemusic:iphone", 10).await;
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0].title.as_deref(), Some("Two"));
        assert_eq!(recent[0].reference, None);
        assert_eq!(recent[0].confidence, "observed_unresolved");
    }

    #[tokio::test]
    async fn observations_are_isolated_to_apple_execution_owners() {
        let store = PlaybackObservationHistory::new_for_test();
        store
            .record_zone(&zone("spotify:device", "Ignored"), 1)
            .await;
        store
            .record_zone(&zone("applemusic:owner:child", "Ignored"), 1)
            .await;
        store
            .record_state("applemusic:iphone", PlaybackState::Paused, 2)
            .await;
        assert!(store.recent("spotify:device", 10).await.is_empty());
        assert!(store.recent("applemusic:owner:child", 10).await.is_empty());
        assert_eq!(store.recent("applemusic:iphone", 10).await.len(), 1);
    }

    #[tokio::test]
    async fn observation_history_is_bounded_per_owner() {
        let store = PlaybackObservationHistory::new_for_test();
        for index in 0..(MAX_RECORDS_PER_ZONE + 5) {
            store
                .record_zone(
                    &zone("applemusic:iphone", &format!("Track {index}")),
                    index as u64,
                )
                .await;
        }
        let recent = store.recent("applemusic:iphone", usize::MAX).await;
        assert_eq!(recent.len(), MAX_RECORDS_PER_ZONE);
        assert_eq!(recent.first().unwrap().title.as_deref(), Some("Track 68"));
    }

    #[tokio::test]
    async fn clearing_an_owner_removes_private_context_before_repair() {
        let store = PlaybackObservationHistory::new_for_test();
        store
            .record_zone(&zone("applemusic:iphone", "Private"), 1)
            .await;
        store.clear_zone("applemusic:iphone").await;
        store
            .record_zone(&zone("applemusic:iphone", "New owner"), 2)
            .await;
        let recent = store.recent("applemusic:iphone", 10).await;
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].title.as_deref(), Some("New owner"));
    }
}
