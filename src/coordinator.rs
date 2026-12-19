//! AdapterCoordinator - Centralized lifecycle management for adapters
//!
//! The coordinator serves as a registry of all available adapters and manages their lifecycle.
//! It tracks which adapters are enabled and handles starting/stopping them uniformly.

#[cfg(feature = "naa-proxy")]
mod relay_position;

use std::collections::HashMap;
use std::time::Duration;

use anyhow::Result;
use tokio::sync::RwLock;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, warn};

use crate::adapters::Startable;
use crate::api::AdapterSettings;
use crate::bus::{BusEvent, SharedBus};
use std::sync::Arc;

/// All available adapters in the system.
/// This is the single source of truth for what adapters exist.
/// Note: "lms-cli" is a companion to "lms" and shares its enabled state.
pub const AVAILABLE_ADAPTERS: &[&str] = &[
    "roon",
    "hqplayer",
    "lms",
    "lms-cli",
    "openhome",
    "upnp",
    "spotify",
    "applemusic",
    "musicassistant",
    "devices",
];

/// How long a reconfiguration waits for the aggregator to acknowledge a projection flush.
const FLUSH_ACK_TIMEOUT: Duration = Duration::from_secs(2);

/// Registered adapter with its spawn function
struct RegisteredAdapter {
    /// Adapter prefix (e.g., "lms", "roon")
    #[allow(dead_code)]
    prefix: String,
    /// Whether this adapter is currently enabled
    enabled: bool,
    /// Running task handle (if started)
    handle: Option<JoinHandle<()>>,
    /// Startable adapters own their child tasks internally rather than exposing
    /// a JoinHandle through the coordinator.
    direct_running: bool,
    /// Cancellation token for this adapter
    cancel: CancellationToken,
}

/// AdapterCoordinator manages adapter lifecycle:
/// - Register adapters by prefix
/// - Start only enabled adapters
/// - Coordinate graceful shutdown
pub struct AdapterCoordinator {
    /// Keeps overlapping settings requests from interleaving lifecycle changes and rollbacks.
    pub(crate) settings_update: tokio::sync::Semaphore,
    /// Embedded hosts pin their own selection. Servers follow the live settings file.
    pub(crate) embedded_settings: Option<crate::api::AppSettings>,
    adapters: RwLock<HashMap<String, RegisteredAdapter>>,
    /// Companion workers grouped under their provider's one client-visible
    /// projection.  Lifecycle operations cancel the whole group before the
    /// shared projection is retired.
    companions: RwLock<HashMap<String, Vec<Arc<dyn Startable>>>>,
    bus: SharedBus,
    /// Global shutdown token (parent of all adapter tokens)
    shutdown: CancellationToken,
    /// Timeout for shutdown acknowledgments
    shutdown_timeout: Duration,
}

impl AdapterCoordinator {
    pub fn new(bus: SharedBus) -> Self {
        Self::with_shutdown_timeout(bus, Duration::from_secs(5))
    }

    #[cfg(feature = "standalone")]
    pub(crate) async fn embedded(bus: SharedBus, settings: crate::api::AppSettings) -> Self {
        let mut coordinator = Self::new(bus);
        coordinator.register_from_settings(&settings.adapters).await;
        coordinator.embedded_settings = Some(settings);
        coordinator
    }

    /// Create with custom shutdown timeout
    pub fn with_shutdown_timeout(bus: SharedBus, timeout: Duration) -> Self {
        Self {
            settings_update: tokio::sync::Semaphore::new(1),
            embedded_settings: None,
            adapters: RwLock::new(HashMap::new()),
            companions: RwLock::new(HashMap::new()),
            bus,
            shutdown: CancellationToken::new(),
            shutdown_timeout: timeout,
        }
    }

    /// Register all available adapters using settings to determine enabled state.
    /// This is the primary way to initialize the coordinator.
    pub async fn register_from_settings(&self, settings: &AdapterSettings) {
        for &name in AVAILABLE_ADAPTERS {
            let enabled = match name {
                "roon" => settings.roon,
                "hqplayer" => settings.hqplayer,
                "lms" => settings.lms,
                // lms-cli shares enabled state with lms (companion adapter)
                "lms-cli" => settings.lms,
                "openhome" => settings.openhome,
                "upnp" => settings.upnp,
                "spotify" => settings.spotify,
                "applemusic" => settings.applemusic,
                "musicassistant" => settings.musicassistant,
                "devices" => settings.devices,
                _ => false,
            };
            self.register(name, enabled).await;
            if enabled {
                info!("Adapter {} enabled", name);
            } else {
                info!("Adapter {} disabled", name);
            }
        }
    }

    /// Start all enabled adapters from the provided list.
    /// This is the single codepath for starting adapters.
    pub async fn start_all_enabled(&self, adapters: &[Arc<dyn Startable>]) {
        let companion_names = self.companion_names().await;
        for adapter in adapters {
            let name = adapter.name();
            if companion_names.iter().any(|companion| companion == name) {
                continue;
            }
            if !self.is_enabled(name).await {
                debug!("Adapter {} is disabled, skipping", name);
                continue;
            }
            if !adapter.can_start().await {
                debug!("Adapter {} cannot start (not configured?), skipping", name);
                continue;
            }
            match self.start_adapter_and_companions(adapter.as_ref()).await {
                Ok(()) => info!("Started adapter: {}", name),
                Err(error) => warn!("Failed to start adapter {}: {}", name, error),
            }
        }
    }

    /// Start one adapter under the coordinator's feature-toggle decision.
    ///
    /// Dynamic settings changes and provider re-authorization use this same
    /// path as process startup.  Keeping the decision here prevents a
    /// credentialed provider from quietly growing a second lifecycle policy
    /// that bypasses the coordinator.
    pub async fn start_enabled(&self, adapter: &Arc<dyn Startable>) -> anyhow::Result<bool> {
        let name = adapter.name();
        if !self.is_enabled(name).await {
            debug!("Adapter {} is disabled, skipping", name);
            return Ok(false);
        }
        if !adapter.can_start().await {
            debug!("Adapter {} cannot start (not configured?), skipping", name);
            return Ok(false);
        }
        self.start_adapter_and_companions(adapter.as_ref()).await?;
        Ok(true)
    }

    /// Reconcile lifecycle state with the last persisted settings after a
    /// failed settings transaction. Rollback is best-effort: the initiating
    /// error remains the useful response while any rollback failure is logged.
    pub async fn rollback_adapter_transitions(
        &self,
        adapters: &[Arc<dyn Startable>],
        previous: &AdapterSettings,
        transitions: &[&str],
    ) {
        for name in transitions.iter().rev().copied() {
            let Some(was_enabled) = adapter_enabled(previous, name) else {
                continue;
            };
            self.set_enabled(name, was_enabled).await;
            let Some(adapter) = adapters.iter().find(|adapter| adapter.name() == name) else {
                continue;
            };
            if was_enabled {
                if let Err(error) = self.start_adapter_and_companions(adapter.as_ref()).await {
                    tracing::error!("Failed to roll back adapter {}: {}", name, error);
                }
            } else {
                self.stop_adapter_and_companions_then_flush(
                    adapter.as_ref(),
                    name,
                    "settings transaction rollback",
                )
                .await;
            }
        }
    }

    /// Stop one adapter through the coordinator-owned lifecycle path.
    pub async fn stop_one(&self, adapter: &Arc<dyn Startable>) {
        self.stop_adapter_and_companions_then_flush(
            adapter.as_ref(),
            adapter.name(),
            "settings disable",
        )
        .await;
    }

    /// Stop all adapters from the provided list.
    pub async fn stop_all(&self, adapters: &[Arc<dyn Startable>]) {
        let companion_names = self.companion_names().await;
        for adapter in adapters {
            if companion_names
                .iter()
                .any(|companion| companion == adapter.name())
            {
                continue;
            }
            self.stop_adapter_and_companions_then_flush(
                adapter.as_ref(),
                adapter.name(),
                "coordinator shutdown",
            )
            .await;
        }
    }

    /// Start one direct adapter and record its lifecycle state.
    pub async fn start_adapter_and_track(&self, adapter: &dyn Startable) -> Result<()> {
        if !adapter.can_start().await {
            return Err(anyhow::anyhow!("adapter cannot start"));
        }
        adapter.start().await?;
        self.set_running(adapter.name(), true).await;
        Ok(())
    }

    /// Retire one adapter projection before stopping its worker.
    pub async fn stop_adapter_and_flush(&self, adapter: &dyn Startable, reason: &str) {
        self.bus.publish(BusEvent::AdapterStopping {
            adapter: adapter.name().to_string(),
            reason: Some(reason.to_string()),
        });
        adapter.stop().await;
        self.set_running(adapter.name(), false).await;
        debug!("Stopped adapter: {}", adapter.name());
    }

    /// Stop all observers sharing one provider projection before retiring it.
    pub async fn stop_adapters_then_flush(
        &self,
        adapters: &[&dyn Startable],
        projection_adapter: &str,
        reason: &str,
    ) {
        for adapter in adapters {
            adapter.stop().await;
        }
        self.bus.publish(BusEvent::AdapterStopping {
            adapter: projection_adapter.to_string(),
            reason: Some(reason.to_string()),
        });
        for adapter in adapters {
            self.set_running(adapter.name(), false).await;
            debug!("Stopped adapter: {}", adapter.name());
        }
    }

    pub async fn register_companion(&self, provider: &str, companion: Arc<dyn Startable>) {
        self.companions
            .write()
            .await
            .entry(provider.to_string())
            .or_default()
            .push(companion);
    }

    pub async fn start_adapter_and_companions(&self, adapter: &dyn Startable) -> Result<()> {
        self.start_adapter_and_track(adapter).await?;
        let companions = self
            .companions
            .read()
            .await
            .get(adapter.name())
            .cloned()
            .unwrap_or_default();
        for companion in companions {
            if let Err(error) = self.start_adapter_and_track(companion.as_ref()).await {
                self.stop_adapter_and_companions_then_flush(
                    adapter,
                    adapter.name(),
                    "companion start failure",
                )
                .await;
                return Err(error);
            }
        }
        Ok(())
    }

    pub async fn stop_adapter_and_companions_then_flush(
        &self,
        adapter: &dyn Startable,
        projection_adapter: &str,
        reason: &str,
    ) {
        let companions = self
            .companions
            .read()
            .await
            .get(projection_adapter)
            .cloned()
            .unwrap_or_default();
        // Retire dependent command ingress before stopping its provider. Reversing startup order
        // also unwinds partial starts: no companion may outlive a failed provider transition.
        let mut observers: Vec<&dyn Startable> = companions
            .iter()
            .rev()
            .map(|companion| companion.as_ref() as &dyn Startable)
            .collect();
        observers.push(adapter);
        self.stop_adapters_then_flush(&observers, projection_adapter, reason)
            .await;
    }

    /// [`Self::stop_adapter_and_companions_then_flush`], plus a bounded wait for the
    /// aggregator to confirm the projection was actually retired.
    ///
    /// `AdapterStopping` is a bus event the aggregator applies from its own event
    /// loop, so the plain stop path returns before any zone has been removed. That
    /// is correct for shutdown, where nothing publishes afterwards, and wrong for
    /// reconfiguration, where the caller starts a new observer straight away: the
    /// pending flush then deletes the first zone the restarted observer published,
    /// and the adapter appears connected with no zones until its next poll.
    ///
    /// The wait is bounded because the acknowledgement is an optimisation, not a
    /// correctness dependency — a composition with no aggregator running (tests,
    /// or a process already past aggregator shutdown) must not stall here.
    pub async fn stop_adapter_and_companions_then_await_flush(
        &self,
        adapter: &dyn Startable,
        projection_adapter: &str,
        reason: &str,
    ) {
        let mut events = self.bus.subscribe();
        self.stop_adapter_and_companions_then_flush(adapter, projection_adapter, reason)
            .await;
        let acknowledged = tokio::time::timeout(FLUSH_ACK_TIMEOUT, async {
            loop {
                match events.recv().await {
                    Ok(BusEvent::ZonesFlushed { adapter, .. }) if adapter == projection_adapter => {
                        return
                    }
                    Ok(_) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => return,
                }
            }
        })
        .await;
        if acknowledged.is_err() {
            debug!(
                "No ZonesFlushed acknowledgement for {} within {:?}; proceeding",
                projection_adapter, FLUSH_ACK_TIMEOUT
            );
        }
    }

    async fn companion_names(&self) -> Vec<String> {
        self.companions
            .read()
            .await
            .values()
            .flatten()
            .map(|companion| companion.name().to_string())
            .collect()
    }

    /// Register an adapter without starting it
    pub async fn register(&self, prefix: &str, enabled: bool) {
        let mut adapters = self.adapters.write().await;
        adapters.insert(
            prefix.to_string(),
            RegisteredAdapter {
                prefix: prefix.to_string(),
                enabled,
                handle: None,
                direct_running: false,
                cancel: self.shutdown.child_token(),
            },
        );
        debug!("Registered adapter: {} (enabled: {})", prefix, enabled);
    }

    /// Start an adapter with the given spawn function
    /// The spawn function receives (bus, cancel_token) and should spawn the adapter task
    pub async fn start_adapter<F, Fut>(&self, prefix: &str, spawn_fn: F) -> Result<()>
    where
        F: FnOnce(SharedBus, CancellationToken) -> Fut,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let mut adapters = self.adapters.write().await;

        let adapter = adapters
            .get_mut(prefix)
            .ok_or_else(|| anyhow::anyhow!("Adapter {} not registered", prefix))?;

        if !adapter.enabled {
            debug!("Adapter {} is disabled, not starting", prefix);
            return Ok(());
        }

        if adapter.handle.is_some() {
            debug!("Adapter {} already running", prefix);
            return Ok(());
        }

        let bus = self.bus.clone();
        let cancel = adapter.cancel.clone();

        let handle = tokio::spawn(spawn_fn(bus, cancel));
        adapter.handle = Some(handle);

        info!("Started adapter: {}", prefix);
        Ok(())
    }

    /// Enable a provider and every companion worker registered under it.
    ///
    /// Configuration endpoints enable by provider name, and a provider's companions are
    /// not independently switchable — `lms-cli` observes the same `lms:` projection as
    /// the poller. Reading the group from the coordinator's own topology keeps handlers
    /// from restating a provider's internal worker layout, which is the thing that goes
    /// stale when a provider gains one.
    pub async fn enable_with_companions(&self, provider: &str) {
        self.set_enabled(provider, true).await;
        let companions = self
            .companions
            .read()
            .await
            .get(provider)
            .cloned()
            .unwrap_or_default();
        for companion in companions {
            self.set_enabled(companion.name(), true).await;
        }
    }

    /// Enable/disable an adapter
    pub async fn set_enabled(&self, prefix: &str, enabled: bool) {
        let mut adapters = self.adapters.write().await;
        if let Some(adapter) = adapters.get_mut(prefix) {
            adapter.enabled = enabled;
            debug!("Adapter {} enabled: {}", prefix, enabled);
        }
    }

    /// Check if an adapter is enabled
    pub async fn is_enabled(&self, prefix: &str) -> bool {
        let adapters = self.adapters.read().await;
        adapters.get(prefix).map(|a| a.enabled).unwrap_or(false)
    }

    /// Check if an adapter is running
    pub async fn is_running(&self, prefix: &str) -> bool {
        let adapters = self.adapters.read().await;
        adapters
            .get(prefix)
            .map(|a| a.handle.is_some() || a.direct_running)
            .unwrap_or(false)
    }

    /// Record direct-managed running state for an adapter whose lifecycle is not owned by
    /// `start_adapter`/`stop_adapter` (for example HQPlayer/LMS instances started inline by an API
    /// handler). Visible to the rest of the crate so those handlers can keep coordinator bookkeeping
    /// in sync.
    pub(crate) async fn set_running(&self, prefix: &str, running: bool) {
        if let Some(adapter) = self.adapters.write().await.get_mut(prefix) {
            adapter.direct_running = running;
        }
    }

    /// Stop a single adapter
    pub async fn stop_adapter(&self, prefix: &str) -> Result<()> {
        // Extract handle while holding lock, reset token immediately to avoid race
        // with concurrent start_adapter cloning a cancelled token
        let handle = {
            let mut adapters = self.adapters.write().await;

            let adapter = adapters
                .get_mut(prefix)
                .ok_or_else(|| anyhow::anyhow!("Adapter {} not registered", prefix))?;

            if adapter.handle.is_none() {
                debug!("Adapter {} not running", prefix);
                return Ok(());
            }

            info!("Stopping adapter: {}", prefix);

            // Cancel the adapter's token
            adapter.cancel.cancel();

            // Reset token immediately so concurrent start_adapter gets fresh token
            adapter.cancel = self.shutdown.child_token();

            // Take the handle - lock released after this block
            adapter.handle.take()
        };

        // Wait for the task to complete with timeout (lock not held)
        if let Some(handle) = handle {
            match tokio::time::timeout(self.shutdown_timeout, handle).await {
                Ok(Ok(())) => {
                    info!("Adapter {} stopped cleanly", prefix);
                }
                Ok(Err(e)) => {
                    error!("Adapter {} task panicked: {}", prefix, e);
                }
                Err(_) => {
                    warn!("Adapter {} did not stop within timeout, abandoning", prefix);
                }
            }
        }

        Ok(())
    }

    /// Graceful shutdown of all adapters
    /// 1. Publish ShuttingDown event
    /// 2. Wait for AdapterStopped ACKs
    /// 3. Cancel any remaining tasks
    pub async fn shutdown(&self) {
        info!("Coordinator initiating shutdown");

        // Get list of running adapters
        let running: Vec<String> = {
            let adapters = self.adapters.read().await;
            adapters
                .iter()
                .filter(|(_, a)| a.handle.is_some())
                .map(|(prefix, _)| prefix.clone())
                .collect()
        };

        if running.is_empty() {
            info!("No adapters running, shutdown complete");
            return;
        }

        info!("Shutting down {} adapter(s): {:?}", running.len(), running);

        // Publish ShuttingDown event
        self.bus.publish(BusEvent::ShuttingDown {
            reason: Some("Coordinator shutdown".to_string()),
        });

        // Wait for AdapterStopped ACKs with timeout
        let acks_received = self.wait_for_acks(&running).await;

        if acks_received < running.len() {
            warn!(
                "Only received {}/{} shutdown ACKs, forcing remaining",
                acks_received,
                running.len()
            );
        }

        // Cancel global token (catches any stragglers)
        self.shutdown.cancel();

        // Collect all task handles (release lock before awaiting)
        let handles: Vec<(String, tokio::task::JoinHandle<()>)> = {
            let mut adapters = self.adapters.write().await;
            adapters
                .iter_mut()
                .filter_map(|(prefix, adapter)| adapter.handle.take().map(|h| (prefix.clone(), h)))
                .collect()
        };

        // Wait for all task handles (lock not held)
        for (prefix, handle) in handles {
            match tokio::time::timeout(Duration::from_secs(1), handle).await {
                Ok(Ok(())) => debug!("Adapter {} task joined", prefix),
                Ok(Err(e)) => warn!("Adapter {} task panicked: {}", prefix, e),
                Err(_) => warn!("Adapter {} task did not join, abandoning", prefix),
            }
        }

        info!("Coordinator shutdown complete");
    }

    /// Wait for AdapterStopped events from running adapters
    async fn wait_for_acks(&self, expected: &[String]) -> usize {
        let mut rx = self.bus.subscribe();
        let mut received: Vec<String> = Vec::new();

        let deadline = tokio::time::Instant::now() + self.shutdown_timeout;

        while received.len() < expected.len() {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }

            match tokio::time::timeout(remaining, rx.recv()).await {
                Ok(Ok(BusEvent::AdapterStopped { adapter })) => {
                    if expected.contains(&adapter) && !received.contains(&adapter) {
                        debug!("Received ACK from adapter: {}", adapter);
                        received.push(adapter);
                    }
                }
                Ok(Ok(_)) => {
                    // Other event, continue waiting
                }
                Ok(Err(_)) => {
                    // Channel closed
                    break;
                }
                Err(_) => {
                    // Timeout
                    break;
                }
            }
        }

        received.len()
    }

    /// Get list of registered adapter prefixes
    pub async fn registered_adapters(&self) -> Vec<String> {
        self.adapters.read().await.keys().cloned().collect()
    }

    /// Get adapter status for debugging/monitoring
    pub async fn adapter_status(&self) -> HashMap<String, AdapterStatus> {
        let adapters = self.adapters.read().await;
        adapters
            .iter()
            .map(|(prefix, adapter)| {
                (
                    prefix.clone(),
                    AdapterStatus {
                        prefix: prefix.clone(),
                        enabled: adapter.enabled,
                        running: adapter.handle.is_some(),
                    },
                )
            })
            .collect()
    }
}

fn adapter_enabled(settings: &AdapterSettings, name: &str) -> Option<bool> {
    match name {
        "roon" => Some(settings.roon),
        "lms" => Some(settings.lms),
        "openhome" => Some(settings.openhome),
        "upnp" => Some(settings.upnp),
        "hqplayer" => Some(settings.hqplayer),
        "spotify" => Some(settings.spotify),
        "applemusic" => Some(settings.applemusic),
        "musicassistant" => Some(settings.musicassistant),
        "devices" => Some(settings.devices),
        _ => None,
    }
}

/// Status information for an adapter
#[derive(Debug, Clone)]
pub struct AdapterStatus {
    pub prefix: String,
    pub enabled: bool,
    pub running: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::create_bus;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    #[tokio::test]
    async fn test_register_and_check_enabled() {
        let bus = create_bus();
        let coord = AdapterCoordinator::new(bus);

        coord.register("test", true).await;
        assert!(coord.is_enabled("test").await);

        coord.register("disabled", false).await;
        assert!(!coord.is_enabled("disabled").await);
    }

    #[tokio::test]
    async fn provider_adapters_follow_feature_settings() {
        let bus = create_bus();
        let coord = AdapterCoordinator::new(bus);
        let settings = AdapterSettings {
            spotify: true,
            applemusic: true,
            musicassistant: true,
            ..Default::default()
        };

        coord.register_from_settings(&settings).await;

        assert!(coord.is_enabled("spotify").await);
        assert!(coord.is_enabled("applemusic").await);
        assert!(coord.is_enabled("musicassistant").await);
    }

    /// Reconfiguration restarts an observer the moment the stop returns, so the
    /// caller must not resume while the aggregator still has the flush queued —
    /// an unapplied `AdapterStopping` deletes the zone the restarted observer
    /// publishes, and the adapter then looks connected with no zones until its
    /// next poll. The wait is on the aggregator's `ZonesFlushed` acknowledgement.
    #[tokio::test]
    async fn reconfiguration_waits_for_the_projection_flush_acknowledgement() {
        let bus = create_bus();
        let coord = AdapterCoordinator::new(bus.clone());
        coord.register("lms", true).await;
        coord.set_running("lms", true).await;

        // Stand in for `ZoneAggregator`: acknowledge only after a scheduling delay,
        // so a coordinator that returned without waiting would win the race here.
        let acknowledger = bus.clone();
        tokio::spawn(async move {
            let mut events = acknowledger.subscribe();
            while let Ok(event) = events.recv().await {
                if let BusEvent::AdapterStopping { adapter, .. } = event {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    acknowledger.publish(BusEvent::ZonesFlushed {
                        adapter,
                        zone_ids: vec!["lms:aa:bb".to_string()],
                    });
                    return;
                }
            }
        });
        tokio::time::sleep(Duration::from_millis(10)).await;

        let mut observed = bus.subscribe();
        let adapter = Arc::new(NamedProbe {
            name: "lms",
            stopped: Arc::new(AtomicBool::new(false)),
        });
        coord
            .stop_adapter_and_companions_then_await_flush(
                adapter.as_ref(),
                "lms",
                "test LMS reconfiguration",
            )
            .await;

        let mut saw_flush = false;
        while let Ok(event) = observed.try_recv() {
            if matches!(event, BusEvent::ZonesFlushed { ref adapter, .. } if adapter == "lms") {
                saw_flush = true;
            }
        }
        assert!(
            saw_flush,
            "stop must not return before the aggregator acknowledged the flush"
        );
    }

    /// The acknowledgement is an ordering aid, not a correctness dependency: a
    /// composition with no aggregator listening (tests, or a process already past
    /// aggregator shutdown) must proceed rather than stall for the full timeout.
    #[tokio::test(start_paused = true)]
    async fn a_missing_acknowledgement_does_not_stall_reconfiguration() {
        let bus = create_bus();
        let coord = AdapterCoordinator::new(bus);
        coord.register("lms", true).await;
        let adapter = Arc::new(NamedProbe {
            name: "lms",
            stopped: Arc::new(AtomicBool::new(false)),
        });

        let started = tokio::time::Instant::now();
        coord
            .stop_adapter_and_companions_then_await_flush(
                adapter.as_ref(),
                "lms",
                "test LMS reconfiguration",
            )
            .await;

        assert!(
            started.elapsed() >= FLUSH_ACK_TIMEOUT,
            "the wait must be the bounded one"
        );
        assert!(!coord.is_running("lms").await, "the stop still applied");
    }

    #[tokio::test]
    async fn test_start_adapter() {
        let bus = create_bus();
        let coord = AdapterCoordinator::new(bus.clone());

        coord.register("test", true).await;

        let started = Arc::new(AtomicBool::new(false));
        let started_clone = started.clone();

        coord
            .start_adapter("test", move |_bus, cancel| {
                let started = started_clone.clone();
                async move {
                    started.store(true, Ordering::SeqCst);
                    cancel.cancelled().await;
                }
            })
            .await
            .unwrap();

        // Give task time to start
        tokio::time::sleep(Duration::from_millis(10)).await;

        assert!(started.load(Ordering::SeqCst));
        assert!(coord.is_running("test").await);
    }

    #[tokio::test]
    async fn test_disabled_adapter_not_started() {
        let bus = create_bus();
        let coord = AdapterCoordinator::new(bus.clone());

        coord.register("disabled", false).await;

        let started = Arc::new(AtomicBool::new(false));
        let started_clone = started.clone();

        coord
            .start_adapter("disabled", move |_bus, _cancel| {
                let started = started_clone.clone();
                async move {
                    started.store(true, Ordering::SeqCst);
                }
            })
            .await
            .unwrap();

        tokio::time::sleep(Duration::from_millis(10)).await;

        assert!(!started.load(Ordering::SeqCst));
        assert!(!coord.is_running("disabled").await);
    }

    /// A `Startable` that answers to a caller-chosen name, for lifecycle assertions
    /// about a specific provider's workers rather than a generic probe.
    struct NamedProbe {
        name: &'static str,
        stopped: Arc<AtomicBool>,
    }

    #[async_trait::async_trait]
    impl Startable for NamedProbe {
        fn name(&self) -> &'static str {
            self.name
        }

        async fn start(&self) -> anyhow::Result<()> {
            Ok(())
        }

        async fn stop(&self) {
            self.stopped.store(true, Ordering::SeqCst);
        }
    }

    struct LifecycleProbe {
        started: Arc<AtomicBool>,
        stopped: Arc<AtomicBool>,
    }

    #[async_trait::async_trait]
    impl Startable for LifecycleProbe {
        fn name(&self) -> &'static str {
            "probe"
        }

        async fn start(&self) -> anyhow::Result<()> {
            self.started.store(true, Ordering::SeqCst);
            Ok(())
        }

        async fn stop(&self) {
            self.stopped.store(true, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn dynamic_provider_lifecycle_uses_coordinator_decision() {
        let coord = AdapterCoordinator::new(create_bus());
        coord.register("probe", true).await;
        let started = Arc::new(AtomicBool::new(false));
        let stopped = Arc::new(AtomicBool::new(false));
        let adapter: Arc<dyn Startable> = Arc::new(LifecycleProbe {
            started: started.clone(),
            stopped: stopped.clone(),
        });

        coord.start_enabled(&adapter).await.expect("start succeeds");
        assert!(started.load(Ordering::SeqCst));
        coord.stop_one(&adapter).await;
        assert!(stopped.load(Ordering::SeqCst));

        coord.set_enabled("probe", false).await;
        started.store(false, Ordering::SeqCst);
        coord
            .start_enabled(&adapter)
            .await
            .expect("disabled is no-op");
        assert!(!started.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn test_shutdown_sends_event() {
        let bus = create_bus();
        let coord =
            AdapterCoordinator::with_shutdown_timeout(bus.clone(), Duration::from_millis(100));

        let mut rx = bus.subscribe();

        coord.register("test", true).await;
        coord
            .start_adapter("test", |bus, cancel| async move {
                let mut rx = bus.subscribe();
                loop {
                    tokio::select! {
                        event = rx.recv() => {
                            if let Ok(BusEvent::ShuttingDown { .. }) = event {
                                bus.publish(BusEvent::AdapterStopped {
                                    adapter: "test".to_string(),
                                });
                                break;
                            }
                        }
                        _ = cancel.cancelled() => break,
                    }
                }
            })
            .await
            .unwrap();

        // Give adapter time to start
        tokio::time::sleep(Duration::from_millis(10)).await;

        coord.shutdown().await;

        // Check that ShuttingDown was published
        let mut saw_shutting_down = false;
        while let Ok(event) = rx.try_recv() {
            if matches!(event, BusEvent::ShuttingDown { .. }) {
                saw_shutting_down = true;
                break;
            }
        }
        assert!(saw_shutting_down);
    }

    #[tokio::test]
    async fn test_adapter_status() {
        let bus = create_bus();
        let coord = AdapterCoordinator::new(bus);

        coord.register("a", true).await;
        coord.register("b", false).await;

        let status = coord.adapter_status().await;
        assert_eq!(status.len(), 2);
        assert!(status["a"].enabled);
        assert!(!status["a"].running);
        assert!(!status["b"].enabled);
    }
}

/// Resolve an unambiguous playing source through the existing binding and aggregator.
#[cfg(feature = "naa-proxy")]
pub async fn relay_metadata_source(
    state: &crate::api::AppState,
    instance: &str,
) -> Option<(String, crate::bus::NowPlaying)> {
    let mut source = None;
    for link in state.hqp_zone_links.get_links().await {
        if link.instance != instance {
            continue;
        }
        let Some(zone) = state.aggregator.get_zone(&link.zone_id).await else {
            continue;
        };
        if zone.state != crate::bus::PlaybackState::Playing {
            continue;
        }
        let Some(np) = zone.now_playing else {
            continue;
        };
        if np.title.trim().is_empty() && np.artist.trim().is_empty() && np.album.trim().is_empty() {
            continue;
        }
        // Multiple playing bindings provide no evidence of which one feeds this engine.
        if source.is_some() {
            return None;
        }
        source = Some((link.zone_id, np));
    }
    source
}

/// Keep relay fallback metadata synchronized without provider I/O in the audio worker.
/// Artwork uses the same provider-neutral image service as the rest of UHC.
#[cfg(feature = "naa-proxy")]
pub async fn run_relay_metadata(state: crate::api::AppState) {
    run_relay_metadata_with_listener(state, None).await;
}
#[cfg(feature = "naa-proxy")]
pub async fn run_relay_metadata_with_listener(
    state: crate::api::AppState,
    listener: Option<std::net::SocketAddr>,
) {
    use crate::adapters::hqplayer::naa_relay::MetadataPayload;
    struct CachedArtwork {
        source: String,
        key: Option<String>,
        picture: Option<Vec<u8>>,
        attempted: std::time::Instant,
    }
    let mut cache: HashMap<String, CachedArtwork> = HashMap::new();
    let mut clocks: HashMap<String, relay_position::RelayPosition> = HashMap::new();
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = state.shutdown.cancelled() => break,
            _ = tick.tick() => {}
        }
        let instances = state.hqp_instances.list_instances().await;
        cache.retain(|name, _| instances.iter().any(|instance| &instance.name == name));
        clocks.retain(|name, _| instances.iter().any(|instance| &instance.name == name));
        for instance in instances {
            let Some(adapter) = state.hqp_instances.get(&instance.name).await else {
                continue;
            };
            adapter.set_relay_source_control(relay_source_control(&state, &instance.name));
            let Some((source, np)) = relay_metadata_source(&state, &instance.name).await else {
                adapter.set_relay_metadata(None);
                cache.remove(&instance.name);
                clocks.remove(&instance.name);
                continue;
            };
            let position = clocks.entry(instance.name.clone()).or_default().project(
                &source,
                &np,
                std::time::Instant::now(),
            );
            let interface = adapter.output_projection().relay.discovery_interface;
            if let Some(url) = relay_artwork_url(
                listener,
                interface.as_deref(),
                &source,
                np.image_key.as_deref(),
            ) {
                adapter.set_relay_metadata(Some(MetadataPayload {
                    source_zone_id: Some(source.clone()),
                    title: np.title,
                    artist: np.artist,
                    album: np.album,
                    picture: Some(url.into_bytes()),
                    position,
                    duration: np
                        .duration
                        .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok()),
                }));
                cache.remove(&instance.name);
                continue;
            }
            let cached = cache
                .get(&instance.name)
                .filter(|entry| entry.source == source && entry.key == np.image_key);
            let mut metadata = MetadataPayload {
                source_zone_id: Some(source.clone()),
                title: np.title.clone(),
                artist: np.artist.clone(),
                album: np.album.clone(),
                picture: cached.and_then(|entry| entry.picture.clone()),
                position,
                duration: np
                    .duration
                    .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok()),
            };
            // Text arrives immediately, even while the image provider is slow or unavailable.
            adapter.set_relay_metadata(Some(metadata.clone()));
            let retry = cached.is_none_or(|entry| {
                entry.picture.is_none() && entry.attempted.elapsed() >= Duration::from_secs(30)
            });
            if !retry {
                continue;
            }
            let picture = if let Some(key) = &np.image_key {
                tokio::select! {
                    _ = state.shutdown.cancelled() => return,
                    result = tokio::time::timeout(Duration::from_secs(2), state.get_image_bounded(&source, key, 1024 * 1024)) => {
                        match result {
                            Ok(Ok(image)) if matches!(image.content_type.split(';').next(), Some("image/jpeg" | "image/png")) => Some(image.data),
                            _ => None,
                        }
                    }
                }
            } else {
                None
            };
            // An image fetch must not publish a previous track or a removed binding.
            let current = relay_metadata_source(&state, &instance.name).await;
            if !current.as_ref().is_some_and(|(zone, now)| {
                zone == &source
                    && now.title == np.title
                    && now.artist == np.artist
                    && now.album == np.album
                    && now.image_key == np.image_key
            }) {
                adapter.set_relay_metadata(None);
                cache.remove(&instance.name);
                clocks.remove(&instance.name);
                continue;
            }
            // A slow image fetch must not re-publish its old timing snapshot.
            if let Some((source, current)) = current {
                metadata.duration = current
                    .duration
                    .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok());
                metadata.position = clocks.entry(instance.name.clone()).or_default().project(
                    &source,
                    &current,
                    std::time::Instant::now(),
                );
            }
            metadata.picture = picture.clone();
            adapter.set_relay_metadata(Some(metadata));
            cache.insert(
                instance.name,
                CachedArtwork {
                    source,
                    key: np.image_key,
                    picture,
                    attempted: std::time::Instant::now(),
                },
            );
        }
    }
}

/// A source transport bridge scoped to one HQPlayer instance. Weak bindings avoid retaining
/// the manager (and its adapters) after shutdown.
#[cfg(feature = "naa-proxy")]
struct RoonRelaySource {
    instance: String,
    links: std::sync::Weak<crate::adapters::hqplayer::HqpZoneLinkService>,
    aggregator: Arc<crate::aggregator::ZoneAggregator>,
    gateway: Option<crate::bus::runtime::CommandGateway>,
}

#[cfg(feature = "naa-proxy")]
impl RoonRelaySource {
    async fn source(&self) -> Result<Option<String>, String> {
        let links = self
            .links
            .upgrade()
            .ok_or("HQPlayer bindings unavailable")?;
        let sources: Vec<_> = links
            .get_links()
            .await
            .into_iter()
            .filter(|link| link.instance == self.instance && link.zone_id.starts_with("roon:"))
            .map(|link| link.zone_id)
            .collect();
        match sources.as_slice() {
            [] => Ok(None),
            [source] => Ok(Some(source.clone())),
            _ => Err("Multiple Roon zones are paired; choose one pairing before switching.".into()),
        }
    }
}

#[cfg(feature = "naa-proxy")]
#[async_trait::async_trait]
impl crate::adapters::hqplayer::naa_relay::RelaySourceControl for RoonRelaySource {
    async fn pause_for_switch(&self) -> Result<Option<(String, bool)>, String> {
        use crate::bus::{Command, PlaybackState};
        let Some(source) = self.source().await? else {
            return Ok(None);
        };
        let zone = self
            .aggregator
            .get_zone(&source)
            .await
            .ok_or("Paired Roon zone is unavailable")?;
        let playing = match zone.state {
            PlaybackState::Playing => true,
            PlaybackState::Paused | PlaybackState::Stopped => false,
            _ => return Err("Paired Roon playback state is not settled; try again.".into()),
        };
        if playing {
            crate::api::dispatch_roon_runtime_command_via(
                self.gateway.as_ref(),
                &source,
                Command::Pause,
            )
            .await
            .map_err(|error| error.to_string())?;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            loop {
                if self.source().await?.as_deref() != Some(&source) {
                    return Err("Roon pairing changed during pause".into());
                }
                if self.aggregator.get_zone(&source).await.is_some_and(|zone| {
                    matches!(zone.state, PlaybackState::Paused | PlaybackState::Stopped)
                }) {
                    break;
                }
                if tokio::time::Instant::now() >= deadline {
                    return Err("Roon pause was not confirmed; destination unchanged".into());
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        Ok(Some((source, playing)))
    }

    async fn pause_after_failed_resume(&self, source: &str) -> Result<(), String> {
        if self.source().await?.as_deref() != Some(source) {
            return Err("Roon pairing changed; no cleanup command sent".into());
        }
        crate::api::dispatch_roon_runtime_command_via(
            self.gateway.as_ref(),
            source,
            crate::bus::Command::Pause,
        )
        .await
        .map_err(|error| error.to_string())
    }

    async fn resume_after_switch(&self, source: &str) -> Result<(), String> {
        if self.source().await?.as_deref() != Some(source) {
            return Err("Roon pairing changed; playback was not resumed".into());
        }
        crate::api::dispatch_roon_runtime_command_via(
            self.gateway.as_ref(),
            source,
            crate::bus::Command::Play,
        )
        .await
        .map_err(|error| error.to_string())
    }
}

/// Compose the exact-instance Roon transport bridge without exposing adapters to surfaces.
#[cfg(feature = "naa-proxy")]
pub fn relay_source_control(
    state: &crate::api::AppState,
    instance: &str,
) -> Arc<dyn crate::adapters::hqplayer::naa_relay::RelaySourceControl> {
    Arc::new(RoonRelaySource {
        instance: instance.to_string(),
        links: Arc::downgrade(&state.hqp_zone_links),
        aggregator: state.aggregator.clone(),
        gateway: state.reliable_commands.clone(),
    })
}

/// Use the existing image-keyed endpoint, never a mutable current-cover URL.
#[cfg(feature = "naa-proxy")]
pub fn relay_artwork_url(
    listener: Option<std::net::SocketAddr>,
    interface: Option<&str>,
    source: &str,
    key: Option<&str>,
) -> Option<String> {
    if !source.starts_with("roon:") {
        return None;
    }
    let key = key.filter(|key| !key.is_empty())?;
    let listener = listener?;
    let ip = if listener.ip().is_unspecified() {
        interface?.parse::<std::net::IpAddr>().ok()?
    } else {
        listener.ip()
    };
    if ip.is_loopback() || ip.is_unspecified() || listener.port() == 0 {
        return None;
    }
    let address = std::net::SocketAddr::new(ip, listener.port());
    let mut url = reqwest::Url::parse(&format!("http://{address}/roon/image")).ok()?;
    // Relay lane: small by design (NAA relay picture budget), so it keeps the
    // explicit 300x300 now that /roon/image's unsized default is full-size.
    url.query_pairs_mut()
        .append_pair("image_key", key)
        .append_pair("width", "300")
        .append_pair("height", "300");
    let url = url.to_string();
    (url.len() <= 2048).then_some(url)
}
