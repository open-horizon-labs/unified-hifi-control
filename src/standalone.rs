//! In-process LAN clients for the phone. The host owns the Tokio runtime and config directory.

use std::{
    net::IpAddr,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{anyhow, ensure, Context, Result};
use rust_mcp_sdk::schema::{
    CallToolRequestParams, CallToolResult, ClientCapabilities, RequestMetaObject, Tool,
    LATEST_PROTOCOL_VERSION,
};
use serde::Deserialize;
use serde_json::{Map, Value};
use tokio::{
    sync::{
        broadcast::{self, error::RecvError},
        oneshot, watch, Mutex,
    },
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;

pub mod roon_discovery;

use crate::{
    adapters::{
        self,
        devices::DeviceAdapterSet,
        hqplayer,
        library_commands::LibraryCommandWorker,
        lms,
        musicassistant::{MusicAssistantAdapter, MusicAssistantConfig},
        openhome, roon, upnp,
    },
    aggregator::ZoneAggregator,
    api::{AdapterSettings, AppSettings, AppState},
    bus::{self, BusEvent, Zone},
    coordinator::AdapterCoordinator,
    devices::links::DeviceLinkStore,
    knobs::KnobStore,
    mcp::handler::HifiMcpHandler,
};

/// `changes` answers at least this often, so a host notices a stopped runtime promptly.
pub const CHANGE_HEARTBEAT: Duration = Duration::from_secs(2);

/// Do not derive Debug or Serialize: this contains the host's session credentials.
#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct StandaloneConfig {
    pub roon: bool,
    pub roon_host: String,
    pub roon_port: u16,
    #[serde(rename = "roonServerID")]
    pub roon_server_id: String,
    #[serde(rename = "roonCoreID")]
    pub roon_core_id: String,
    #[serde(rename = "roonBrokerID")]
    pub roon_broker_id: String,
    pub lms: bool,
    pub lms_host: String,
    pub lms_port: u16,
    pub lms_user: String,
    pub lms_password: String,
    pub music_assistant: bool,
    pub ma_host: String,
    pub ma_port: u16,
    pub ma_token: String,
    #[serde(rename = "maTLS")]
    pub ma_tls: bool,
    pub openhome: bool,
    pub upnp: bool,
    pub hqplayer: bool,
    pub hqp_host: String,
    pub hqp_port: u16,
    pub hqp_web_port: u16,
    pub hqp_username: Option<String>,
    pub hqp_password: Option<String>,
    pub devices: bool,
    /// Keep the shared listening journal. Off unless the host opts in, so an app that
    /// already keeps its own history never persists a second copy.
    pub journal: bool,
}

impl Default for StandaloneConfig {
    fn default() -> Self {
        Self {
            roon: false,
            roon_host: String::new(),
            roon_port: 9330,
            roon_server_id: String::new(),
            roon_core_id: String::new(),
            roon_broker_id: String::new(),
            lms: false,
            lms_host: String::new(),
            lms_port: 9000,
            lms_user: String::new(),
            lms_password: String::new(),
            music_assistant: false,
            ma_host: String::new(),
            ma_port: 8095,
            ma_token: String::new(),
            ma_tls: true,
            openhome: false,
            upnp: false,
            hqplayer: false,
            hqp_host: String::new(),
            hqp_port: 4321,
            hqp_web_port: 8088,
            hqp_username: None,
            hqp_password: None,
            devices: false,
            journal: false,
        }
    }
}

impl StandaloneConfig {
    fn settings(&self) -> AppSettings {
        AppSettings {
            adapters: AdapterSettings {
                roon: self.roon,
                lms: self.lms,
                musicassistant: self.music_assistant,
                openhome: self.openhome,
                upnp: self.upnp,
                hqplayer: self.hqplayer,
                devices: self.devices,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    async fn find_server(&mut self) -> Result<IpAddr> {
        let servers = roon_discovery::discover().await?;
        let selected = self.roon_server_id.trim();
        let id = if selected.is_empty() {
            self.roon_core_id.trim()
        } else {
            selected
        };
        let server = roon_discovery::select(&servers, id)?;
        self.roon_port = server.port;
        Ok(server.host.into())
    }

    fn library_enabled(&self) -> bool {
        self.roon && !self.roon_core_id.trim().is_empty()
    }

    fn supplemental(
        &self,
        ip: Option<IpAddr>,
        port: u16,
    ) -> Result<Option<roon::supplemental::NativeConfig>> {
        if !self.library_enabled() {
            return Ok(None);
        }
        let pin = self.roon_core_id.trim();
        let selected = self.roon_server_id.trim();
        ensure!(
            selected.is_empty() || selected == pin,
            "The selected Roon Server does not match the pinned Core. Choose the server again."
        );
        let host = ip.context("Enter the pinned Roon Server IP address")?;
        let broker = self.roon_broker_id.trim();
        let id = if broker.is_empty() {
            uuid::Uuid::parse_str(pin)
                .context("This Core ID also needs a 32-digit hexadecimal broker ID")?
                .to_bytes_le()
        } else {
            let mut bytes = [0; 16];
            hex::decode_to_slice(broker, &mut bytes)
                .context("Enter the 32-digit hexadecimal broker ID")?;
            bytes
        };
        roon::supplemental::NativeConfig::new(pin.to_owned(), (host, port).into(), id).map(Some)
    }

    fn validate(&self) -> Result<Option<IpAddr>> {
        // These clients interpolate a host into an authority. Never accept userinfo, a path,
        // or an embedded port that could redirect a credential to another endpoint.
        for (enabled, provider, host, port) in [
            (self.lms, "LMS", &self.lms_host, self.lms_port),
            (
                self.music_assistant,
                "Music Assistant",
                &self.ma_host,
                self.ma_port,
            ),
            (self.hqplayer, "HQPlayer", &self.hqp_host, self.hqp_port),
        ] {
            if !enabled {
                continue;
            }
            let host = host.trim();
            let ipv6 = host
                .strip_prefix('[')
                .and_then(|ip| ip.strip_suffix(']'))
                .is_some_and(|ip| ip.parse::<std::net::Ipv6Addr>().is_ok());
            ensure!(
                ipv6 || (!host.is_empty()
                    && host
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))),
                "Enter a host name or IP address without a URL or port for {provider}"
            );
            ensure!(port != 0, "Enter a valid port for {provider}");
        }
        if self.hqplayer {
            ensure!(self.hqp_web_port != 0, "Enter a valid HQPlayer web port");
        }
        if !self.roon {
            return Ok(None);
        }
        let host = self.roon_host.trim();
        if host.is_empty() {
            return Ok(None);
        }
        ensure!(self.roon_port != 0, "Enter a valid Roon Core port");
        Ok(Some(
            host.parse().context("Enter the Roon Core IP address")?,
        ))
    }
}

/// The manager uses its instance name as the durable zone identity. Never reuse the
/// default name across phone configurations: that would silently move saved links.
pub(crate) struct PhoneHqp {
    pub name: String,
    // Each FFI command holds one permit through readback. Link edits need all of them.
    pub pairing: tokio::sync::Semaphore,
}

impl PhoneHqp {
    fn new(config: &StandaloneConfig) -> Self {
        use sha2::{Digest, Sha256};
        let host = config.hqp_host.trim().to_ascii_lowercase();
        let endpoint = format!("{host}:{}:{}", config.hqp_port, config.hqp_web_port);
        let digest = Sha256::digest(endpoint.as_bytes());
        Self {
            name: format!("phone-{}", hex::encode(&digest[..16])),
            pairing: tokio::sync::Semaphore::new(Self::PAIRING_PERMITS as usize),
        }
    }
}

pub struct StandaloneEngine {
    /// Discovery can be unavailable when restoring settings away from home.
    pub roon_issue: Option<String>,
    pub(crate) journal_enabled: bool,
    pub(crate) memory: crate::phone::memory::Memory,
    pub(crate) performance: crate::phone::performance::Performance,
    pub(crate) hqp: Option<PhoneHqp>,
    state: AppState,
    mcp: HifiMcpHandler,
    /// Subscribed before any adapter starts and kept between polls: nothing published
    /// while the host is busy rereading is lost. Locked by one waiter at a time.
    changes: Mutex<Changes>,
    tasks: JoinSet<()>,
}

struct Changes {
    events: broadcast::Receiver<BusEvent>,
    companion: watch::Receiver<()>,
}

/// State whose owner publishes directly to the bus. For rooms and devices,
/// wait for the aggregator's post-commit notification instead of racing it.
fn bus_change(event: &BusEvent) -> bool {
    matches!(
        event,
        BusEvent::ZonesFlushed { .. }
            | BusEvent::DeviceAnomaly { .. }
            | BusEvent::AdapterConnected { .. }
            | BusEvent::AdapterDisconnected { .. }
            | BusEvent::AdapterStopped { .. }
            | BusEvent::RoonConnected { .. }
            | BusEvent::RoonDisconnected
            | BusEvent::HqpConnected { .. }
            | BusEvent::HqpDisconnected { .. }
            | BusEvent::LmsConnected { .. }
            | BusEvent::LmsDisconnected { .. }
            | BusEvent::ShuttingDown { .. }
    )
}

impl StandaloneEngine {
    pub async fn start(config: StandaloneConfig) -> Result<Self> {
        Self::start_at(config, 9332).await
    }

    /// Test the two protocols on independent ephemeral loopback ports.
    #[doc(hidden)]
    pub async fn start_with_roon_native_port_for_tests(
        config: StandaloneConfig,
        port: u16,
    ) -> Result<Self> {
        ensure!(
            config.validate()?.is_some_and(|ip| ip.is_loopback()) && port != 0,
            "Test Roon server must be on loopback."
        );
        Self::start_at(config, port).await
    }

    async fn start_at(mut config: StandaloneConfig, native_port: u16) -> Result<Self> {
        let mut core = config.validate()?;
        let library_enabled = config.library_enabled();
        let selected =
            core.is_some() || !config.roon_server_id.trim().is_empty() || library_enabled;
        let mut roon_issue = None;
        // Restore by identity, not yesterday's DHCP address. A manual endpoint always
        // wins. Never keep other adapters offline just because Roon is unreachable.
        if config.roon && core.is_none() {
            match config.find_server().await {
                Ok(ip) => core = Some(ip),
                Err(error) => {
                    config.roon = false;
                    roon_issue = Some(error.to_string());
                }
            }
        }
        let supplemental = config.supplemental(core, native_port)?;
        let mut settings = config.settings();
        settings.capabilities.roon_native_writes = Some(library_enabled);
        crate::tls::install_crypto_provider();
        let bus = bus::create_bus();
        let changes = bus.subscribe();
        let coordinator = Arc::new(AdapterCoordinator::embedded(bus.clone(), settings).await);
        let (updates, companion_changes) = watch::channel(());
        let aggregator = Arc::new(ZoneAggregator::new(bus.clone()).with_companion_updates(updates));
        let runtime = bus::runtime::build_runtime(aggregator.clone(), 16, 64);
        let ingress = runtime.projection_ingress;
        let commands = runtime.commands;
        let knobs = KnobStore::new();
        let mut bridge = roon::RoonRuntimeBridge::new(ingress.clone(), commands.clone());
        if let Some(ip) = core.filter(|_| selected) {
            bridge.offer_direct(
                aggregator.clone(),
                (ip, native_port).into(),
                config.roon_server_id.trim(),
                supplemental.clone(),
            );
        }
        let mut roon = roon::RoonAdapter::new_configured_with_runtime(
            bus.clone(),
            String::new(), // No control URL: the phone never serves a web UI.
            knobs.clone(),
            Some(Arc::new(bridge)),
        )
        .for_phone();
        if let Some(ip) = core {
            roon = roon.with_core_address(ip, config.roon_port);
        }
        let roon = Arc::new(roon);
        let instances = Arc::new(hqplayer::HqpInstanceManager::new_with_runtime(
            bus.clone(),
            Arc::new(hqplayer::HqpRuntimeBridge::new(
                ingress.clone(),
                commands.clone(),
            )),
        ));
        let phone_hqp = config.hqplayer.then(|| PhoneHqp::new(&config));
        let hqp = match &phone_hqp {
            Some(session) => instances.get_or_create(&session.name).await,
            None => instances.get_default().await,
        };
        let links = Arc::new(hqplayer::HqpZoneLinkService::new(instances.clone()));
        let (lms, cli) = lms::create_lms_session(
            bus.clone(),
            Some(Arc::new(lms::LmsRuntimeBridge::new(
                ingress.clone(),
                commands.clone(),
            ))),
        );
        let openhome = Arc::new(openhome::OpenHomeAdapter::new_with_runtime(
            bus.clone(),
            Some(Arc::new(openhome::OpenHomeRuntimeBridge::new(
                ingress.clone(),
                commands.clone(),
            ))),
        ));
        let upnp = Arc::new(upnp::UPnPAdapter::new_with_runtime(
            bus.clone(),
            Some(Arc::new(upnp::UPnPRuntimeBridge::new(
                ingress,
                commands.clone(),
            ))),
        ));
        let mut state = AppState::new(
            roon,
            hqp,
            instances,
            links,
            lms,
            openhome,
            upnp,
            knobs,
            bus.clone(),
            aggregator.clone(),
            coordinator.clone(),
            Vec::new(),
            Instant::now(),
            CancellationToken::new(),
        )
        .with_reliable_commands(commands.clone());
        // Native lists can exceed the conversation cache. Keep every selection
        // usable for the provider session's lifetime, purging expired refs on mint.
        state.mcp_refs = crate::mcp::refs::RefTable::with_capacity_and_ttl(
            usize::MAX,
            crate::mcp::refs::DEFAULT_TTL,
        );

        // Finish fallible configuration before spawning any adapter. Only selected clients
        // participate in lifecycle, including on shutdown or rollback after a partial start.
        let adapters = Arc::make_mut(&mut state.startable_adapters);
        if config.music_assistant {
            let ma = MusicAssistantConfig {
                host: config.ma_host.trim().to_owned(),
                port: config.ma_port,
                token: config.ma_token,
                tls: config.ma_tls,
                // The adapter additionally restricts plaintext to local peers.
                allow_insecure_http: !config.ma_tls,
            };
            let client = MusicAssistantAdapter::new(bus.clone(), ma.clone())?;
            state.musicassistant.install(Arc::new(client), ma).await?;
            state
                .adapter_registry
                .register_with_lifecycle(state.musicassistant.clone(), state.musicassistant.clone())
                .await;
            state
                .adapter_registry
                .register_library("musicassistant", state.musicassistant.clone())
                .await;
            coordinator
                .register_companion(
                    "musicassistant",
                    Arc::new(LibraryCommandWorker::new(
                        "musicassistant-library",
                        "musicassistant",
                        state.musicassistant.clone(),
                        commands,
                        state.shutdown.clone(),
                    )),
                )
                .await;
            adapters.push(state.musicassistant.clone());
        }
        if config.roon {
            if let Some(pin) = supplemental {
                let worker = state
                    .roon
                    .supplemental_worker(pin)
                    .context("Could not attach Roon collections")?;
                coordinator.register_companion("roon", worker).await;
                // This engine owns a private aggregator. The router still requires a live,
                // pinned extension registration and the matching native session epoch.
                aggregator.set_roon_native_writes(library_enabled);
            }
            state
                .adapter_registry
                .register_library("roon", state.roon.clone())
                .await;
            adapters.push(state.roon.clone());
        }
        if config.lms {
            state
                .lms
                .configure_session(
                    config.lms_host.trim().to_owned(),
                    Some(config.lms_port),
                    (!config.lms_user.is_empty()).then_some(config.lms_user),
                    (!config.lms_password.is_empty()).then_some(config.lms_password),
                )
                .await;
            coordinator.register_companion("lms", cli).await;
            state
                .adapter_registry
                .register_library("lms", state.lms.clone())
                .await;
            adapters.push(state.lms.clone());
        }
        if config.hqplayer {
            // Configure the fresh named adapter in memory; manager.add_instance would
            // also write the session's Keychain credentials into hqp-config.json.
            state
                .hqplayer
                .configure(
                    config.hqp_host.trim().to_owned(),
                    Some(config.hqp_port),
                    Some(config.hqp_web_port),
                    config.hqp_username.filter(|s| !s.is_empty()),
                    config.hqp_password.filter(|s| !s.is_empty()),
                )
                .await;
            adapters.push(state.hqp_instances.clone());
        }
        if config.openhome {
            adapters.push(state.openhome.clone());
        }
        if config.upnp {
            adapters.push(state.upnp.clone());
        }
        if config.devices {
            let devices = Arc::new(DeviceAdapterSet::new(adapters::device_families(
                bus.clone(),
            )));
            for driver in devices.families() {
                state.devices.register_driver(driver.clone()).await;
            }
            if let Ok(document) = DeviceLinkStore::open_default().document().await {
                devices
                    .set_manual_devices(document.discovery_devices())
                    .await;
            }
            adapters.push(devices);
        }

        // Broadcast discovery has no replay: wait for the subscriber before the first start.
        let mut tasks = JoinSet::new();
        let (ready, subscribed) = oneshot::channel();
        tasks.spawn(async move { aggregator.run_with_ready(ready).await });
        subscribed
            .await
            .context("Zone aggregator stopped during startup")?;
        tasks.spawn(runtime.projection_actor.run());
        if config.devices {
            if let Err(error) = state.devices.load().await {
                tracing::warn!(%error, "Device links unavailable; continuing unlinked");
            }
            tasks.spawn(state.devices.journal().run(bus, state.shutdown.clone()));
        }
        let engine = Self {
            roon_issue,
            hqp: phone_hqp,
            journal_enabled: config.journal,
            // Only an opted-in host persists the journal; otherwise it lives for this session.
            memory: if config.journal {
                crate::phone::memory::Memory::persistent()
            } else {
                Default::default()
            },
            performance: Default::default(),
            mcp: HifiMcpHandler::new(state.clone()),
            state,
            changes: Mutex::new(Changes {
                events: changes,
                companion: companion_changes,
            }),
            tasks,
        };
        if let Err(error) = engine.start_clients().await {
            engine.shutdown().await;
            return Err(error);
        }
        Ok(engine)
    }

    async fn start_clients(&self) -> Result<()> {
        for adapter in self.state.startable_adapters.iter() {
            let started = self
                .state
                .coordinator
                .start_enabled(adapter)
                .await
                .with_context(|| format!("Could not start {}", adapter.name()))?;
            ensure!(started, "{} is not configured", adapter.name());
        }
        Ok(())
    }

    pub fn state(&self) -> &AppState {
        &self.state
    }

    pub async fn rooms(&self) -> Vec<Zone> {
        crate::zone_list::visible_zones(&self.state).await
    }

    /// The MCP tools this engine serves, gated by its own adapter selection.
    pub fn tools(&self) -> Vec<Tool> {
        self.mcp.list_tools()
    }

    /// One MCP `tools/call` through the server's own handler. A failure the SDK would
    /// report as a protocol error becomes the same `isError` result its transports send.
    pub async fn call_tool(
        &self,
        name: String,
        arguments: Option<Map<String, Value>>,
    ) -> Result<Value> {
        let params = CallToolRequestParams {
            name,
            arguments,
            meta: RequestMetaObject::new(LATEST_PROTOCOL_VERSION, ClientCapabilities::default()),
            input_responses: None,
            request_state: None,
        };
        let result = self
            .mcp
            .call_tool(params)
            .await
            .unwrap_or_else(CallToolResult::with_error);
        Ok(serde_json::to_value(result)?)
    }

    /// True once rooms, devices or a provider connection changed since the previous
    /// call; false after [`CHANGE_HEARTBEAT`] without one. A lagged subscription counts
    /// as a change because the gap may have hidden one.
    pub async fn changes(&self) -> Result<bool> {
        let mut changes = self
            .changes
            .try_lock()
            .map_err(|_| anyhow!("Only one observer can wait for player changes."))?;
        let Changes { events, companion } = &mut *changes;
        let changed = tokio::time::timeout(CHANGE_HEARTBEAT, async {
            let bus_changed = async {
                loop {
                    match events.recv().await {
                        Ok(event) if bus_change(&event) => break,
                        Ok(_) => {}
                        Err(RecvError::Lagged(_)) => break,
                        // The engine owns the sender; only the heartbeat can end this wait.
                        Err(RecvError::Closed) => std::future::pending::<()>().await,
                    }
                }
            };
            tokio::select! {
                _ = bus_changed => {}
                Ok(()) = companion.changed() => {}
            }
        })
        .await
        .is_ok();
        if changed {
            // Everything already queued precedes the host's reread, so it is covered too.
            // Jump to the current tail instead of chasing a busy producer indefinitely.
            *events = events.resubscribe();
            let _ = companion.borrow_and_update();
        }
        Ok(changed)
    }

    pub async fn roon_library_status(&self) -> &'static str {
        use roon::supplemental::RoonSupplementalObservation as Observation;

        let library = self
            .state
            .app_settings()
            .capabilities
            .roon_native_writes_enabled();
        if !library && !self.state.aggregator.phone_direct() {
            return "disabled";
        }
        if self.roon_issue.is_some() {
            return "unavailable";
        }
        match self.state.aggregator.roon_supplemental().await {
            // The coordinator starts the worker before its first snapshot is committed.
            None | Some(Observation::AwaitingPairedCore) => "pairing",
            Some(Observation::Connecting { .. }) => "connecting",
            Some(Observation::Unavailable { .. }) => "unavailable",
            Some(Observation::Ready {
                writes_enabled: true,
                ..
            }) if library => "ready",
            Some(Observation::Ready { .. }) => "readOnly",
        }
    }

    pub async fn shutdown(mut self) {
        self.state.aggregator.set_roon_native_writes(false);
        self.state.shutdown.cancel();
        // Keep the projection actor alive while providers retire their last observations.
        self.state
            .coordinator
            .stop_all(&self.state.startable_adapters)
            .await;
        self.state
            .bus
            .publish(BusEvent::ShuttingDown { reason: None });
        self.tasks.shutdown().await;
        if self.journal_enabled {
            if let Err(error) = self.memory.flush().await {
                tracing::warn!(%error, "Could not save the listening journal on shutdown");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_switches_override_server_defaults_and_ignore_disabled_endpoints() -> Result<()> {
        let config: StandaloneConfig = serde_json::from_str(
            r#"{"musicAssistant":true,"maHost":"music.local","maTLS":false,"roonHost":"bad","lmsPort":0}"#,
        )?;
        assert!(config.validate()?.is_none());
        let enabled = config.settings().adapters;
        assert!(enabled.musicassistant);
        assert!(!enabled.roon && !enabled.lms && !enabled.spotify && !enabled.applemusic);
        assert!(!config.ma_tls);
        Ok(())
    }

    #[tokio::test]
    async fn phone_collection_writes_end_with_the_opted_in_session() -> Result<()> {
        // Keep the extension handshake pending: write policy alone must never mean ready.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let roon_port = listener.local_addr()?.port();
        let settings = |pin: &str| StandaloneConfig {
            roon: true,
            roon_host: "127.0.0.1".into(),
            roon_port,
            roon_server_id: "c15245cb-7696-49de-be0a-af0a8f6c4f98".into(),
            roon_core_id: pin.into(),
            ..Default::default()
        };
        let extension = StandaloneEngine::start(settings("")).await?;
        assert!(extension
            .state()
            .aggregator
            .roon_native_write_grant()
            .is_none());
        assert_eq!(extension.roon_library_status().await, "disabled");
        extension.shutdown().await;

        let phone =
            StandaloneEngine::start(settings("c15245cb-7696-49de-be0a-af0a8f6c4f98")).await?;
        let grant = phone
            .state()
            .aggregator
            .roon_native_write_grant()
            .context("phone library opt-in did not authorize writes")?;
        assert!(!grant.is_cancelled());
        assert_eq!(phone.roon_library_status().await, "pairing");
        phone.shutdown().await;
        assert!(grant.is_cancelled());
        Ok(())
    }

    fn zone(zone_id: &str) -> Zone {
        Zone {
            zone_id: zone_id.into(),
            zone_name: zone_id.into(),
            state: bus::PlaybackState::Stopped,
            volume_control: None,
            now_playing: None,
            source: zone_id.split(':').next().unwrap_or_default().into(),
            is_controllable: true,
            is_seekable: false,
            last_updated: 0,
            is_play_allowed: true,
            is_pause_allowed: true,
            is_next_allowed: true,
            is_previous_allowed: true,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn changes_survive_between_polls_and_cancelled_waiters() -> Result<()> {
        let engine = StandaloneEngine::start(StandaloneConfig::default()).await?;
        while engine.changes().await? {}
        let bus = &engine.state().bus;
        // Published while nobody waits; both precede the host's reread, so one report.
        bus.publish(BusEvent::LmsConnected { host: "a".into() });
        bus.publish(BusEvent::LmsDisconnected { host: "a".into() });
        assert!(engine.changes().await?);
        let quiet = tokio::time::Instant::now();
        assert!(!engine.changes().await?);
        assert!(quiet.elapsed() >= CHANGE_HEARTBEAT);
        bus.publish(BusEvent::HealthCheck { timestamp: 1 });
        assert!(
            !engine.changes().await?,
            "traffic that changes nothing visible"
        );

        // A second observer would split events between hosts.
        let (first, second) = tokio::join!(engine.changes(), engine.changes());
        assert!(!first?);
        assert!(second.is_err());
        // An abandoned wait returns the subscription with its queue intact.
        assert!(
            tokio::time::timeout(Duration::from_millis(10), engine.changes())
                .await
                .is_err()
        );
        bus.publish(BusEvent::LmsConnected { host: "a".into() });
        assert!(engine.changes().await?);
        engine.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn tools_follow_the_engine_selection_not_a_settings_file() -> Result<()> {
        let engine = StandaloneEngine::start(StandaloneConfig::default()).await?;
        assert!(!engine
            .tools()
            .iter()
            .any(|tool| tool.name.starts_with("hifi_hqplayer")
                || matches!(tool.name.as_str(), "hifi_devices" | "hifi_admin")));
        let admin = engine
            .call_tool(
                "hifi_admin".into(),
                Some(Map::from_iter([(
                    "action".into(),
                    Value::from("settings_read"),
                )])),
            )
            .await?;
        assert_eq!(admin["isError"], true);
        assert!(admin["structuredContent"]["refusal"]["detail"]
            .as_str()
            .unwrap()
            .contains("embedded MCP"));
        // Cached tools must follow the same switches as a fresh list; inventory can
        // otherwise succeed against an inactive device service.
        let disabled = engine
            .call_tool(
                "hifi_devices".into(),
                Some(Map::from_iter([(
                    "action".into(),
                    Value::String("list".into()),
                )])),
            )
            .await?;
        assert_eq!(disabled["isError"], true);
        assert_eq!(disabled["structuredContent"]["outcome"], "unsupported");
        // A server's defaults enable Roon. This engine did not, so its rooms stay hidden.
        let bus = &engine.state().bus;
        bus.publish(BusEvent::ZoneDiscovered {
            zone: zone("roon:den"),
        });
        bus.publish(BusEvent::ZoneDiscovered {
            zone: zone("someprovider:kitchen"),
        });
        tokio::time::timeout(Duration::from_secs(1), async {
            while engine.state().aggregator.get_zones().await.len() < 2 {
                tokio::task::yield_now().await;
            }
        })
        .await?;
        let listed = engine.call_tool("hifi_zones".into(), None).await?;
        assert_ne!(listed["isError"], true);
        let listed = listed.to_string();
        assert!(listed.contains("someprovider:kitchen"));
        assert!(!listed.contains("roon:den"));
        let rooms = engine.rooms().await;
        assert_eq!(rooms.len(), 1);
        assert_eq!(rooms[0].zone_id, "someprovider:kitchen");
        let missing = engine.call_tool("hifi_missing".into(), None).await?;
        assert_eq!(missing["isError"], true);
        engine.shutdown().await;
        Ok(())
    }

    #[test]
    fn each_host_registers_its_own_roon_extension() {
        use roon::{IPHONE_EXTENSION_ID, PHONE_EXTENSION_ID, PHONE_EXTENSION_NAME};
        assert_eq!(
            PHONE_EXTENSION_ID == IPHONE_EXTENSION_ID,
            cfg!(target_os = "ios")
        );
        assert_eq!(
            PHONE_EXTENSION_NAME.contains("iOS"),
            cfg!(target_os = "ios")
        );
        let config: StandaloneConfig = serde_json::from_str("{}").unwrap();
        assert!(!config.journal, "the journal is opt-in");
    }

    #[test]
    fn a_saved_server_cannot_grant_library_access_to_a_different_pin() -> Result<()> {
        let config: StandaloneConfig = serde_json::from_value(serde_json::json!({
            "roon": true, "roonHost": "192.168.1.10",
            "roonServerID": "c15245cb-7696-49de-be0a-af0a8f6c4f98",
            "roonCoreID": "6edc99cd-030f-43c0-9a12-ec3c6ffbbcb1"
        }))?;
        assert!(config.supplemental(config.validate()?, 9332).is_err());
        Ok(())
    }

    #[test]
    fn automatic_roon_uses_the_discovered_endpoint_for_both_connections() -> Result<()> {
        let mut config: StandaloneConfig = serde_json::from_value(serde_json::json!({
            "roon": true, "roonServerID": "c15245cb-7696-49de-be0a-af0a8f6c4f98",
            "roonCoreID": "c15245cb-7696-49de-be0a-af0a8f6c4f98"
        }))?;
        assert_eq!(config.validate()?, None);
        let servers = [roon_discovery::Server {
            id: config.roon_server_id.clone(),
            name: "Home".into(),
            host: [192, 168, 1, 29].into(),
            port: 9331,
        }];
        let found = roon_discovery::select(&servers, &config.roon_server_id)?;
        assert!(config
            .supplemental(Some(found.host.into()), 9332)?
            .is_some());
        config.roon_host = "not an IP".into();
        assert!(config.validate().is_err());
        Ok(())
    }

    #[test]
    fn phone_collections_require_an_explicit_lan_pin_and_matching_broker() -> Result<()> {
        let mut config = StandaloneConfig {
            roon: true,
            roon_host: "192.168.1.42".into(),
            ..Default::default()
        };
        let host = config.validate()?;
        assert!(config.supplemental(host, 9332)?.is_none());
        config.roon_core_id = "c15245cb-7696-49de-be0a-af0a8f6c4f98".into();
        assert!(config.supplemental(host, 9332)?.is_some());
        assert!(config
            .supplemental(Some("203.0.113.1".parse()?), 9332)
            .is_err());
        config.roon_broker_id = "ab".repeat(16);
        assert!(config.supplemental(host, 9332).is_err());
        config.roon_core_id = "non-uuid".into();
        assert!(config.supplemental(host, 9332)?.is_some());
        config.roon_broker_id.clear();
        assert!(config.supplemental(host, 9332).is_err());
        Ok(())
    }

    #[test]
    fn reject_ambiguous_credential_destinations_before_starting_clients() -> Result<()> {
        for host in [
            "",
            "user@other.local",
            "a.local/path",
            "a.local:9000",
            "http://a.local",
        ] {
            let config = StandaloneConfig {
                music_assistant: true,
                ma_host: host.into(),
                ..Default::default()
            };
            assert!(config.validate().is_err());
        }
        let config: StandaloneConfig = serde_json::from_str(
            r#"{"musicAssistant":true,"maHost":"[fd00::1]","roon":true,"roonHost":" 192.168.1.2 "}"#,
        )?;
        assert!(config.ma_tls);
        assert_eq!(config.validate()?, Some(IpAddr::from([192, 168, 1, 2])));
        Ok(())
    }
}
