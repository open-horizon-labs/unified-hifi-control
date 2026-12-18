//! Only the in-process DJ host can offer temporary direct control. A choice
//! belongs to one pending registry handshake, not to an IP, saved player or
//! extension token. The bridge never constructs a Host.
use super::{
    native::Session,
    supplemental::{self, NativeConfig, RoonSupplementalObservation as Observation},
    BusZone, PrefixedZoneId, RoonAdapter, RoonRuntimeBridge, PHONE_EXTENSION_ID,
};
use crate::aggregator::ZoneAggregator;
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::HashMap, net::SocketAddr, sync::Arc};
use tokio::{sync::Mutex, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub(super) struct Host {
    aggregate: Arc<ZoneAggregator>,
    address: SocketAddr,
    selected: String,
    library: Option<NativeConfig>,
}

impl RoonRuntimeBridge {
    pub(crate) fn offer_direct(
        &mut self,
        aggregate: Arc<ZoneAggregator>,
        address: SocketAddr,
        selected: &str,
        library: Option<NativeConfig>,
    ) {
        self.direct = Some(Arc::new(Host {
            aggregate,
            address,
            selected: selected.into(),
            library,
        }));
    }
}

impl Host {
    pub(super) fn offer(&self, id: &str, shutdown: &CancellationToken) -> Option<Arc<Offer>> {
        if !self.selected.is_empty() && self.selected != id {
            return None;
        }
        let broker = match &self.library {
            Some(pin) if pin.core_id == id => pin.broker_id,
            Some(_) => return None,
            None => Uuid::parse_str(id).ok()?.to_bytes_le(),
        };
        let config = NativeConfig::new(id.into(), self.address, broker).ok()?;
        Some(Arc::new(Offer {
            id: Uuid::new_v4().to_string(),
            aggregate: self.aggregate.clone(),
            library: self.library.is_some(),
            config,
            lifetime: shutdown.child_token(),
            active: Mutex::default(),
        }))
    }
}

pub(super) struct Offer {
    id: String,
    aggregate: Arc<ZoneAggregator>,
    library: bool,
    config: NativeConfig,
    lifetime: CancellationToken,
    active: Mutex<Option<Running>>,
}

struct Running {
    listener: Option<String>,
    stop: CancellationToken,
    task: JoinHandle<()>,
}

impl Drop for Offer {
    fn drop(&mut self) {
        self.lifetime.cancel();
    }
}

impl Offer {
    pub(super) async fn describe(&self, status: &mut Value) {
        let active = self.active.lock().await;
        if self.lifetime.is_cancelled() {
            return;
        }
        let direct = if active.is_none() {
            "available"
        } else {
            match self.aggregate.roon_supplemental().await {
                Some(Observation::Ready { .. }) => "ready",
                Some(Observation::Unavailable { .. }) => "unavailable",
                _ => "connecting",
            }
        };
        status["directID"] = self.id.as_str().into();
        status["direct"] = direct.into();
    }

    pub(super) fn invalidate(&self) {
        self.lifetime.cancel();
    }

    pub(super) async fn retire(&self) {
        self.invalidate();
        self.stop().await;
    }

    async fn stop(&self) {
        // Serialize Stop, Enable and registration. Never hold the adapter state
        // lock while draining a source or waiting on the projection actor.
        let mut active = self.active.lock().await;
        if let Some(running) = active.as_mut() {
            running.stop.cancel();
            if !self.library {
                self.aggregate.set_roon_native_writes(false);
            }
            if let Err(error) = (&mut running.task).await {
                tracing::warn!(%error, "direct Roon session did not shut down cleanly");
            }
            *active = None;
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
enum Choice {
    UseDirectRoon {
        #[serde(rename = "directID")]
        id: String,
        enabled: bool,
        listener: Option<String>,
    },
    DirectRoonListener {
        #[serde(rename = "directID")]
        id: String,
        listener: String,
    },
}

impl RoonAdapter {
    async fn offer(&self) -> Option<Arc<Offer>> {
        self.state
            .read()
            .await
            .awaiting_registration
            .as_ref()?
            .direct
            .clone()
    }

    pub(crate) fn is_phone(&self) -> bool {
        self.identity.id == PHONE_EXTENSION_ID
    }

    /// Capture the epoch before any other asynchronous command work. Holding
    /// the offer gate here keeps takeover from substituting another session.
    pub(crate) async fn direct_epoch(&self) -> Option<u64> {
        let offer = self.offer().await?;
        let active = offer.active.lock().await;
        let running = active.as_ref()?;
        match offer.aggregate.roon_supplemental().await {
            Some(Observation::Ready { epoch, .. }) if !running.stop.is_cancelled() => Some(epoch),
            _ => None,
        }
    }

    pub(crate) async fn phone_direct(&self) -> bool {
        match self.offer().await {
            Some(offer) => offer.active.lock().await.is_some() && !offer.lifetime.is_cancelled(),
            None => false,
        }
    }

    pub(crate) async fn direct_listener(&self) -> Option<String> {
        self.offer()
            .await?
            .active
            .lock()
            .await
            .as_ref()?
            .listener
            .clone()
    }

    pub(crate) async fn direct_choice(&self, request: Value) -> Result<()> {
        let choice = serde_json::from_value::<Choice>(request)?;
        let (id, enabled, listener) = match choice {
            Choice::UseDirectRoon {
                id,
                enabled,
                listener,
            } => (id, Some(enabled), listener),
            Choice::DirectRoonListener { id, listener } => (id, None, Some(listener)),
        };
        let offer = self
            .offer()
            .await
            .filter(|o| o.id == id)
            .context("The Roon connection changed. Check the selected server.")?;
        if enabled == Some(false) {
            offer.stop().await;
            return Ok(());
        }
        let mut active = offer.active.lock().await;
        ensure!(
            !offer.lifetime.is_cancelled(),
            "The Roon connection changed."
        );
        let listener = listener.filter(|id| !id.is_empty());
        if enabled.is_none() {
            active
                .as_mut()
                .context("Direct Roon is not active.")?
                .listener = listener;
        } else if active.is_none() {
            let bridge = self.runtime_bridge.clone().context("No Roon runtime.")?;
            let stop = offer.lifetime.child_token();
            let lease = stop.clone();
            let config = offer.config.clone();
            let library = offer.library;
            if !library {
                offer.aggregate.set_roon_native_writes(true);
            }
            let task = tokio::spawn(async move {
                supplemental::serve_direct(&bridge, &config, &lease, library).await;
            });
            *active = Some(Running {
                listener,
                stop,
                task,
            });
        }
        Ok(())
    }
}

/// Deltas go through the same ordered ingress as extension callbacks. Keep
/// only the previous snapshot to suppress unrelated graph pushes and retire
/// precisely the rooms owned by this session (including on interrupted sends).
#[derive(Default)]
pub(super) struct Rooms {
    previous: HashMap<String, BusZone>,
}

impl Rooms {
    pub(super) async fn update(
        &mut self,
        bridge: &RoonRuntimeBridge,
        session: &mut Session,
    ) -> Result<()> {
        let next = session.room_snapshot().await?;
        let missing = self
            .previous
            .keys()
            .filter(|id| !next.contains_key(*id))
            .cloned()
            .collect::<Vec<_>>();
        for (id, mut zone) in next {
            if self.previous.get(&id) == Some(&zone) {
                continue;
            }
            // Cache before awaiting admission: cancellation may arrive between
            // submission and acknowledgement. The comparison omits wall time.
            self.previous.insert(id, zone.clone());
            zone.last_updated = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
            bridge.publish_zone(zone).await?;
        }
        for id in missing {
            bridge
                .publish_removed(PrefixedZoneId::roon(id.clone()))
                .await?;
            self.previous.remove(&id);
        }
        Ok(())
    }

    pub(super) async fn retire(&mut self, bridge: &RoonRuntimeBridge) {
        for (id, _) in self.previous.drain() {
            if let Err(error) = bridge.publish_removed(PrefixedZoneId::roon(id)).await {
                tracing::warn!(%error, "failed to retire direct Roon room");
            }
        }
    }
}
