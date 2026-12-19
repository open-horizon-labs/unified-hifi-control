//! Embedded DJ consent belongs to one pending registry handshake, not to an
//! IP, saved player or extension token. Server consent lives in supplemental.
use super::{
    supplemental::{self, NativeConfig, RoonSupplementalObservation as Observation},
    RoonAdapter, RoonRuntimeBridge,
};
use crate::aggregator::ZoneAggregator;
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::Value;
use std::{net::SocketAddr, sync::Arc};
use tokio::sync::Mutex;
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
    stop: CancellationToken,
    drained: CancellationToken,
}

impl Drop for Offer {
    fn drop(&mut self) {
        self.lifetime.cancel();
    }
}

impl Offer {
    pub(super) async fn describe(&self, status: &mut Value) {
        let direct = if !self.aggregate.phone_direct() {
            "available"
        } else {
            match self.aggregate.roon_supplemental().await {
                Some(Observation::Ready { .. }) => "ready",
                Some(Observation::Unavailable { .. }) => "unavailable",
                _ => "connecting",
            }
        };
        if self.lifetime.is_cancelled() {
            return;
        }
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

    fn start(&self, bridge: Arc<RoonRuntimeBridge>, listener: Option<String>) -> Running {
        let stop = self.lifetime.child_token();
        let lease = stop.clone();
        let config = self.config.clone();
        let library = self.library;
        let drained = CancellationToken::new();
        let signal = drained.clone().drop_guard();
        self.aggregate.select_phone_roon(stop.clone(), listener);
        tokio::spawn(async move {
            let _signal_on_exit = signal;
            supplemental::serve_direct(&bridge, &config, &lease, library).await;
        });
        Running { stop, drained }
    }

    async fn stop(&self) {
        // Keep the drain signal reachable even if the caller abandons Stop.
        // Only a new start can replace it, after the last room is withdrawn.
        let drained = {
            let active = self.active.lock().await;
            let Some(running) = active.as_ref() else {
                return;
            };
            running.stop.cancel();
            running.drained.clone()
        };
        drained.cancelled().await;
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
            let running = active
                .as_ref()
                .filter(|s| !s.stop.is_cancelled())
                .context("Direct Roon is not active.")?;
            offer
                .aggregate
                .select_phone_roon(running.stop.clone(), listener);
        } else if active.as_ref().is_none_or(|s| s.drained.is_cancelled()) {
            let bridge = self.runtime_bridge.clone().context("No Roon runtime.")?;
            *active = Some(offer.start(bridge, listener));
        } else if active.as_ref().is_some_and(|s| s.stop.is_cancelled()) {
            anyhow::bail!("Direct Roon is stopping.");
        }
        Ok(())
    }
}
