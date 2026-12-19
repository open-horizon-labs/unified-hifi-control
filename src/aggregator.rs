//! ZoneAggregator - Single source of truth for zone state

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use tokio::sync::{oneshot, watch, RwLock};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::adapters::hqplayer::outputs::HqpOutputProjection;
use crate::adapters::hqplayer::{
    HqpAdvancedOptionsSnapshot, HqpNativeObservation, HqpNativeObservationSink, HqpProfile,
};
use crate::adapters::roon::supplemental::{RoonSupplementalObservation, PROJECTION_KEY};
use crate::bus::runtime::CommandId;
#[cfg(test)]
use crate::bus::runtime::ProjectionSource;
use crate::bus::runtime::{
    ProjectionCommit, ProjectionCommitter, ProjectionEntry, ProjectionFreshness, ProjectionKind,
    ProjectionPayload, ProjectionUpdate,
};
use crate::bus::{BusEvent, NowPlaying, PrefixedZoneId, ProviderAccount, SharedBus, Zone};
use crate::devices::{Device, DeviceId, DeviceLink, LinkedDeviceSummary, ZoneDeviceBinding};
use crate::mcp::observation_history::PlaybackObservationHistory;

fn observation_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Whether an HQPlayer snapshot is current or retained across a recoverable outage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HqpSnapshotPresence {
    Live,
    LastKnown,
}

/// One coherent HQPlayer observation owned by the same aggregator as ordinary zones.
#[derive(Debug, Clone)]
pub struct HqpSnapshot {
    pub observation: HqpNativeObservation,
    pub advanced: Option<HqpAdvancedOptionsSnapshot>,
    pub profiles: Option<Vec<HqpProfile>>,
    pub profiles_error: Option<String>,
    pub presence: HqpSnapshotPresence,
    pub revision: u64,
    pub last_failure_at: Option<std::time::SystemTime>,
}

/// ZoneAggregator maintains unified zone state from all adapters.
/// - Subscribes to bus events
/// - Maintains HashMap of zones by zone_id
/// - Flushes zones when adapter stops
/// - Provides query interface for API layer
pub struct ZoneAggregator {
    state: Arc<RwLock<AggregateState>>,
    provider_accounts: Arc<RwLock<HashMap<String, ProviderAccount>>>,
    adapter_errors: Arc<RwLock<HashMap<String, String>>>,
    observed_playback: PlaybackObservationHistory,
    roon_native_write_grant: watch::Sender<Option<CancellationToken>>,
    #[cfg(feature = "standalone")]
    phone_roon: watch::Sender<Option<PhoneRoon>>,
    #[cfg(feature = "standalone")]
    companion_updates: Option<watch::Sender<()>>,
    bus: SharedBus,
}

/// The temporary selection is private to this embedded host. Its lease is
/// cancelled before the extension can publish a replacement session.
#[cfg(feature = "standalone")]
struct PhoneRoon {
    lease: CancellationToken,
    listener: Option<String>,
}

/// Every canonical projection value shares one lock and revision domain. This lets a coherent
/// provider observation update a direct zone and its provider-native state without exposing a
/// torn pair to readers.
#[derive(Default)]
struct AggregateState {
    zones: HashMap<String, Zone>,
    volume_capabilities: HashMap<String, bool>,
    hqplayer_snapshots: HashMap<String, HqpSnapshot>,
    /// Output-routing documents, one per HQPlayer instance, committed through the same lane.
    hqplayer_outputs: HashMap<String, HqpOutputProjection>,
    projection_revision: u64,
    source_cursors: HashMap<String, ProjectionCursor>,
    projection_entries: BTreeMap<String, (u64, ProjectionPayload)>,
    /// Playback devices as their adapters last observed them, keyed by device id (#774).
    devices: HashMap<String, Device>,
    /// User-confirmed zone→device links, keyed by zone id. Installed only after persistence.
    device_links: HashMap<String, DeviceLink>,
    /// User volume ceilings per device id, in dB.
    device_ceilings: HashMap<String, f32>,
}

impl AggregateState {
    /// A committed zone's broadcast events are compatibility hints. Applying
    /// them again can roll back a newer snapshot while the subscriber catches up.
    fn projected(&self, id: &str) -> bool {
        has_zone_projection(&self.projection_entries, id)
    }

    /// The zone as every surface should see it: the provider's zone, with `volume_control`
    /// owned by the linked device when there is one.
    ///
    /// Composed on read rather than written into the stored zone, because a provider snapshot
    /// (`ZoneDiscovered`, a reliable projection) replaces the whole stored zone and would erase a
    /// device's volume on the next provider update.
    ///
    /// A linked zone never falls back to the provider's own volume: the link says the amplifier
    /// owns the level, so until the device can bound one the zone publishes none (the knob shows
    /// "fixed") rather than steering a different gain stage than the user intends.
    fn effective_zone(&self, zone: &Zone) -> Zone {
        let Some(binding) = self.device_binding(&zone.zone_id) else {
            return zone.clone();
        };
        let mut effective = zone.clone();
        effective.volume_control = binding.volume_control();
        effective
    }

    fn device_binding(&self, zone_id: &str) -> Option<ZoneDeviceBinding> {
        let link = self.device_links.get(zone_id)?.clone();
        let device = self.devices.get(link.device_id.as_str()).cloned();
        Some(ZoneDeviceBinding { link, device })
    }

    fn linked_summary(&self, zone_id: &str) -> Option<LinkedDeviceSummary> {
        self.device_binding(zone_id)
            .map(|binding| binding.summary())
    }

    fn zones_linked_to(&self, device_id: &str) -> Vec<String> {
        let mut zone_ids: Vec<String> = self
            .device_links
            .values()
            .filter(|link| link.device_id.as_str() == device_id)
            .map(|link| link.zone_id.clone())
            .collect();
        zone_ids.sort();
        zone_ids
    }

    fn apply_ceiling(&self, device: &mut Device) {
        device.volume.ceiling = self.device_ceilings.get(device.device_id.as_str()).copied();
        // A device that never reports its own maximum is bounded by the user's ceiling instead;
        // say so rather than leaving a stale "refused" claim on a range that now exists.
        if device.volume.hardware_max.is_none() && device.volume.ceiling.is_some() {
            device.capabilities.volume.supported = true;
            device.capabilities.volume.detail = format!(
                "bounded by the user ceiling ({} dB): the device does not report its own maximum",
                device.volume.ceiling.unwrap_or_default()
            );
        }
    }
}

fn has_zone_projection(entries: &BTreeMap<String, (u64, ProjectionPayload)>, id: &str) -> bool {
    entries.contains_key(&format!("zone:{id}"))
}

#[cfg(feature = "standalone")]
fn companion_room_facts(zone: &Zone) -> impl PartialEq + '_ {
    // Hosts interpolate seek position. Reliable adapters publish complete snapshots
    // even for a seek tick, so compare room facts rather than the bus event kind.
    (
        &zone.zone_name,
        zone.state,
        &zone.volume_control,
        zone.now_playing.as_ref().map(|track| {
            (
                &track.title,
                &track.artist,
                &track.album,
                &track.image_key,
                track.duration,
                &track.metadata,
                track.repeat_mode,
                track.shuffle,
            )
        }),
        &zone.source,
        zone.is_controllable,
        zone.is_seekable,
        zone.is_play_allowed,
        zone.is_pause_allowed,
        zone.is_next_allowed,
        zone.is_previous_allowed,
    )
}

/// The device facts a linked zone surfaces. Two observations that agree on these need not be
/// re-announced to linked zones.
fn surfaced_facts(device: Option<&Device>) -> Option<impl PartialEq> {
    device.map(|device| {
        (
            device.power,
            device.input.clone(),
            device.volume_control(),
            device.inputs.clone(),
            device.name.clone(),
        )
    })
}

#[derive(Clone, Copy)]
struct ProjectionCursor {
    epoch: u64,
    sequence: u64,
    freshness: ProjectionFreshness,
}

impl ZoneAggregator {
    pub fn new(bus: SharedBus) -> Self {
        Self::new_with_observation_history(bus, PlaybackObservationHistory::from_config())
    }

    pub fn new_with_observation_history(
        bus: SharedBus,
        observed_playback: PlaybackObservationHistory,
    ) -> Self {
        Self {
            state: Arc::new(RwLock::new(AggregateState::default())),
            provider_accounts: Arc::new(RwLock::new(HashMap::new())),
            adapter_errors: Arc::new(RwLock::new(HashMap::new())),
            observed_playback,
            roon_native_write_grant: watch::Sender::new(None),
            #[cfg(feature = "standalone")]
            phone_roon: watch::Sender::new(None),
            #[cfg(feature = "standalone")]
            companion_updates: None,
            bus,
        }
    }

    /// Private invalidation for projections that have no authoritative public bus event.
    #[cfg(feature = "standalone")]
    pub(crate) fn with_companion_updates(mut self, updates: watch::Sender<()>) -> Self {
        self.companion_updates = Some(updates);
        self
    }

    #[cfg(feature = "standalone")]
    fn notify_companion(&self) {
        if let Some(updates) = &self.companion_updates {
            updates.send_modify(|_| {});
        }
    }

    pub fn observed_playback_history(
        &self,
        zone_id: &str,
        limit: usize,
    ) -> Vec<crate::mcp::observation_history::PlaybackObservation> {
        self.observed_playback.recent(zone_id, limit)
    }

    pub(crate) fn listening_history(
        &self,
        zone: Option<&str>,
        provider: Option<&str>,
        allowed: impl Fn(&str) -> bool,
    ) -> crate::mcp::observation_history::ListeningSnapshot {
        self.observed_playback
            .scoped_snapshot(zone, provider, observation_now(), allowed)
    }

    pub(crate) fn enrich_listening_history(
        &self,
        zone: &str,
        identity: &crate::cloud_connector::music::MusicIdentity,
        details: &crate::cloud_connector::music::MusicDetails,
    ) {
        self.observed_playback.enrich(zone, identity, details);
    }

    /// Start the aggregator's event processing loop
    /// Should be spawned as a task
    pub async fn run(&self) {
        self.run_inner(None).await;
    }

    /// Start the event loop and acknowledge after the broadcast subscription exists.
    ///
    /// The bus does not replay. Merely spawning `run()` before producers is insufficient because the
    /// spawned future may not be polled until after an adapter publishes its initial snapshot.
    pub async fn run_with_ready(&self, ready: oneshot::Sender<()>) {
        self.run_inner(Some(ready)).await;
    }

    async fn run_inner(&self, ready: Option<oneshot::Sender<()>>) {
        let mut rx = self.bus.subscribe();
        if let Some(ready) = ready {
            if ready.send(()).is_err() {
                debug!("ZoneAggregator readiness receiver was dropped before startup completed");
            }
        }

        info!("ZoneAggregator started");

        loop {
            let event = match rx.recv().await {
                Ok(event) => event,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    // `broadcast` is a lossy notification channel. A lagged receiver is still
                    // subscribed and can admit the next complete adapter observation; stopping
                    // here would turn one burst into a permanently stale aggregate projection.
                    warn!(
                        skipped,
                        "ZoneAggregator lagged behind the event bus; waiting for a recovery snapshot"
                    );
                    continue;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    info!("ZoneAggregator event bus closed");
                    break;
                }
            };
            #[cfg(feature = "standalone")]
            let room_changed = matches!(
                &event,
                BusEvent::ZoneDiscovered { .. }
                    | BusEvent::ZoneUpdated { .. }
                    | BusEvent::ZoneRemoved { .. }
                    | BusEvent::NowPlayingChanged { .. }
                    | BusEvent::PlaybackModesChanged { .. }
                    | BusEvent::VolumeChanged { .. }
                    | BusEvent::VolumeCapabilityChanged { .. }
            );
            match event {
                BusEvent::ZoneDiscovered { zone } => {
                    debug!("Zone discovered: {}", zone.zone_id);
                    let mut aggregate = self.state.write().await;
                    if aggregate.projected(&zone.zone_id) {
                        continue;
                    }
                    self.observed_playback.record_zone(&zone, observation_now());
                    aggregate
                        .volume_capabilities
                        .insert(zone.zone_id.clone(), zone.volume_control.is_some());
                    aggregate.zones.insert(zone.zone_id.clone(), zone);
                }

                BusEvent::ZoneUpdated {
                    zone_id,
                    display_name,
                    state,
                } => {
                    debug!("Zone updated: {}", zone_id);
                    let mut aggregate = self.state.write().await;
                    if aggregate.projected(zone_id.as_str()) {
                        continue;
                    }
                    if let Some(zone) = aggregate.zones.get_mut(zone_id.as_str()) {
                        zone.zone_name = display_name;
                        zone.state = state.as_str().into();
                        // State and metadata arrive separately. On a new Play
                        // the existing title can still be the stopped track.
                        self.observed_playback.record_state(
                            zone_id.as_str(),
                            zone.state,
                            observation_now(),
                        );
                    }
                }

                BusEvent::ZoneRemoved { zone_id } => {
                    debug!("Zone removed: {}", zone_id);
                    let mut aggregate = self.state.write().await;
                    if aggregate.projected(zone_id.as_str()) {
                        // HQPlayer also explicitly withdraws its old zone on endpoint reconfiguration.
                        if zone_id.source() != "hqplayer" {
                            continue;
                        }
                    } else {
                        self.observed_playback
                            .remove_zone(zone_id.as_str(), observation_now());
                    }
                    aggregate.zones.remove(zone_id.as_str());
                    aggregate.volume_capabilities.remove(zone_id.as_str());
                }

                BusEvent::ProviderAccountUpdated { provider, account } => {
                    debug!("Provider account updated: {}", provider);
                    let mut accounts = self.provider_accounts.write().await;
                    if account.is_none()
                        || accounts.get(&provider).map(|a| &a.id) != account.as_ref().map(|a| &a.id)
                    {
                        self.observed_playback.clear_provider(&provider);
                    }
                    if let Some(account) = account {
                        accounts.insert(provider, account);
                    } else {
                        accounts.remove(&provider);
                    }
                }

                BusEvent::AdapterError { adapter, error } => {
                    debug!("Adapter error: {}: {}", adapter, error);
                    self.adapter_errors.write().await.insert(adapter, error);
                }

                BusEvent::AdapterConnected { adapter, .. } => {
                    self.adapter_errors.write().await.remove(&adapter);
                }

                BusEvent::NowPlayingChanged {
                    zone_id,
                    title,
                    artist,
                    album,
                    image_key,
                } => {
                    debug!("Now playing changed: {}", zone_id);
                    let mut aggregate = self.state.write().await;
                    if aggregate.projected(zone_id.as_str()) {
                        continue;
                    }
                    if let Some(zone) = aggregate.zones.get_mut(zone_id.as_str()) {
                        // All fields absent is the explicit clear sentinel emitted by
                        // adapters whose complete snapshot reports no current track. Do
                        // not turn it into an empty `Some(NowPlaying)`: that would retain a
                        // phantom track in every API projection until the next song starts.
                        if title.is_none()
                            && artist.is_none()
                            && album.is_none()
                            && image_key.is_none()
                        {
                            zone.now_playing = None;
                        } else {
                            // Preserve fields this compatibility event cannot carry when it describes
                            // the same track as the canonical snapshot. A changed identity drops
                            // metadata so details from the previous track cannot leak forward.
                            let same_track = zone.now_playing.as_ref().is_some_and(|np| {
                                title.as_deref().unwrap_or_default() == np.title
                                    && artist.as_deref().unwrap_or_default() == np.artist
                                    && album.as_deref().unwrap_or_default() == np.album
                            });
                            let (seek_position, duration, metadata, repeat_mode, shuffle) = zone
                                .now_playing
                                .as_ref()
                                .map(|np| {
                                    (
                                        np.seek_position,
                                        np.duration,
                                        same_track.then(|| np.metadata.clone()).flatten(),
                                        np.repeat_mode,
                                        np.shuffle,
                                    )
                                })
                                .unwrap_or((None, None, None, None, None));
                            zone.now_playing = Some(NowPlaying {
                                title: title.unwrap_or_default(),
                                artist: artist.unwrap_or_default(),
                                album: album.unwrap_or_default(),
                                image_key,
                                seek_position,
                                duration,
                                metadata,
                                repeat_mode,
                                shuffle,
                            });
                        }
                        self.observed_playback.record_zone(zone, observation_now());
                    }
                }

                BusEvent::PlaybackModesChanged {
                    zone_id,
                    repeat_mode,
                    shuffle,
                } => {
                    debug!("Playback modes changed: {}", zone_id);
                    if let Some(zone) = self.state.write().await.zones.get_mut(zone_id.as_str()) {
                        if let Some(ref mut now_playing) = zone.now_playing {
                            now_playing.repeat_mode = repeat_mode;
                            now_playing.shuffle = shuffle;
                        }
                    }
                }

                BusEvent::VolumeChanged {
                    output_id,
                    value,
                    is_muted,
                } => {
                    debug!(
                        "Volume changed: {} = {} (muted: {})",
                        output_id, value, is_muted
                    );
                    // Update every zone that publishes this output. All adapters must use
                    // prefixed output_ids (e.g., "lms:xx:xx:xx", "roon:output-id"); the lint test
                    // `bus_events_use_prefixed_output_ids` enforces this.
                    //
                    // Every match, not the first (#775): several zones may legitimately share one
                    // output, and stopping early left the rest reporting a stale level.
                    let mut aggregate = self.state.write().await;
                    let AggregateState {
                        zones,
                        projection_entries,
                        ..
                    } = &mut *aggregate;
                    let mut applied = false;
                    for zone in zones.values_mut() {
                        if let Some(vc) = zone.volume_control.as_mut() {
                            if vc.output_id.as_deref() == Some(output_id.as_str())
                                && !has_zone_projection(projection_entries, &zone.zone_id)
                            {
                                vc.value = value;
                                vc.is_muted = is_muted;
                                applied = true;
                            }
                        }
                    }
                    if !applied {
                        continue;
                    }
                }

                BusEvent::DeviceObserved { device } => {
                    let mut device = *device;
                    let announcements = {
                        let mut aggregate = self.state.write().await;
                        aggregate.apply_ceiling(&mut device);
                        let key = device.device_id.to_string();
                        let before = surfaced_facts(aggregate.devices.get(&key));
                        let after = surfaced_facts(Some(&device));
                        let volume_changed = aggregate
                            .devices
                            .get(&key)
                            .map(|previous| {
                                (previous.volume.value, previous.volume.is_muted)
                                    != (device.volume.value, device.volume.is_muted)
                            })
                            .unwrap_or(true);
                        let volume = device.volume_control();
                        aggregate.devices.insert(key.clone(), device);
                        let zone_ids = aggregate.zones_linked_to(&key);
                        if zone_ids.is_empty() || before == after {
                            None
                        } else {
                            let summary = zone_ids
                                .first()
                                .and_then(|zone_id| aggregate.linked_summary(zone_id));
                            Some((zone_ids, summary, volume, volume_changed))
                        }
                    };
                    #[cfg(feature = "standalone")]
                    self.notify_companion();
                    if let Some((zone_ids, summary, volume, volume_changed)) = announcements {
                        if let (true, Some(control)) = (volume_changed, volume.as_ref()) {
                            // Compatibility hint for consumers that match volume by output id
                            // (web UI, MQTT). The aggregator never applies this back to the device:
                            // device state is owned by `DeviceObserved` alone.
                            if let Some(output_id) = control.output_id.clone() {
                                self.bus.publish(BusEvent::VolumeChanged {
                                    output_id,
                                    value: control.value,
                                    is_muted: control.is_muted,
                                });
                            }
                        }
                        self.bus.publish(BusEvent::LinkedDeviceChanged {
                            zone_ids,
                            device: summary,
                            volume_control: volume,
                        });
                    }
                }

                BusEvent::DeviceRemoved { device_id } => {
                    let announcement = {
                        let mut aggregate = self.state.write().await;
                        if aggregate.devices.remove(device_id.as_str()).is_none() {
                            None
                        } else {
                            let zone_ids = aggregate.zones_linked_to(device_id.as_str());
                            let summary = zone_ids
                                .first()
                                .and_then(|zone_id| aggregate.linked_summary(zone_id));
                            (!zone_ids.is_empty()).then_some((zone_ids, summary))
                        }
                    };
                    #[cfg(feature = "standalone")]
                    self.notify_companion();
                    if let Some((zone_ids, summary)) = announcement {
                        self.bus.publish(BusEvent::LinkedDeviceChanged {
                            zone_ids,
                            device: summary,
                            volume_control: None,
                        });
                    }
                }

                BusEvent::VolumeCapabilityChanged { zone_id, supported } => {
                    debug!("Volume capability changed: {} = {}", zone_id, supported);
                    let mut aggregate = self.state.write().await;
                    if aggregate.zones.contains_key(zone_id.as_str()) {
                        aggregate
                            .volume_capabilities
                            .insert(zone_id.to_string(), supported);
                    }
                }

                BusEvent::SeekPositionChanged { zone_id, position } => {
                    debug!("Seek position changed: {} = {}", zone_id, position);
                    let mut aggregate = self.state.write().await;
                    if aggregate.projected(zone_id.as_str()) {
                        continue;
                    }
                    if let Some(zone) = aggregate.zones.get_mut(zone_id.as_str()) {
                        if let Some(np) = &mut zone.now_playing {
                            np.seek_position = Some(position as f64);
                            self.observed_playback.record_zone(zone, observation_now());
                        }
                    }
                }

                BusEvent::AdapterStopping { adapter, .. } => {
                    info!("Flushing zones for adapter: {}", adapter);
                    let prefix = format!("{}:", adapter);

                    // Remove all zones with this prefix
                    let zone_ids = {
                        let mut aggregate = self.state.write().await;
                        let zone_ids: Vec<String> = aggregate
                            .zones
                            .keys()
                            .filter(|k| k.starts_with(&prefix))
                            .cloned()
                            .collect();

                        for zone_id in &zone_ids {
                            aggregate.zones.remove(zone_id);
                            aggregate.volume_capabilities.remove(zone_id);
                        }
                        zone_ids
                    };

                    self.observed_playback.clear_provider(&adapter);

                    // Publish flush acknowledgment
                    self.bus.publish(BusEvent::ZonesFlushed {
                        adapter: adapter.clone(),
                        zone_ids,
                    });
                    self.provider_accounts.write().await.remove(&adapter);
                    self.adapter_errors.write().await.remove(&adapter);
                }

                BusEvent::ShuttingDown { .. } => {
                    info!("ZoneAggregator shutting down");
                    break;
                }

                _ => {
                    // Ignore other events
                }
            }
            #[cfg(feature = "standalone")]
            if room_changed {
                self.notify_companion();
            }
        }

        info!("ZoneAggregator stopped");
    }

    /// Get all zones, with linked device volume composed in (see `AggregateState::effective_zone`).
    pub async fn get_zones(&self) -> Vec<Zone> {
        let aggregate = self.state.read().await;
        aggregate
            .zones
            .values()
            .map(|zone| aggregate.effective_zone(zone))
            .collect()
    }

    /// Get zones for a specific adapter
    pub async fn get_zones_by_adapter(&self, adapter: &str) -> Vec<Zone> {
        let prefix = format!("{}:", adapter);
        let aggregate = self.state.read().await;
        aggregate
            .zones
            .values()
            .filter(|z| z.zone_id.starts_with(&prefix))
            .map(|zone| aggregate.effective_zone(zone))
            .collect()
    }

    /// Get a specific zone, with linked device volume composed in.
    pub async fn get_zone(&self, zone_id: &str) -> Option<Zone> {
        let aggregate = self.state.read().await;
        aggregate
            .zones
            .get(zone_id)
            .map(|zone| aggregate.effective_zone(zone))
    }

    /// Return whether the current device observation says this zone can accept
    /// volume commands. This is separate from `Zone::volume_control`, whose
    /// numeric value is absent when a provider reports support but no current
    /// volume value.
    ///
    /// For a zone linked to a device, the device answers: the provider's own volume is not the
    /// gain stage the user drives once the zone is linked.
    pub async fn has_volume_control(&self, zone_id: &str) -> Option<bool> {
        let aggregate = self.state.read().await;
        let zone = aggregate.zones.get(zone_id)?;
        if let Some(binding) = aggregate.device_binding(zone_id) {
            return Some(binding.volume_control().is_some());
        }
        Some(
            aggregate
                .volume_capabilities
                .get(zone_id)
                .copied()
                .unwrap_or_else(|| zone.volume_control.is_some()),
        )
    }

    // =========================================================================
    // Devices (#774, alpha)
    // =========================================================================

    /// Every currently observed device, ordered by id.
    pub async fn get_devices(&self) -> Vec<Device> {
        let mut devices: Vec<Device> = self.state.read().await.devices.values().cloned().collect();
        devices.sort_by(|a, b| a.device_id.cmp(&b.device_id));
        devices
    }

    /// One observed device.
    pub async fn get_device(&self, device_id: &DeviceId) -> Option<Device> {
        self.state
            .read()
            .await
            .devices
            .get(device_id.as_str())
            .cloned()
    }

    /// Every installed link, ordered by zone id.
    pub async fn get_device_links(&self) -> Vec<DeviceLink> {
        let mut links: Vec<DeviceLink> = self
            .state
            .read()
            .await
            .device_links
            .values()
            .cloned()
            .collect();
        links.sort_by(|a, b| a.zone_id.cmp(&b.zone_id));
        links
    }

    /// Resolve the configured owner and its observation under one read lock,
    /// so a concurrent relink cannot combine one device's identity with another's state.
    pub async fn zone_device_binding(&self, zone_id: &str) -> Option<ZoneDeviceBinding> {
        self.state.read().await.device_binding(zone_id)
    }

    /// The link for one zone.
    pub async fn get_device_link(&self, zone_id: &str) -> Option<DeviceLink> {
        self.state.read().await.device_links.get(zone_id).cloned()
    }

    /// The device facts one zone surfaces, when it is linked.
    pub async fn linked_device(&self, zone_id: &str) -> Option<LinkedDeviceSummary> {
        self.state.read().await.linked_summary(zone_id)
    }

    /// Replace the installed links and ceilings with a document that has **already been
    /// persisted**, and announce the zones whose surfaced device changed.
    ///
    /// The device service is the only caller: it persists first, then installs, so the read
    /// truth never runs ahead of the durable one.
    pub async fn install_device_configuration(
        &self,
        links: Vec<DeviceLink>,
        ceilings: HashMap<DeviceId, f32>,
    ) {
        let announcements = {
            let mut aggregate = self.state.write().await;
            let before: HashMap<
                String,
                (
                    Option<LinkedDeviceSummary>,
                    Option<crate::bus::VolumeControl>,
                ),
            > = aggregate
                .device_links
                .keys()
                .chain(links.iter().map(|link| &link.zone_id))
                .map(|zone_id| {
                    (
                        zone_id.clone(),
                        (
                            aggregate.linked_summary(zone_id),
                            aggregate
                                .zones
                                .get(zone_id)
                                .and_then(|zone| aggregate.effective_zone(zone).volume_control),
                        ),
                    )
                })
                .collect();
            aggregate.device_links = links
                .into_iter()
                .map(|link| (link.zone_id.clone(), link))
                .collect();
            aggregate.device_ceilings = ceilings
                .into_iter()
                .map(|(device_id, ceiling)| (device_id.to_string(), ceiling))
                .collect();
            let mut devices = std::mem::take(&mut aggregate.devices);
            for device in devices.values_mut() {
                aggregate.apply_ceiling(device);
            }
            aggregate.devices = devices;
            let mut announcements = Vec::new();
            for (zone_id, previous) in before {
                let summary = aggregate.linked_summary(&zone_id);
                let volume = aggregate
                    .zones
                    .get(&zone_id)
                    .and_then(|zone| aggregate.effective_zone(zone).volume_control);
                if previous != (summary.clone(), volume.clone()) {
                    announcements.push((zone_id, summary, volume));
                }
            }
            announcements.sort_by(|a, b| a.0.cmp(&b.0));
            announcements
        };
        #[cfg(feature = "standalone")]
        self.notify_companion();
        for (zone_id, device, volume_control) in announcements {
            self.bus.publish(BusEvent::LinkedDeviceChanged {
                zone_ids: vec![zone_id],
                device,
                volume_control,
            });
        }
    }

    /// Get now playing for a zone
    pub async fn get_now_playing(&self, zone_id: &str) -> Option<NowPlaying> {
        self.state
            .read()
            .await
            .zones
            .get(zone_id)
            .and_then(|z| z.now_playing.clone())
    }

    /// Get zone count
    pub async fn zone_count(&self) -> usize {
        self.state.read().await.zones.len()
    }

    /// Get the last non-secret account identity reported by a provider.
    pub async fn get_provider_account(&self, provider: &str) -> Option<ProviderAccount> {
        self.provider_accounts.read().await.get(provider).cloned()
    }

    /// Get the last backend error reported by an adapter, if any.
    pub async fn get_adapter_error(&self, adapter: &str) -> Option<String> {
        self.adapter_errors.read().await.get(adapter).cloned()
    }

    /// An opt-in grants only this period of authorization. A later opt-in
    /// never revives work admitted before a disable.
    pub fn set_roon_native_writes(&self, enabled: bool) {
        self.roon_native_write_grant.send_if_modified(|grant| {
            if enabled == grant.is_some() {
                return false;
            }
            if enabled {
                *grant = Some(CancellationToken::new());
            } else if let Some(previous) = grant.take() {
                previous.cancel();
            }
            true
        });
    }

    pub(crate) fn roon_native_write_grant(&self) -> Option<CancellationToken> {
        self.roon_native_write_grant.borrow().clone()
    }

    #[cfg(feature = "standalone")]
    pub(crate) fn select_phone_roon(&self, lease: CancellationToken, listener: Option<String>) {
        self.phone_roon
            .send_replace(Some(PhoneRoon { lease, listener }));
    }

    #[cfg(feature = "standalone")]
    pub(crate) fn phone_direct(&self) -> bool {
        self.phone_roon
            .borrow()
            .as_ref()
            .is_some_and(|s| !s.lease.is_cancelled())
    }

    #[cfg(feature = "standalone")]
    pub(crate) fn phone_listener(&self) -> Option<Option<String>> {
        self.phone_roon
            .borrow()
            .as_ref()
            .filter(|s| !s.lease.is_cancelled())
            .map(|s| s.listener.clone())
    }

    /// Only a temporary session owns rooms. A paired worker adds capabilities
    /// but never takes standard transport away from the extension.
    pub(crate) async fn temporary_roon_epoch(&self) -> Option<u64> {
        let state = self.state.read().await;
        match &state.projection_entries.get(PROJECTION_KEY)?.1 {
            ProjectionPayload::RoonSupplemental(Some(RoonSupplementalObservation::Ready {
                temporary: true,
                epoch,
                ..
            })) => Some(*epoch),
            _ => None,
        }
    }

    /// Read the private Roon supplemental projection; never part of zone/transport state.
    /// The session supplies readiness, not write policy. Discovery overlays live authorization.
    pub async fn roon_supplemental(&self) -> Option<RoonSupplementalObservation> {
        let state = self.state.read().await;
        let Some((_, ProjectionPayload::RoonSupplemental(observation))) =
            state.projection_entries.get(PROJECTION_KEY)
        else {
            return None;
        };
        let mut observation = observation.clone();
        if let Some(RoonSupplementalObservation::Ready { writes_enabled, .. }) = &mut observation {
            *writes_enabled &= self.roon_native_write_grant.borrow().is_some();
        }
        observation
    }

    /// Return the aggregator-owned state for one configured HQPlayer instance.
    pub async fn get_hqplayer_snapshot(&self, instance_name: &str) -> Option<HqpSnapshot> {
        self.state
            .read()
            .await
            .hqplayer_snapshots
            .get(instance_name)
            .cloned()
    }

    /// Return every aggregator-owned HQPlayer instance snapshot.
    pub async fn get_hqplayer_snapshots(&self) -> Vec<HqpSnapshot> {
        self.state
            .read()
            .await
            .hqplayer_snapshots
            .values()
            .cloned()
            .collect()
    }

    /// The committed output-routing document for one exact HQPlayer instance, if any.
    pub async fn get_hqplayer_outputs(&self, instance_name: &str) -> Option<HqpOutputProjection> {
        self.state
            .read()
            .await
            .hqplayer_outputs
            .get(instance_name)
            .cloned()
    }

    /// Attach a coherent advanced-control read to the exact native snapshot it extends.
    pub async fn publish_hqplayer_advanced(
        &self,
        instance_name: &str,
        advanced: HqpAdvancedOptionsSnapshot,
    ) -> bool {
        let mut snapshots = self.state.write().await;
        let Some(snapshot) = snapshots.hqplayer_snapshots.get_mut(instance_name) else {
            return false;
        };
        if snapshot.observation.execution_target != advanced.execution_target {
            return false;
        }
        snapshot.observation.pipeline = advanced.pipeline.clone();
        snapshot.advanced = Some(advanced);
        snapshot.revision = snapshot.revision.saturating_add(1);
        true
    }

    /// Publish the browser lane's named-profile inventory or its explicit failure.
    pub async fn publish_hqplayer_profiles(
        &self,
        instance_name: &str,
        result: Result<Vec<HqpProfile>, String>,
    ) -> bool {
        let mut snapshots = self.state.write().await;
        let Some(snapshot) = snapshots.hqplayer_snapshots.get_mut(instance_name) else {
            return false;
        };
        match result {
            Ok(profiles) => {
                snapshot.profiles = Some(profiles);
                snapshot.profiles_error = None;
            }
            Err(error) => {
                snapshot.profiles_error = Some(error);
            }
        }
        snapshot.revision = snapshot.revision.saturating_add(1);
        true
    }

    /// The reliable projection actor commits through this method; it is deliberately the only
    /// owner of projection revisions, cursors, and entries. The runtime is only ingress plus a
    /// command ledger, so it cannot race this aggregate with a second authoritative view.
    async fn commit_reliable_projection(&self, update: ProjectionUpdate) -> ProjectionCommit {
        let source_identity = update.source.identity();
        // The profile lane never carries zones or command readbacks. Normalize
        // the bounded export before locking the room state; only publish it
        // after the same epoch/sequence checks as every other projection.
        let mut history =
            match update.entries.as_slice() {
                [ProjectionEntry {
                    key,
                    payload: ProjectionPayload::RoonHistory(rows),
                }] if update.source.adapter == "roon"
                    && update.source.instance.as_deref() == Some("history")
                    && key == crate::adapters::roon::history::HISTORY_KEY
                    && update.kind == ProjectionKind::Snapshot
                    && update.caused_by.is_none() =>
                {
                    Some(rows.as_ref().map(|rows| {
                        PlaybackObservationHistory::prepare_roon(rows, observation_now())
                    }))
                }
                _ => None,
            };
        let mut aggregate = self.state.write().await;

        if let Some(cursor) = aggregate.source_cursors.get_mut(&source_identity) {
            if update.source.epoch < cursor.epoch
                || (update.source.epoch == cursor.epoch && update.sequence <= cursor.sequence)
            {
                return ProjectionCommit::StaleIgnored {
                    current_epoch: cursor.epoch,
                    current_sequence: cursor.sequence,
                };
            }
            if update.source.epoch == cursor.epoch
                && update.sequence > cursor.sequence.saturating_add(1)
                && update.kind == ProjectionKind::Delta
            {
                let expected_sequence = cursor.sequence.saturating_add(1);
                cursor.freshness = ProjectionFreshness::Reconciling;
                return ProjectionCommit::GapDetected {
                    expected_sequence,
                    received_sequence: update.sequence,
                };
            }
        }

        aggregate.projection_revision = aggregate.projection_revision.saturating_add(1);
        let revision = aggregate.projection_revision;
        aggregate.source_cursors.insert(
            source_identity,
            ProjectionCursor {
                epoch: update.source.epoch,
                sequence: update.sequence,
                freshness: ProjectionFreshness::Fresh,
            },
        );
        let mut changed_zones = Vec::new();
        let mut removed_zones = Vec::new();
        #[cfg(feature = "standalone")]
        let mut companion_changed = false;
        for ProjectionEntry { key, payload } in update.entries {
            match &payload {
                ProjectionPayload::RoonHistory(_) => {
                    if let Some(rows) = history.take() {
                        self.observed_playback.replace_roon(rows);
                    }
                    // The scoped, expiring copy is the only retained copy. Never
                    // retain raw profile identifiers in projection_entries.
                    continue;
                }
                ProjectionPayload::Zone(zone) => {
                    #[cfg(feature = "standalone")]
                    if self.companion_updates.is_some() {
                        companion_changed |=
                            aggregate.zones.get(&zone.zone_id).is_none_or(|previous| {
                                companion_room_facts(previous) != companion_room_facts(zone)
                            });
                    }
                    self.observed_playback.record_zone(zone, observation_now());
                    aggregate.volume_capabilities.remove(&zone.zone_id);
                    aggregate
                        .zones
                        .insert(zone.zone_id.clone(), (**zone).clone());
                    changed_zones.push((**zone).clone());
                }
                ProjectionPayload::ZoneRemoved { zone_id } => {
                    self.observed_playback
                        .remove_zone(zone_id.as_str(), observation_now());
                    aggregate.volume_capabilities.remove(zone_id.as_str());
                    if aggregate.zones.remove(zone_id.as_str()).is_some() {
                        #[cfg(feature = "standalone")]
                        {
                            companion_changed = true;
                        }
                        removed_zones.push(zone_id.clone());
                    }
                }
                ProjectionPayload::HqpObservation(observation) => {
                    let snapshots = &mut aggregate.hqplayer_snapshots;
                    if snapshots
                        .get(&observation.instance_name)
                        .is_none_or(|current| {
                            current.observation.producer_epoch <= observation.producer_epoch
                        })
                    {
                        let previous = snapshots.get(&observation.instance_name);
                        #[cfg(feature = "standalone")]
                        {
                            companion_changed |= previous.is_none_or(|snapshot| {
                                snapshot.presence != HqpSnapshotPresence::Live
                            });
                        }
                        let snapshot_revision =
                            previous.map_or(1, |current| current.revision.saturating_add(1));
                        let same_native_session = previous.is_some_and(|current| {
                            current.observation.execution_target == observation.execution_target
                        });
                        let same_endpoint = previous.is_some_and(|current| {
                            current.observation.execution_target.instance_name
                                == observation.execution_target.instance_name
                                && current.observation.execution_target.endpoint_generation
                                    == observation.execution_target.endpoint_generation
                        });
                        let advanced = same_native_session
                            .then(|| previous.and_then(|current| current.advanced.clone()))
                            .flatten();
                        let profiles = same_endpoint
                            .then(|| previous.and_then(|current| current.profiles.clone()))
                            .flatten();
                        let profiles_error = same_endpoint
                            .then(|| previous.and_then(|current| current.profiles_error.clone()))
                            .flatten();
                        snapshots.insert(
                            observation.instance_name.clone(),
                            HqpSnapshot {
                                observation: (**observation).clone(),
                                advanced,
                                profiles,
                                profiles_error,
                                presence: HqpSnapshotPresence::Live,
                                revision: snapshot_revision,
                                last_failure_at: None,
                            },
                        );
                    }
                }
                ProjectionPayload::HqpAdvanced {
                    instance_name,
                    snapshot,
                } => {
                    if let Some(current) = aggregate.hqplayer_snapshots.get_mut(instance_name) {
                        if current.observation.execution_target == snapshot.execution_target {
                            current.observation.pipeline = snapshot.pipeline.clone();
                            current.advanced = Some((**snapshot).clone());
                            current.revision = current.revision.saturating_add(1);
                        }
                    }
                }
                ProjectionPayload::HqpProfiles {
                    instance_name,
                    result,
                } => {
                    if let Some(current) = aggregate.hqplayer_snapshots.get_mut(instance_name) {
                        match result {
                            Ok(profiles) => {
                                current.profiles = Some(profiles.clone());
                                current.profiles_error = None;
                            }
                            Err(error) => current.profiles_error = Some(error.clone()),
                        }
                        current.revision = current.revision.saturating_add(1);
                    }
                }
                ProjectionPayload::HqpTransientFailure {
                    instance_name,
                    observed_at,
                } => {
                    if let Some(current) = aggregate.hqplayer_snapshots.get_mut(instance_name) {
                        #[cfg(feature = "standalone")]
                        {
                            companion_changed |= current.presence == HqpSnapshotPresence::Live;
                        }
                        current.presence = HqpSnapshotPresence::LastKnown;
                        current.revision = current.revision.saturating_add(1);
                        current.last_failure_at = Some(*observed_at);
                    }
                }
                ProjectionPayload::HqpRemoved {
                    instance_name,
                    producer_epoch,
                } => {
                    if aggregate
                        .hqplayer_snapshots
                        .get(instance_name)
                        .is_some_and(|snapshot| {
                            snapshot.observation.producer_epoch == *producer_epoch
                        })
                    {
                        aggregate.hqplayer_snapshots.remove(instance_name);
                        let zone_id = format!("hqplayer:{instance_name}");
                        self.observed_playback
                            .remove_zone(&zone_id, observation_now());
                        if aggregate.zones.remove(&zone_id).is_some() {
                            removed_zones.push(PrefixedZoneId::hqplayer(instance_name));
                        }
                    }
                    // A retired instance owns no output document either.
                    aggregate.hqplayer_outputs.remove(instance_name);
                }
                ProjectionPayload::HqpOutputs {
                    instance_name,
                    projection,
                } => {
                    let mut committed = (**projection).clone();
                    committed.source_epoch = update.source.epoch;
                    committed.aggregate_revision = revision;
                    // A newer source epoch replaces the old document even when its mutation
                    // revision restarts at zero; within one epoch the revision must never move
                    // backwards through a late publish (telemetry republishes carry the same value);
                    // an older epoch is rejected outright.
                    let admit =
                        aggregate
                            .hqplayer_outputs
                            .get(instance_name)
                            .is_none_or(|current| {
                                committed.source_epoch > current.source_epoch
                                    || (committed.source_epoch == current.source_epoch
                                        && current.output_revision <= committed.output_revision)
                            });
                    if admit {
                        aggregate
                            .hqplayer_outputs
                            .insert(instance_name.clone(), committed);
                    }
                }
                ProjectionPayload::HqpManagerStopped => {
                    self.observed_playback.clear_provider("hqplayer");
                    for snapshot in aggregate.hqplayer_snapshots.values_mut() {
                        snapshot.presence = HqpSnapshotPresence::LastKnown;
                        snapshot.revision = snapshot.revision.saturating_add(1);
                    }
                    // No relay is owned once the manager stopped: retain routes and observations
                    // but withdraw availability and any session claim.
                    for outputs in aggregate.hqplayer_outputs.values_mut() {
                        outputs.availability =
                            crate::adapters::hqplayer::outputs::HqpOutputAvailability::Unavailable {
                                reason: "HQPlayer lifecycle stopped".to_string(),
                                since: observation_now(),
                            };
                        outputs.session = None;
                        outputs.observed_forwarding_destination = None;
                        outputs.aggregate_revision = revision;
                    }
                    aggregate
                        .zones
                        .retain(|zone_id, _| !zone_id.starts_with("hqplayer:"));
                }
                ProjectionPayload::RoonNativeReply(reply) => {
                    // A reply never replaces the session snapshot. A stale session, a
                    // different projection source or a replay cannot deliver private data.
                    if key == PROJECTION_KEY
                        && update.source.adapter == "roon"
                        && update.source.instance.as_deref() == Some("supplemental")
                        && matches!(aggregate.projection_entries.get(PROJECTION_KEY),
                            Some((_, ProjectionPayload::RoonSupplemental(Some(
                                RoonSupplementalObservation::Ready { epoch, .. }
                            )))) if *epoch == update.source.epoch)
                    {
                        reply.commit(update.source.epoch, revision);
                    }
                    continue;
                }
                #[cfg(feature = "standalone")]
                ProjectionPayload::RoonSupplemental(_) if key == PROJECTION_KEY => {
                    companion_changed |= aggregate
                        .projection_entries
                        .get(PROJECTION_KEY)
                        .is_none_or(|(_, previous)| previous != &payload);
                }
                ProjectionPayload::Marker(_) | ProjectionPayload::RoonSupplemental(_) => {}
            }
            aggregate
                .projection_entries
                .insert(key, (revision, payload));
        }
        drop(aggregate);
        #[cfg(feature = "standalone")]
        if companion_changed {
            self.notify_companion();
        }
        // Reliable projection is the canonical mutation lane. Existing in-app bus consumers still
        // receive notifications, but only after the aggregator has committed the complete state
        // they subsequently re-read. Its own subscriber ignores compatibility hints for
        // runtime-owned zone state rather than applying the same observation twice.
        for zone in changed_zones {
            let Some(zone_id) = PrefixedZoneId::parse(&zone.zone_id) else {
                tracing::error!(zone_id = %zone.zone_id, "reliable projection contained an invalid zone id");
                continue;
            };
            // The full lifecycle hint invalidates MCP's zone-list resource; the granular hints
            // below drive the existing browser/SSE refresh predicates.
            self.bus
                .publish(BusEvent::ZoneDiscovered { zone: zone.clone() });
            self.bus.publish(BusEvent::ZoneUpdated {
                zone_id: zone_id.clone(),
                display_name: zone.zone_name.clone(),
                state: zone.state.to_string(),
            });
            if let Some(now_playing) = &zone.now_playing {
                self.bus.publish(BusEvent::NowPlayingChanged {
                    zone_id: zone_id.clone(),
                    title: Some(now_playing.title.clone()),
                    artist: Some(now_playing.artist.clone()),
                    album: Some(now_playing.album.clone()),
                    image_key: now_playing.image_key.clone(),
                });
                if let Some(position) = now_playing.seek_position {
                    self.bus.publish(BusEvent::SeekPositionChanged {
                        zone_id: zone_id.clone(),
                        position: position.round() as i64,
                    });
                }
            }
            if let Some(volume) = &zone.volume_control {
                self.bus.publish(BusEvent::VolumeChanged {
                    output_id: volume
                        .output_id
                        .clone()
                        .unwrap_or_else(|| zone.zone_id.clone()),
                    value: volume.value,
                    is_muted: volume.is_muted,
                });
            }
        }
        for zone_id in removed_zones {
            self.bus.publish(BusEvent::ZoneRemoved { zone_id });
        }
        ProjectionCommit::Committed { revision }
    }

    #[cfg(test)]
    async fn projection_revision(&self) -> u64 {
        self.state.read().await.projection_revision
    }

    #[cfg(test)]
    async fn projection_entry(&self, key: &str) -> Option<(u64, ProjectionPayload)> {
        self.state.read().await.projection_entries.get(key).cloned()
    }

    #[cfg(test)]
    async fn projection_freshness(&self, source: &ProjectionSource) -> Option<ProjectionFreshness> {
        self.state
            .read()
            .await
            .source_cursors
            .get(&source.identity())
            .map(|cursor| cursor.freshness)
    }
}

#[async_trait::async_trait]
impl ProjectionCommitter for ZoneAggregator {
    async fn commit_projection(&self, update: ProjectionUpdate) -> ProjectionCommit {
        self.commit_reliable_projection(update).await
    }
}

#[async_trait::async_trait]
impl HqpNativeObservationSink for ZoneAggregator {
    async fn manager_started(&self) -> anyhow::Result<()> {
        Ok(())
    }

    async fn observed(&self, observation: HqpNativeObservation) -> anyhow::Result<()> {
        let mut aggregate = self.state.write().await;
        let snapshots = &mut aggregate.hqplayer_snapshots;
        if snapshots
            .get(&observation.instance_name)
            .is_some_and(|current| current.observation.producer_epoch > observation.producer_epoch)
        {
            return Ok(());
        }
        aggregate
            .zones
            .insert(observation.zone.zone_id.clone(), observation.zone.clone());
        let snapshots = &mut aggregate.hqplayer_snapshots;
        let previous = snapshots.get(&observation.instance_name);
        let revision = previous.map_or(1, |current| current.revision.saturating_add(1));
        let same_native_session = previous.is_some_and(|current| {
            current.observation.execution_target == observation.execution_target
        });
        let same_endpoint = previous.is_some_and(|current| {
            current.observation.execution_target.instance_name
                == observation.execution_target.instance_name
                && current.observation.execution_target.endpoint_generation
                    == observation.execution_target.endpoint_generation
        });
        let advanced = same_native_session
            .then(|| previous.and_then(|current| current.advanced.clone()))
            .flatten();
        let profiles = same_endpoint
            .then(|| previous.and_then(|current| current.profiles.clone()))
            .flatten();
        let profiles_error = same_endpoint
            .then(|| previous.and_then(|current| current.profiles_error.clone()))
            .flatten();
        snapshots.insert(
            observation.instance_name.clone(),
            HqpSnapshot {
                observation,
                advanced,
                profiles,
                profiles_error,
                presence: HqpSnapshotPresence::Live,
                revision,
                last_failure_at: None,
            },
        );
        Ok(())
    }

    async fn advanced_observed(
        &self,
        instance_name: &str,
        snapshot: HqpAdvancedOptionsSnapshot,
    ) -> anyhow::Result<()> {
        if self
            .publish_hqplayer_advanced(instance_name, snapshot)
            .await
        {
            Ok(())
        } else {
            anyhow::bail!("HQPlayer instance {instance_name:?} changed before advanced publication")
        }
    }

    async fn profiles_observed(
        &self,
        instance_name: &str,
        result: Result<Vec<HqpProfile>, String>,
    ) -> anyhow::Result<()> {
        if self.publish_hqplayer_profiles(instance_name, result).await {
            Ok(())
        } else {
            anyhow::bail!("HQPlayer instance {instance_name:?} changed before profile publication")
        }
    }

    async fn transient_failure(
        &self,
        instance_name: &str,
        observed_at: std::time::SystemTime,
    ) -> anyhow::Result<()> {
        if let Some(snapshot) = self
            .state
            .write()
            .await
            .hqplayer_snapshots
            .get_mut(instance_name)
        {
            snapshot.presence = HqpSnapshotPresence::LastKnown;
            snapshot.revision = snapshot.revision.saturating_add(1);
            snapshot.last_failure_at = Some(observed_at);
        }
        Ok(())
    }

    async fn outputs_observed(
        &self,
        instance_name: &str,
        mut projection: HqpOutputProjection,
        _caused_by: Option<CommandId>,
    ) -> anyhow::Result<()> {
        let mut aggregate = self.state.write().await;
        projection.aggregate_revision = aggregate.projection_revision;
        if aggregate
            .hqplayer_outputs
            .get(instance_name)
            .is_none_or(|current| current.output_revision <= projection.output_revision)
        {
            aggregate
                .hqplayer_outputs
                .insert(instance_name.to_string(), projection);
        }
        Ok(())
    }

    async fn instance_removed(
        &self,
        instance_name: &str,
        producer_epoch: u64,
    ) -> anyhow::Result<()> {
        let mut aggregate = self.state.write().await;
        let snapshots = &mut aggregate.hqplayer_snapshots;
        if snapshots
            .get(instance_name)
            .is_some_and(|snapshot| snapshot.observation.producer_epoch == producer_epoch)
        {
            snapshots.remove(instance_name);
        }
        aggregate.hqplayer_outputs.remove(instance_name);
        Ok(())
    }

    async fn manager_stopped(&self) -> anyhow::Result<()> {
        for snapshot in self.state.write().await.hqplayer_snapshots.values_mut() {
            snapshot.presence = HqpSnapshotPresence::LastKnown;
            snapshot.revision = snapshot.revision.saturating_add(1);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::hqplayer::{
        HqpNativeExecutionTarget, HqpNativeMetadata, HqpNativeObservation,
        HqpNativeObservationSink, HqpNativeSelection, HqpNativeTransportState, HqpNativeVolume,
    };
    use std::time::{Duration, SystemTime};

    fn observation(epoch: u64, selected_mode: &str) -> HqpNativeObservation {
        HqpNativeObservation {
            instance_name: "main".to_string(),
            instance_label: Some("Listening room".to_string()),
            product_version: Some("6.0.4".to_string()),
            producer_epoch: epoch,
            execution_target: HqpNativeExecutionTarget {
                instance_name: "main".to_string(),
                producer_epoch: epoch,
                endpoint_generation: 1,
                transport_generation: epoch,
            },
            observed_at: SystemTime::UNIX_EPOCH + Duration::from_secs(epoch),
            zone: projected_zone("hqplayer:main"),
            connection: crate::adapters::hqplayer::HqpConnectionStatus {
                connected: true,
                host: Some("127.0.0.1".to_string()),
                port: 4321,
                web_port: 8088,
                info: None,
            },
            pipeline: crate::adapters::hqplayer::PipelineStatus::default(),
            active_profile: None,
            transport: HqpNativeTransportState::Stopped,
            metadata: HqpNativeMetadata {
                track_id: None,
                title: None,
                artist: None,
                album: None,
            },
            volume: HqpNativeVolume {
                value_db: -18.5,
                min_db: -60.0,
                max_db: 0.0,
                step_db: Some(0.5),
                enabled: true,
                adaptive: false,
            },
            mode_is_source: selected_mode == "[source]",
            mode: HqpNativeSelection {
                selected: selected_mode.to_string(),
                choices: vec![
                    "[source]".to_string(),
                    "PCM".to_string(),
                    "SDM (DSD)".to_string(),
                ],
            },
            filter_1x: HqpNativeSelection {
                selected: "poly-sinc-gauss-long".to_string(),
                choices: vec!["poly-sinc-gauss-long".to_string()],
            },
            filter_nx: HqpNativeSelection {
                selected: "poly-sinc-gauss-hires-lp".to_string(),
                choices: vec!["poly-sinc-gauss-hires-lp".to_string()],
            },
            shaper: HqpNativeSelection {
                selected: "ASDM7EC-fast".to_string(),
                choices: vec!["ASDM7EC-fast".to_string()],
            },
            rate: HqpNativeSelection {
                selected: "0".to_string(),
                choices: vec!["0".to_string(), "11289600".to_string()],
            },
        }
    }

    fn projected_zone(zone_id: &str) -> Zone {
        Zone {
            zone_id: zone_id.to_string(),
            zone_name: zone_id.to_string(),
            state: crate::bus::PlaybackState::Stopped,
            volume_control: None,
            now_playing: None,
            source: "hqplayer".to_string(),
            is_controllable: true,
            is_seekable: true,
            last_updated: 0,
            is_play_allowed: true,
            is_pause_allowed: true,
            is_next_allowed: true,
            is_previous_allowed: true,
        }
    }

    fn source(epoch: u64) -> ProjectionSource {
        ProjectionSource {
            adapter: "hqplayer".to_string(),
            instance: Some("main".to_string()),
            epoch,
        }
    }

    fn projection(
        source: ProjectionSource,
        sequence: u64,
        kind: ProjectionKind,
        entries: Vec<ProjectionEntry>,
    ) -> ProjectionUpdate {
        ProjectionUpdate {
            source,
            sequence,
            kind,
            caused_by: None,
            entries,
        }
    }

    fn outputs_document(revision: u64) -> crate::adapters::hqplayer::outputs::HqpOutputProjection {
        use crate::adapters::hqplayer::outputs::*;
        HqpOutputProjection {
            zone_id: "hqplayer:main".into(),
            instance: "main".into(),
            source_epoch: 0,
            aggregate_revision: 0,
            output_revision: revision,
            route_generation: 1,
            availability: HqpOutputAvailability::Available,
            relay: HqpRelayConfigView {
                enabled: true,
                adapter_name: DEFAULT_ADAPTER_NAME.into(),
                virtual_device_id: VIRTUAL_DEVICE_ID.into(),
                bind: Some("127.0.0.1:43210".into()),
                hqp_allow: vec![],
                discovery_interface: None,
                discovery_port: DEFAULT_NAA_PORT,
                discovery_responder: None,
            },
            routes: vec![HqpOutputRoute {
                route_id: format!("r-{revision}"),
                name: "A".into(),
                host: "192.0.2.30".into(),
                port: 43210,
                device_id: None,
                imported_from: None,
            }],
            selected_route_id: Some(format!("r-{revision}")),
            desired_destination: None,
            observed_forwarding_destination: None,
            metadata_source_zone_id: None,
            session: Some(HqpRelaySessionView {
                session_id: 1,
                route_id: format!("r-{revision}"),
                route_generation: 1,
                state: "forwarding".into(),
                peer: String::new(),
                connected_at: 0,
                bytes_to_naa: 1,
                bytes_from_naa: 1,
                initialized: true,
                started: true,
                current_stream_audio_bytes: 100,
            }),
            discovery: None,
            dac_observations: vec![],
            native: HqpNativeControlView::default(),
            current_operation_id: None,
            operations: vec![],
            last_error: None,
            observed_at: 0,
        }
    }

    fn outputs_update(epoch: u64, sequence: u64, revision: u64) -> ProjectionUpdate {
        projection(
            source(epoch),
            sequence,
            ProjectionKind::Snapshot,
            vec![ProjectionEntry {
                key: "hqplayer:main".to_string(),
                payload: ProjectionPayload::HqpOutputs {
                    instance_name: "main".to_string(),
                    projection: Box::new(outputs_document(revision)),
                },
            }],
        )
    }

    /// A restarted producer (new source epoch) legitimately restarts its mutation revision at
    /// zero and must replace the previous epoch's document; within one epoch the revision never
    /// moves backwards; an older epoch is stale and ignored by the cursor.
    #[tokio::test]
    async fn output_documents_replace_by_epoch_first_then_by_revision() {
        let aggregator = ZoneAggregator::new(crate::bus::create_bus());
        ProjectionCommitter::commit_projection(&aggregator, outputs_update(1, 1, 5)).await;
        let committed = aggregator
            .get_hqplayer_outputs("main")
            .await
            .expect("committed");
        assert_eq!((committed.source_epoch, committed.output_revision), (1, 5));

        // Same epoch, lower revision (a late republish): kept out.
        ProjectionCommitter::commit_projection(&aggregator, outputs_update(1, 2, 4)).await;
        assert_eq!(
            aggregator
                .get_hqplayer_outputs("main")
                .await
                .map(|p| p.output_revision),
            Some(5)
        );
        // Same epoch, equal revision (telemetry republish): admitted.
        ProjectionCommitter::commit_projection(&aggregator, outputs_update(1, 3, 5)).await;
        let same = aggregator
            .get_hqplayer_outputs("main")
            .await
            .expect("still committed");
        assert_eq!(same.output_revision, 5);
        assert!(same.aggregate_revision >= 3);

        // New epoch, revision restarts at 0: replaces the old epoch's revision 5.
        ProjectionCommitter::commit_projection(&aggregator, outputs_update(2, 1, 0)).await;
        let replaced = aggregator
            .get_hqplayer_outputs("main")
            .await
            .expect("replaced");
        assert_eq!((replaced.source_epoch, replaced.output_revision), (2, 0));
        assert_eq!(replaced.selected_route_id.as_deref(), Some("r-0"));

        // Old epoch arriving late is stale at the cursor and never reaches the document.
        assert!(matches!(
            ProjectionCommitter::commit_projection(&aggregator, outputs_update(1, 9, 99)).await,
            ProjectionCommit::StaleIgnored { .. }
        ));
        assert_eq!(
            aggregator
                .get_hqplayer_outputs("main")
                .await
                .map(|p| (p.source_epoch, p.output_revision)),
            Some((2, 0))
        );
    }

    /// Manager shutdown withdraws relay availability and any session claim from every output
    /// document while retaining routes, exactly as it marks native snapshots last-known.
    #[tokio::test]
    async fn manager_stopped_withdraws_output_availability_and_session_but_keeps_routes() {
        let aggregator = ZoneAggregator::new(crate::bus::create_bus());
        ProjectionCommitter::commit_projection(&aggregator, outputs_update(1, 1, 3)).await;
        let stopped = projection(
            ProjectionSource {
                adapter: "hqplayer-lifecycle".to_string(),
                instance: None,
                epoch: 0,
            },
            1,
            ProjectionKind::Snapshot,
            vec![ProjectionEntry {
                key: "hqplayer:lifecycle".to_string(),
                payload: ProjectionPayload::HqpManagerStopped,
            }],
        );
        ProjectionCommitter::commit_projection(&aggregator, stopped).await;
        let after = aggregator
            .get_hqplayer_outputs("main")
            .await
            .expect("retained");
        assert!(matches!(
            after.availability,
            crate::adapters::hqplayer::outputs::HqpOutputAvailability::Unavailable { .. }
        ));
        assert!(after.session.is_none());
        assert!(!after.session_confirms_audio());
        assert_eq!(
            after.routes.len(),
            1,
            "routes are configuration and survive"
        );
        assert_eq!(after.output_revision, 3);
    }

    /// Removing the instance retires its output document too.
    #[tokio::test]
    async fn removing_the_instance_retires_its_output_document() {
        let aggregator = ZoneAggregator::new(crate::bus::create_bus());
        ProjectionCommitter::commit_projection(&aggregator, outputs_update(1, 1, 3)).await;
        let removed = projection(
            source(1),
            2,
            ProjectionKind::Delta,
            vec![ProjectionEntry {
                key: "hqplayer:main".to_string(),
                payload: ProjectionPayload::HqpRemoved {
                    instance_name: "main".to_string(),
                    producer_epoch: 1,
                },
            }],
        );
        ProjectionCommitter::commit_projection(&aggregator, removed).await;
        assert!(aggregator.get_hqplayer_outputs("main").await.is_none());
    }

    #[cfg(feature = "standalone")]
    #[tokio::test(start_paused = true)]
    async fn companion_rereads_authoritative_room_changes_but_not_compatibility_echoes(
    ) -> anyhow::Result<()> {
        let engine = crate::standalone::StandaloneEngine::start(Default::default()).await?;
        let aggregator = &engine.state().aggregator;
        let bus = &engine.state().bus;
        let id = "lms:study";

        // Raw legacy events aren't readable until the aggregator applies them.
        let gate = aggregator.state.write().await;
        bus.publish(BusEvent::ZoneDiscovered {
            zone: projected_zone("musicassistant:desk"),
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(10), engine.changes())
                .await
                .is_err()
        );
        drop(gate);
        assert!(engine.changes().await?);
        assert!(aggregator.get_zone("musicassistant:desk").await.is_some());

        let mut zone = projected_zone(id);
        zone.source = "lms".into();
        zone.now_playing = Some(NowPlaying {
            title: "The song".into(),
            artist: String::new(),
            album: String::new(),
            image_key: None,
            seek_position: Some(1.25),
            duration: Some(120.0),
            metadata: None,
            repeat_mode: None,
            shuffle: None,
        });
        let update = |sequence, zone: Zone| {
            projection(
                source(1),
                sequence,
                ProjectionKind::Snapshot,
                vec![ProjectionEntry {
                    key: format!("zone:{id}"),
                    payload: ProjectionPayload::Zone(Box::new(zone)),
                }],
            )
        };
        aggregator
            .commit_reliable_projection(update(1, zone.clone()))
            .await;
        assert!(engine.changes().await?);
        let old = zone.clone();
        zone.last_updated = 10;
        zone.now_playing.as_mut().unwrap().seek_position = Some(2.75);
        aggregator.commit_reliable_projection(update(2, zone)).await;
        bus.publish(BusEvent::ZoneDiscovered { zone: old });
        assert!(
            !engine.changes().await?,
            "a seek tick and a queued echo are not room changes"
        );
        let track = aggregator.get_now_playing(id).await.unwrap();
        assert_eq!(track.seek_position, Some(2.75));
        engine.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn reliable_projection_commits_zones_and_entries_in_one_aggregate_revision() {
        let aggregator = ZoneAggregator::new(crate::bus::create_bus());
        let update = projection(
            source(1),
            1,
            ProjectionKind::Snapshot,
            vec![
                ProjectionEntry {
                    key: "zone:hqplayer:main".to_string(),
                    payload: ProjectionPayload::Zone(Box::new(projected_zone("hqplayer:main"))),
                },
                ProjectionEntry {
                    key: "provider:hqplayer:main".to_string(),
                    payload: ProjectionPayload::Marker("native snapshot".to_string()),
                },
            ],
        );

        assert_eq!(
            ProjectionCommitter::commit_projection(&aggregator, update).await,
            ProjectionCommit::Committed { revision: 1 }
        );
        assert_eq!(aggregator.projection_revision().await, 1);
        assert_eq!(
            aggregator
                .projection_entry("zone:hqplayer:main")
                .await
                .map(|(revision, _)| revision),
            Some(1)
        );
        assert_eq!(
            aggregator
                .projection_entry("provider:hqplayer:main")
                .await
                .map(|(revision, _)| revision),
            Some(1)
        );
        assert!(aggregator.get_zone("hqplayer:main").await.is_some());
    }

    #[tokio::test]
    async fn reliable_zone_projection_notifies_consumers_only_after_canonical_commit() {
        let bus = crate::bus::create_bus();
        let mut notifications = bus.subscribe();
        let aggregator = ZoneAggregator::new(bus);
        let mut zone = projected_zone("hqplayer:main");
        zone.state = crate::bus::PlaybackState::Playing;
        zone.now_playing = Some(crate::bus::NowPlaying {
            title: "Observed title".to_string(),
            artist: "Observed artist".to_string(),
            album: "Observed album".to_string(),
            image_key: Some("observed-image".to_string()),
            seek_position: Some(12.0),
            duration: Some(120.0),
            metadata: None,
            repeat_mode: None,
            shuffle: None,
        });
        zone.volume_control = Some(crate::bus::VolumeControl {
            output_id: Some("hqplayer:main".to_string()),
            value: -9.0,
            min: -60.0,
            max: 0.0,
            step: 0.5,
            is_muted: false,
            scale: crate::bus::VolumeScale::Decibel,
        });

        assert_eq!(
            ProjectionCommitter::commit_projection(
                &aggregator,
                projection(
                    source(1),
                    1,
                    ProjectionKind::Snapshot,
                    vec![ProjectionEntry {
                        key: "zone:hqplayer:main".to_string(),
                        payload: ProjectionPayload::Zone(Box::new(zone.clone())),
                    }],
                ),
            )
            .await,
            ProjectionCommit::Committed { revision: 1 }
        );

        let committed = aggregator
            .get_zone("hqplayer:main")
            .await
            .expect("zone is canonical before notification");
        assert_eq!(committed.state, crate::bus::PlaybackState::Playing);

        let mut event_names = Vec::new();
        for _ in 0..5 {
            let event = tokio::time::timeout(Duration::from_millis(100), notifications.recv())
                .await
                .expect("post-commit notification")
                .expect("notification bus remains open");
            event_names.push(event.event_type());
        }
        assert_eq!(
            event_names,
            vec![
                "zone_discovered",
                "zone_updated",
                "now_playing_changed",
                "seek_position_changed",
                "volume_changed"
            ]
        );
    }

    #[tokio::test]
    async fn reliable_projection_rejects_stale_data_and_requires_snapshot_after_delta_gap() {
        let aggregator = ZoneAggregator::new(crate::bus::create_bus());
        let current = source(3);
        assert_eq!(
            ProjectionCommitter::commit_projection(
                &aggregator,
                projection(
                    current.clone(),
                    2,
                    ProjectionKind::Snapshot,
                    vec![ProjectionEntry {
                        key: "provider:hqplayer:main".to_string(),
                        payload: ProjectionPayload::Marker("seq2".to_string()),
                    }],
                ),
            )
            .await,
            ProjectionCommit::Committed { revision: 1 }
        );
        assert_eq!(
            ProjectionCommitter::commit_projection(
                &aggregator,
                projection(current.clone(), 1, ProjectionKind::Delta, Vec::new()),
            )
            .await,
            ProjectionCommit::StaleIgnored {
                current_epoch: 3,
                current_sequence: 2,
            }
        );
        assert_eq!(
            ProjectionCommitter::commit_projection(
                &aggregator,
                projection(current.clone(), 4, ProjectionKind::Delta, Vec::new()),
            )
            .await,
            ProjectionCommit::GapDetected {
                expected_sequence: 3,
                received_sequence: 4,
            }
        );
        assert_eq!(
            aggregator.projection_freshness(&current).await,
            Some(ProjectionFreshness::Reconciling)
        );
        assert_eq!(aggregator.projection_revision().await, 1);

        assert_eq!(
            ProjectionCommitter::commit_projection(
                &aggregator,
                projection(current.clone(), 4, ProjectionKind::Snapshot, Vec::new()),
            )
            .await,
            ProjectionCommit::Committed { revision: 2 }
        );
        assert_eq!(
            aggregator.projection_freshness(&current).await,
            Some(ProjectionFreshness::Fresh)
        );
    }

    #[tokio::test]
    async fn hqplayer_observations_are_owned_by_the_zone_aggregator() {
        let aggregator = ZoneAggregator::new(crate::bus::create_bus());
        HqpNativeObservationSink::manager_started(&aggregator)
            .await
            .unwrap();
        HqpNativeObservationSink::observed(&aggregator, observation(7, "PCM"))
            .await
            .unwrap();

        let snapshot = aggregator
            .get_hqplayer_snapshot("main")
            .await
            .expect("published HQPlayer snapshot");
        assert_eq!(snapshot.observation.mode.selected, "PCM");
        assert_eq!(snapshot.presence, HqpSnapshotPresence::Live);
        assert_eq!(snapshot.revision, 1);
    }

    #[tokio::test]
    async fn transient_failure_retains_last_known_hqplayer_truth() {
        let aggregator = ZoneAggregator::new(crate::bus::create_bus());
        HqpNativeObservationSink::manager_started(&aggregator)
            .await
            .unwrap();
        HqpNativeObservationSink::observed(&aggregator, observation(7, "PCM"))
            .await
            .unwrap();
        HqpNativeObservationSink::transient_failure(
            &aggregator,
            "main",
            SystemTime::UNIX_EPOCH + Duration::from_secs(8),
        )
        .await
        .unwrap();

        let snapshot = aggregator
            .get_hqplayer_snapshot("main")
            .await
            .expect("last-known HQPlayer snapshot");
        assert_eq!(snapshot.observation.mode.selected, "PCM");
        assert_eq!(snapshot.presence, HqpSnapshotPresence::LastKnown);
        assert_eq!(snapshot.revision, 2);
    }

    #[tokio::test]
    async fn stale_retirement_cannot_remove_a_replacement_hqplayer_epoch() {
        let aggregator = ZoneAggregator::new(crate::bus::create_bus());
        HqpNativeObservationSink::manager_started(&aggregator)
            .await
            .unwrap();
        HqpNativeObservationSink::observed(&aggregator, observation(8, "SDM (DSD)"))
            .await
            .unwrap();
        HqpNativeObservationSink::instance_removed(&aggregator, "main", 7)
            .await
            .unwrap();

        assert_eq!(
            aggregator
                .get_hqplayer_snapshot("main")
                .await
                .expect("replacement snapshot")
                .observation
                .producer_epoch,
            8
        );

        HqpNativeObservationSink::instance_removed(&aggregator, "main", 8)
            .await
            .unwrap();
        assert!(aggregator.get_hqplayer_snapshot("main").await.is_none());
    }

    /// A broadcast receiver reports `Lagged` before the next retained message; it has not closed.
    /// The aggregator must keep receiving so a subsequent complete adapter snapshot can repair the
    /// lossy notification gap instead of leaving every future zone update permanently invisible.
    #[tokio::test]
    async fn lagged_event_receiver_recovers_and_admits_the_next_zone_snapshot() {
        let bus = std::sync::Arc::new(crate::bus::EventBus::new(1));
        let aggregator = std::sync::Arc::new(ZoneAggregator::new(bus.clone()));
        let (ready_tx, ready_rx) = oneshot::channel();
        let running = {
            let aggregator = aggregator.clone();
            tokio::spawn(async move { aggregator.run_with_ready(ready_tx).await })
        };
        ready_rx
            .await
            .expect("aggregator subscribed before publication");

        // These synchronous sends run before this task yields, so the capacity-one receiver must
        // observe `Lagged` before it can consume the final, retained discovery snapshot.
        bus.publish(BusEvent::HealthCheck { timestamp: 1 });
        bus.publish(BusEvent::HealthCheck { timestamp: 2 });
        bus.publish(BusEvent::ZoneDiscovered {
            zone: Zone {
                zone_id: "lms:after-lag".to_string(),
                zone_name: "Recovered after lag".to_string(),
                state: crate::bus::PlaybackState::Stopped,
                volume_control: None,
                now_playing: None,
                source: "lms".to_string(),
                is_controllable: true,
                is_seekable: false,
                last_updated: 0,
                is_play_allowed: true,
                is_pause_allowed: false,
                is_next_allowed: false,
                is_previous_allowed: false,
            },
        });

        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if aggregator.get_zone("lms:after-lag").await.is_some() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("aggregator must process the retained event after a lag notification");

        bus.publish(BusEvent::ShuttingDown { reason: None });
        tokio::time::timeout(Duration::from_secs(1), running)
            .await
            .expect("aggregator exits when the bus is explicitly shut down")
            .expect("aggregator task did not panic");
    }

    /// #775: a `VolumeChanged` must reach *every* zone that publishes the output, not only the
    /// first one the map iterator happens to yield. Device links (#774) are the first feature
    /// that makes two zones share one `output_id`; with the old `break`, the second zone kept a
    /// stale level, so two controls for one amplifier disagreed.
    #[tokio::test]
    async fn volume_changed_updates_every_zone_sharing_the_output() {
        let bus = crate::bus::create_bus();
        let aggregator = std::sync::Arc::new(ZoneAggregator::new(bus.clone()));
        let (ready_tx, ready_rx) = oneshot::channel();
        let running = {
            let aggregator = aggregator.clone();
            tokio::spawn(async move { aggregator.run_with_ready(ready_tx).await })
        };
        ready_rx.await.expect("aggregator ready");

        for zone_id in ["roon:shared-a", "roon:shared-b"] {
            let mut zone = projected_zone(zone_id);
            zone.volume_control = Some(crate::bus::VolumeControl {
                value: -40.0,
                min: -80.0,
                max: 0.0,
                step: 0.5,
                is_muted: false,
                scale: crate::bus::VolumeScale::Decibel,
                output_id: Some("roon:shared-output".to_string()),
            });
            bus.publish(BusEvent::ZoneDiscovered { zone });
        }
        bus.publish(BusEvent::VolumeChanged {
            output_id: "roon:shared-output".to_string(),
            value: -32.5,
            is_muted: true,
        });

        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let mut levels = Vec::new();
                for zone_id in ["roon:shared-a", "roon:shared-b"] {
                    levels.push(
                        aggregator
                            .get_zone(zone_id)
                            .await
                            .and_then(|zone| zone.volume_control)
                            .map(|vc| (vc.value, vc.is_muted)),
                    );
                }
                if levels.iter().all(|level| *level == Some((-32.5, true))) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("both zones sharing the output must observe the new level");

        bus.publish(BusEvent::ShuttingDown { reason: None });
        tokio::time::timeout(Duration::from_secs(1), running)
            .await
            .expect("aggregator shutdown")
            .expect("aggregator task");
    }

    #[tokio::test]
    async fn playback_mode_event_updates_the_aggregated_now_playing_state() {
        let bus = crate::bus::create_bus();
        let aggregator = std::sync::Arc::new(ZoneAggregator::new(bus.clone()));
        let (ready_tx, ready_rx) = oneshot::channel();
        let running = {
            let aggregator = aggregator.clone();
            tokio::spawn(async move { aggregator.run_with_ready(ready_tx).await })
        };
        ready_rx.await.expect("aggregator ready");

        let mut zone = projected_zone("musicassistant:kitchen");
        zone.now_playing = Some(NowPlaying {
            title: "Kind of Blue".to_string(),
            artist: "Miles Davis".to_string(),
            album: "Kind of Blue".to_string(),
            image_key: None,
            seek_position: None,
            duration: None,
            metadata: None,
            repeat_mode: Some(crate::bus::RepeatMode::Off),
            shuffle: Some(false),
        });
        bus.publish(BusEvent::ZoneDiscovered { zone });
        bus.publish(BusEvent::PlaybackModesChanged {
            zone_id: PrefixedZoneId::musicassistant("kitchen"),
            repeat_mode: Some(crate::bus::RepeatMode::All),
            shuffle: Some(true),
        });

        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                let matches = aggregator
                    .get_zone("musicassistant:kitchen")
                    .await
                    .and_then(|zone| zone.now_playing)
                    .is_some_and(|track| {
                        track.repeat_mode == Some(crate::bus::RepeatMode::All)
                            && track.shuffle == Some(true)
                    });
                if matches {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("mode event reaches aggregated state");

        bus.publish(BusEvent::ShuttingDown { reason: None });
        tokio::time::timeout(Duration::from_secs(1), running)
            .await
            .expect("aggregator shutdown")
            .expect("aggregator task");
    }
}

#[cfg(test)]
mod device_configuration_order_tests {
    use super::*;
    use crate::devices::{links::DeviceLinkStore, service::DeviceService};

    #[cfg(feature = "standalone")]
    #[tokio::test(start_paused = true)]
    async fn companion_device_invalidation_waits_for_projection_commit() {
        let bus = crate::bus::create_bus();
        let (updates, mut changes) = watch::channel(());
        let aggregator = Arc::new(ZoneAggregator::new(bus).with_companion_updates(updates));
        let gate = aggregator.state.write().await;
        let zone_id = "roon:kitchen";
        let device_id = DeviceId::new("marantz", "FAKEDEVICE").unwrap();
        let link = DeviceLink {
            zone_id: zone_id.into(),
            device_id,
            source_id: None,
        };
        // Drive the install to the locked projection, not merely to a timer.
        let mut installing = std::pin::pin!(
            aggregator.install_device_configuration(vec![link.clone()], HashMap::new())
        );
        assert!(futures::poll!(&mut installing).is_pending());
        assert!(!changes.has_changed().unwrap());
        drop(gate);
        installing.await;
        tokio::time::timeout(std::time::Duration::from_secs(1), changes.changed())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(aggregator.get_device_link(zone_id).await, Some(link));
    }

    #[cfg(feature = "standalone")]
    #[tokio::test]
    async fn companion_notices_private_roon_changes_but_not_stale_updates() {
        let (updates, mut changes) = watch::channel(());
        let aggregator =
            ZoneAggregator::new(crate::bus::create_bus()).with_companion_updates(updates);
        let status = RoonSupplementalObservation::AwaitingPairedCore;
        let update = ProjectionUpdate {
            source: ProjectionSource {
                adapter: "roon".into(),
                instance: Some("supplemental".into()),
                epoch: 1,
            },
            sequence: 1,
            kind: ProjectionKind::Snapshot,
            caused_by: None,
            entries: vec![ProjectionEntry {
                key: PROJECTION_KEY.into(),
                payload: ProjectionPayload::RoonSupplemental(Some(status.clone())),
            }],
        };
        aggregator.commit_reliable_projection(update.clone()).await;
        assert!(changes.has_changed().unwrap());
        assert_eq!(aggregator.roon_supplemental().await, Some(status));
        let _ = changes.borrow_and_update();
        aggregator.commit_reliable_projection(update).await;
        assert!(!changes.has_changed().unwrap());
    }

    /// Persist/apply is one configuration operation. A later edit must not
    /// save another document while the earlier one is waiting for projection.
    /// This catches merely locking the file writer, which leaves installation
    /// outside the configuration owner's serialization boundary.
    #[tokio::test]
    async fn device_configuration_edits_wait_for_prior_projection_install() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("device-links.json");
        let bus = crate::bus::create_bus();
        let aggregator = Arc::new(ZoneAggregator::new(bus.clone()));
        let service = Arc::new(DeviceService::new(
            aggregator.clone(),
            bus,
            DeviceLinkStore::open(path.clone()),
        ));
        let _configuration_test_projection_gate = aggregator.state.write().await;
        let first = {
            let service = service.clone();
            tokio::spawn(async move {
                service
                    .set_ceiling("marantz:FAKEA", Some(-30.0))
                    .await
                    .unwrap();
            })
        };
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while !path.exists() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let second = {
            let service = service.clone();
            tokio::spawn(async move {
                service
                    .set_ceiling("marantz:FAKEB", Some(-40.0))
                    .await
                    .unwrap();
            })
        };
        let persisted_ahead = tokio::time::timeout(std::time::Duration::from_millis(100), async {
            loop {
                let document: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                if document["devices"].get("marantz:FAKEB").is_some() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .is_ok();
        drop(_configuration_test_projection_gate);
        first.await.unwrap();
        second.await.unwrap();
        assert!(
            !persisted_ahead,
            "a second edit persisted while the previous edit was still waiting to install"
        );
    }
}
