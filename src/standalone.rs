//! In-process LAN clients for the phone. The host owns the Tokio runtime and config directory.

use std::{net::IpAddr, sync::Arc, time::Instant};

use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use tokio::{sync::oneshot, task::JoinSet};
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
        openhome, roon, upnp, Startable,
    },
    aggregator::ZoneAggregator,
    api::{AdapterSettings, AppSettings, AppState},
    bus::{self, BusEvent, Zone},
    coordinator::AdapterCoordinator,
    devices::links::DeviceLinkStore,
    knobs::KnobStore,
};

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
        let server = roon_discovery::select(&servers, &self.roon_server_id)?;
        self.roon_port = server.port;
        Ok(server.host.into())
    }

    fn library_enabled(&self) -> bool {
        self.roon && !self.roon_core_id.trim().is_empty()
    }

    fn supplemental(&self, ip: Option<IpAddr>) -> Result<Option<roon::supplemental::NativeConfig>> {
        if !self.library_enabled() {
            return Ok(None);
        }
        let pin = self.roon_core_id.trim();
        ensure!(
            self.roon_server_id.is_empty() || self.roon_server_id == pin,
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
        roon::supplemental::NativeConfig::new(pin.to_owned(), (host, 9332).into(), id).map(Some)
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
    // FFI requests can overlap. Exclude link edits from admission through readback.
    pub pairing: tokio::sync::RwLock<()>,
}

impl PhoneHqp {
    fn new(config: &StandaloneConfig) -> Self {
        use sha2::{Digest, Sha256};
        let host = config.hqp_host.trim().to_ascii_lowercase();
        let endpoint = format!("{host}:{}:{}", config.hqp_port, config.hqp_web_port);
        let digest = Sha256::digest(endpoint.as_bytes());
        Self {
            name: format!("phone-{}", hex::encode(&digest[..16])),
            pairing: tokio::sync::RwLock::new(()),
        }
    }
}

pub struct StandaloneEngine {
    /// Discovery can be unavailable when restoring settings away from home.
    pub roon_issue: Option<String>,
    pub(crate) hqp: Option<PhoneHqp>,
    state: AppState,
    settings: AppSettings,
    tasks: JoinSet<()>,
}

impl StandaloneEngine {
    pub async fn start(mut config: StandaloneConfig) -> Result<Self> {
        let mut core = config.validate()?;
        let library_enabled = config.library_enabled();
        let mut roon_issue = None;
        // Restore by identity, not yesterday's DHCP address. A manual endpoint always
        // wins. Never keep other adapters offline just because Roon is unreachable.
        if config.roon
            && core.is_none()
            && (cfg!(target_os = "ios") || !config.roon_server_id.is_empty())
        {
            match config.find_server().await {
                Ok(ip) => core = Some(ip),
                Err(error) => {
                    config.roon = false;
                    roon_issue = Some(error.to_string());
                }
            }
        }
        let supplemental = config.supplemental(core)?;
        let mut settings = config.settings();
        settings.capabilities.roon_native_writes = Some(library_enabled);
        crate::tls::install_crypto_provider();
        let bus = bus::create_bus();
        let coordinator = Arc::new(AdapterCoordinator::new(bus.clone()));
        coordinator.register_from_settings(&settings.adapters).await;
        let aggregator = Arc::new(ZoneAggregator::new(bus.clone()));
        let runtime = bus::runtime::build_runtime(aggregator.clone(), 16, 64);
        let ingress = runtime.projection_ingress;
        let commands = runtime.commands;
        let knobs = KnobStore::new();
        let mut roon = roon::RoonAdapter::new_configured_with_runtime(
            bus.clone(),
            String::new(), // No control URL: the phone never serves a web UI.
            knobs.clone(),
            Some(Arc::new(roon::RoonRuntimeBridge::new(
                ingress.clone(),
                commands.clone(),
            ))),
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

        // Finish fallible configuration before spawning any adapter. Only selected clients
        // participate in lifecycle, including on shutdown or rollback after a partial start.
        let adapters: &mut Vec<Arc<dyn Startable>> = Arc::make_mut(&mut state.startable_adapters);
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
            state,
            settings,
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
        crate::zone_list::visible_zones_from(&self.state.aggregator, &self.settings).await
    }

    pub async fn roon_library_status(&self) -> &'static str {
        use roon::supplemental::RoonSupplementalObservation as Observation;

        if !self.settings.capabilities.roon_native_writes_enabled() {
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
            }) => "ready",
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

    #[test]
    fn a_saved_server_cannot_grant_library_access_to_a_different_pin() -> Result<()> {
        let config: StandaloneConfig = serde_json::from_value(serde_json::json!({
            "roon": true, "roonHost": "192.168.1.10",
            "roonServerID": "c15245cb-7696-49de-be0a-af0a8f6c4f98",
            "roonCoreID": "6edc99cd-030f-43c0-9a12-ec3c6ffbbcb1"
        }))?;
        assert!(config.supplemental(config.validate()?).is_err());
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
        assert!(config.supplemental(Some(found.host.into()))?.is_some());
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
        assert!(config.supplemental(host)?.is_none());
        config.roon_core_id = "c15245cb-7696-49de-be0a-af0a8f6c4f98".into();
        assert!(config.supplemental(host)?.is_some());
        assert!(config.supplemental(Some("203.0.113.1".parse()?)).is_err());
        config.roon_broker_id = "ab".repeat(16);
        assert!(config.supplemental(host).is_err());
        config.roon_core_id = "non-uuid".into();
        assert!(config.supplemental(host)?.is_some());
        config.roon_broker_id.clear();
        assert!(config.supplemental(host).is_err());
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
