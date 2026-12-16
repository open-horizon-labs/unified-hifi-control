//! A play is a run of one recording, not a transport callback or an intent.
use super::{bounded, PlaybackObservationHistory, MAX_TEXT_LENGTH, MAX_ZONES};
use crate::adapters::roon::history::{RoonHistoryPlay, MAX_HISTORY_PLAYS};
use crate::bus::{is_applemusic_zone_id, NowPlaying, PlaybackState, PrefixedZoneId};
use crate::cloud_connector::music::{MusicDetails, MusicIdentity};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

const DAYS: u64 = 28;
const WINDOW: u64 = DAYS * 86_400;
const PLAYS_PER_ZONE: usize = 4096;
// Do not bill silence, suspend or a disconnected provider as time listened.
const MAX_SAMPLE_GAP: u64 = 30;

#[derive(Clone, Debug, Serialize)]
pub struct ListeningPlay {
    pub zone_id: Option<String>,
    pub provider: String,
    pub started_at: u64,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub genres: Vec<String>,
    pub genre_source: Option<String>,
    pub observed_seconds: Option<u64>,
    pub completion_pct: Option<f64>,
    pub source: String,
    /// An opaque index for a provider-supplied identity; never a play reference.
    pub recording_id: Option<String>,
}

pub struct ListeningSnapshot {
    pub plays: Vec<Arc<ListeningPlay>>,
    pub coverage: Value,
}

#[derive(Default)]
pub(super) struct Store {
    pub(super) zones: HashMap<String, Room>,
    roon: Option<Vec<Arc<ListeningPlay>>>,
}

#[derive(Default)]
pub(super) struct Room {
    plays: VecDeque<Arc<ListeningPlay>>,
    state: PlaybackState,
    last_sample: u64,
    position: Option<f64>,
    active: bool,
    limited: bool,
}

impl Room {
    fn advance(&mut self, state: PlaybackState, at: u64) {
        let elapsed = at.saturating_sub(self.last_sample);
        if self.active
            && self.state == PlaybackState::Playing
            && (1..=MAX_SAMPLE_GAP).contains(&elapsed)
        {
            if let Some(last) = self.plays.back_mut() {
                *Arc::make_mut(last).observed_seconds.get_or_insert(0) += elapsed;
            }
        }
        self.last_sample = at;
        self.state = state;
        if state == PlaybackState::Stopped {
            self.active = false;
        }
    }

    fn expire(&mut self, since: u64) {
        while self
            .plays
            .front()
            .is_some_and(|play| play.started_at < since)
        {
            self.plays.pop_front();
        }
        if self.plays.is_empty() {
            self.active = false;
        }
    }

    fn observe(&mut self, id: &str, state: PlaybackState, track: Option<&NowPlaying>, at: u64) {
        if at < self.last_sample {
            return;
        }
        self.expire(at.saturating_sub(WINDOW));
        self.advance(state, at);
        let Some(track) = track
            .filter(|item| !item.title.trim().is_empty() && item.title.len() <= MAX_TEXT_LENGTH)
        else {
            self.active = false;
            return;
        };
        // A small backwards seek is not a replay. Require both ends of a
        // known-length recording before splitting a continuous run.
        let wrapped = matches!((self.position, track.duration, track.seek_position),
            (Some(old), Some(length), Some(new)) if length > 10.0 && old >= length - 3.0 && old <= length + 1.0 && (0.0..=3.0).contains(&new));
        self.position = track.seek_position;
        let genre = track
            .metadata
            .as_ref()
            .and_then(|meta| meta.genre.as_deref());
        if self.active && !wrapped {
            if let Some(last) = self.plays.back_mut().filter(|last| {
                last.title == track.title
                    && compatible(&last.artist, &track.artist)
                    && compatible(&last.album, &track.album)
            }) {
                let last = Arc::make_mut(last);
                if last.artist.is_none() {
                    last.artist = bounded(&track.artist);
                }
                if last.album.is_none() {
                    last.album = bounded(&track.album);
                }
                if let Some(value) =
                    genre.filter(|value| !value.trim().is_empty() && value.len() <= MAX_TEXT_LENGTH)
                {
                    if last.genres.first().map(String::as_str) != Some(value) {
                        last.genres = vec![value.into()];
                        last.genre_source = Some("provider".into());
                    }
                }
                return;
            }
        }
        self.active = state == PlaybackState::Playing;
        if !self.active {
            return;
        }
        let genres: Vec<_> = genre
            .and_then(|value| bounded(value.trim()))
            .into_iter()
            .collect();
        self.plays.push_back(Arc::new(ListeningPlay {
            zone_id: Some(id.into()),
            provider: id.split_once(':').unwrap_or_default().0.into(),
            started_at: at,
            title: track.title.clone(),
            artist: bounded(&track.artist),
            album: bounded(&track.album),
            genre_source: (!genres.is_empty()).then(|| "provider".into()),
            genres,
            observed_seconds: Some(0),
            source: "aggregator".into(),
            completion_pct: None,
            recording_id: None,
        }));
        if self.plays.len() > PLAYS_PER_ZONE {
            self.plays.pop_front();
            self.limited = true;
        }
    }
}

fn compatible(current: &Option<String>, incoming: &str) -> bool {
    incoming.is_empty() || current.as_deref().is_none_or(|value| value == incoming)
}

impl Store {
    pub(super) fn state(&mut self, id: &str, state: PlaybackState, at: u64) {
        if let Some(room) = self.zones.get_mut(id).filter(|room| at >= room.last_sample) {
            room.advance(state, at);
        }
    }

    pub(super) fn observe(
        &mut self,
        id: &str,
        state: PlaybackState,
        track: Option<&NowPlaying>,
        at: u64,
    ) {
        if let Some(room) = self.zones.get_mut(id) {
            room.observe(id, state, track, at);
            return;
        }
        if state != PlaybackState::Playing
            || track.is_none_or(|np| np.title.trim().is_empty() || np.title.len() > MAX_TEXT_LENGTH)
            || id.len() > MAX_TEXT_LENGTH
            || id.chars().any(char::is_control)
            || PrefixedZoneId::parse(id).is_none()
            || id
                .split_once(':')
                .is_none_or(|(_, raw)| raw.trim().is_empty())
            || (id.starts_with("applemusic:") && !is_applemusic_zone_id(id))
        {
            return;
        }
        if self.zones.len() >= MAX_ZONES {
            if let Some((oldest, _)) = self.zones.iter().min_by_key(|(_, room)| room.last_sample) {
                let oldest = oldest.clone();
                self.zones.remove(&oldest);
            }
        }
        self.zones
            .entry(id.into())
            .or_default()
            .observe(id, state, track, at);
    }
}

impl PlaybackObservationHistory {
    pub(crate) async fn remove_zone(&self, id: &str, at: u64) {
        if is_applemusic_zone_id(id) || id.starts_with("spotify:") {
            self.clear_zone(id).await;
        } else {
            self.plays
                .write()
                .await
                .state(id, PlaybackState::Stopped, at);
        }
    }

    pub(crate) async fn clear_provider(&self, provider: &str) {
        let mut store = self.plays.write().await;
        store
            .zones
            .retain(|id, _| id.split_once(':').is_none_or(|(p, _)| p != provider));
        if provider == "roon" {
            store.roon = None;
        }
        if provider == "applemusic" {
            self.records.write().await.clear();
        }
    }

    #[cfg(test)]
    pub(super) async fn hydrate_roon(&self, rows: Option<&[RoonHistoryPlay]>, now: u64) {
        self.replace_roon(rows.map(|rows| Self::prepare_roon(rows, now)))
            .await;
    }

    /// Replace rather than append: refreshes and reconnects replay rows.
    pub(crate) async fn replace_roon(&self, rows: Option<Vec<Arc<ListeningPlay>>>) {
        self.plays.write().await.roon = rows;
    }

    pub(crate) fn prepare_roon(rows: &[RoonHistoryPlay], now: u64) -> Vec<Arc<ListeningPlay>> {
        let since = now.saturating_sub(WINDOW);
        rows.iter()
            .take(MAX_HISTORY_PLAYS)
            .filter(|row| (since..=now).contains(&row.started_at))
            .filter_map(|row| {
                let genres: Vec<_> = row
                    .genres
                    .iter()
                    .take(8)
                    .filter_map(|g| bounded(g.trim()))
                    .collect();
                let recording_id = row.track_id.as_ref().filter(|id| !id.is_empty()).map(|id| {
                    let hash = Sha256::digest(id.as_bytes());
                    format!("roon:{}", hex::encode(&hash[..16]))
                });
                Some(Arc::new(ListeningPlay {
                    zone_id: None,
                    provider: "roon".into(),
                    started_at: row.started_at,
                    title: bounded(row.title.trim())?,
                    artist: bounded(row.artist.trim()),
                    album: row.album.as_deref().and_then(bounded),
                    genre_source: (!genres.is_empty()).then(|| "roon_history".into()),
                    genres,
                    observed_seconds: None,
                    completion_pct: row.completion_pct.filter(|pct| (0.0..=100.0).contains(pct)),
                    source: "roon_history".into(),
                    recording_id,
                }))
            })
            .collect()
    }

    /// Only reuse attributed facts from an explicit request for this exact item.
    /// No background lookup, candidate selection or cross-owner propagation.
    pub(crate) async fn enrich(&self, id: &str, identity: &MusicIdentity, details: &MusicDetails) {
        if details.status != "complete"
            || details
                .sections
                .get("stale")
                .is_some_and(|v| v.as_bool() != Some(false))
            || details
                .sections
                .get("catalog")
                .and_then(Value::as_array)
                .is_some_and(|rows| rows.iter().any(|r| r["ambiguous"] == true))
        {
            return;
        }
        let Some(genres) = details.sections.get("genres").and_then(Value::as_array) else {
            return;
        };
        let mut store = self.plays.write().await;
        let Some(last) = store
            .zones
            .get_mut(id)
            .filter(|room| room.active)
            .and_then(|room| room.plays.back_mut())
        else {
            return;
        };
        if !last.genres.is_empty()
            || Some(&last.title) != identity.title.as_ref()
            || last.artist != identity.artist
            || last.album != identity.album
        {
            return;
        }
        let mut sources = Vec::new();
        for genre in genres.iter().take(8) {
            let (Some(label), Some(source)) = (
                genre["label"].as_str().and_then(bounded),
                genre["source"].as_str().and_then(bounded),
            ) else {
                continue;
            };
            if !last.genres.contains(&label) {
                Arc::make_mut(last).genres.push(label);
                sources.push(source);
            }
        }
        if !sources.is_empty() {
            Arc::make_mut(last).genre_source = Some(format!("hiphi: {}", sources.join(", ")));
        }
    }

    #[cfg(test)]
    pub(super) async fn snapshot(
        &self,
        zone: Option<&str>,
        provider: Option<&str>,
        now: u64,
    ) -> ListeningSnapshot {
        self.scoped_snapshot(zone, provider, now, |_| true).await
    }

    pub(crate) async fn scoped_snapshot(
        &self,
        zone: Option<&str>,
        provider: Option<&str>,
        now: u64,
        allowed: impl Fn(&str) -> bool,
    ) -> ListeningSnapshot {
        let since = now.saturating_sub(WINDOW);
        let mut store = self.plays.write().await;
        let mut plays = Vec::new();
        let mut limited = false;
        for (id, room) in &mut store.zones {
            room.expire(since);
            if zone.is_some_and(|z| z != id)
                || (zone.is_none() && is_applemusic_zone_id(id))
                || provider
                    .is_some_and(|p| id.split_once(':').is_none_or(|(prefix, _)| prefix != p))
                || !allowed(id)
            {
                continue;
            }
            limited |= room.limited;
            plays.extend(room.plays.iter().cloned());
        }
        // Roon's profile export does not name rooms. It must never populate a
        // zone query, nor become implicit private context on a whole-home read.
        let include_import = provider == Some("roon") && zone.is_none() && allowed("roon:");
        if let Some(rows) = &mut store.roon {
            rows.retain(|p| p.started_at >= since);
        }
        let imported = if include_import {
            store.roon.clone()
        } else {
            None
        };
        drop(store);
        let status = match &imported {
            Some(_) => "partial",
            None if include_import => "unavailable",
            None => "excluded",
        };
        if let Some(rows) = imported {
            limited |= rows.len() == MAX_HISTORY_PLAYS;
            reconcile(&mut plays, rows);
        }
        let oldest = plays.iter().map(|p| p.started_at).min();
        let newest = plays.iter().map(|p| p.started_at).max();
        let unknown = plays.iter().filter(|p| p.zone_id.is_none()).count();
        let observed_since = plays
            .iter()
            .filter(|p| p.zone_id.is_some())
            .map(|p| p.started_at)
            .min();
        ListeningSnapshot {
            plays,
            coverage: json!({
                "retention_days": DAYS, "observed_since": observed_since,
                "oldest_play_at": oldest, "newest_play_at": newest, "limited": limited,
                "roon_backfill": status, "unknown_zone_plays": unknown,
            }),
        }
    }
}

/// Reconcile one-to-one in a tight clock window. Don't infer a zone from a
/// title when two rooms played the same thing. Never mutate the live store:
/// revoking the profile must also remove all evidence taken from it.
fn reconcile(plays: &mut Vec<Arc<ListeningPlay>>, rows: Vec<Arc<ListeningPlay>>) {
    const SKEW: u64 = 5;
    plays.sort_unstable_by_key(|p| p.started_at);
    let live = plays.len();
    for row in rows {
        let start =
            plays[..live].partition_point(|p| p.started_at < row.started_at.saturating_sub(SKEW));
        let mut matches = plays[start..live]
            .iter_mut()
            .take_while(|p| p.started_at <= row.started_at.saturating_add(SKEW))
            .filter(|p| {
                p.source == "aggregator"
                    && p.title == row.title
                    && row.artist.is_some()
                    && p.artist == row.artist
                    && p.album == row.album
            });
        match (matches.next(), matches.next()) {
            (Some(play), None) => {
                let play = Arc::make_mut(play);
                play.source = "aggregator+roon_history".into();
                play.completion_pct = row.completion_pct;
                play.recording_id.clone_from(&row.recording_id);
                if play.genres.is_empty() {
                    play.genres.clone_from(&row.genres);
                    play.genre_source.clone_from(&row.genre_source);
                }
            }
            _ => plays.push(row),
        }
    }
}
