//! The registry owns peer identity. Controllers can only act on the current
//! offer, never provide an address or convert a pending offer into a pairing.
use super::{history, Access, NativeConfig, RoonSupplementalObservation as Observation};
use anyhow::{bail, ensure, Context, Result};
use std::sync::{Arc, OnceLock};
use tokio::sync::{watch, Semaphore};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Default)]
pub(crate) struct Pairing(OnceLock<Setup>);

struct Setup {
    pin: Option<NativeConfig>,
    server: bool,
    selection: watch::Sender<Selection>,
    history: Option<history::Control>,
}

struct Peer {
    name: String,
    config: Option<NativeConfig>,
    paired: bool,
    shutdown: CancellationToken,
    // A handoff must drain the temporary room publisher before the extension
    // can publish its first snapshot, even if a stop was already requested.
    publisher: Semaphore,
}

pub(super) struct Lease {
    peer: Arc<Peer>,
    stop: CancellationToken,
}

impl Lease {
    pub(super) async fn run(&self, bridge: &super::RoonRuntimeBridge, stop: &CancellationToken) {
        let Ok(_publisher) = self.peer.publisher.acquire().await else {
            return;
        };
        let Some(config) = &self.peer.config else {
            return;
        };
        let access = if self.peer.paired {
            Access::Paired
        } else {
            Access::Temporary { library: false }
        };
        super::supervise(bridge, config, &self.stop, stop, access).await;
        if !stop.is_cancelled() {
            if let Err(error) = super::Publisher::new(bridge)
                .status(Some(Observation::AwaitingPairedCore))
                .await
            {
                tracing::debug!(%error, "Roon projection already retired");
            }
        }
    }
}

pub(super) struct Selection {
    enabled: bool,
    id: Uuid,
    peer: Option<Arc<Peer>>,
    lease: Option<Arc<Lease>>,
}

impl Selection {
    pub(super) fn active(&self) -> Option<Arc<Lease>> {
        self.lease
            .as_ref()
            .filter(|l| !l.stop.is_cancelled())
            .cloned()
    }

    fn select(&mut self, peer: Option<Arc<Peer>>, start: bool) {
        if let Some(old) = self.lease.take() {
            old.stop.cancel();
        }
        self.id = Uuid::new_v4();
        self.peer = peer;
        if let Some(peer) = self
            .peer
            .as_ref()
            .filter(|p| self.enabled && start && p.config.is_some() && !p.shutdown.is_cancelled())
        {
            self.lease = Some(Arc::new(Lease {
                peer: peer.clone(),
                stop: peer.shutdown.child_token(),
            }));
        }
    }
}

pub(in crate::adapters::roon) struct Registration {
    selection: watch::Sender<Selection>,
    peer: Arc<Peer>,
    token: Option<String>,
}

impl Registration {
    pub(in crate::adapters::roon) fn pairing(&self, state: &roon_api::RoonState) {
        let Some(token) = &self.token else { return };
        let Some(config) = &self.peer.config else {
            return;
        };
        if !history::paired(&config.core_id, token, state) {
            self.revoke();
            return;
        }
        self.selection.send_if_modified(|s| {
            if s.peer.is_some() || self.peer.shutdown.is_cancelled() {
                return false;
            }
            s.select(Some(self.peer.clone()), true);
            true
        });
    }

    fn revoke(&self) {
        self.selection.send_if_modified(|s| {
            if !s.peer.as_ref().is_some_and(|p| Arc::ptr_eq(p, &self.peer)) {
                return false;
            }
            s.select(None, false);
            true
        });
    }

    pub(in crate::adapters::roon) async fn retire(self) {
        self.revoke();
        let _drained = self.peer.publisher.acquire().await;
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.revoke();
    }
}

impl Pairing {
    pub(super) fn initialize(
        &self,
        pin: Option<NativeConfig>,
        enabled: bool,
        server: bool,
        ingress: &crate::bus::runtime::ProjectionIngress,
    ) -> Option<()> {
        self.0
            .set(Setup {
                pin,
                server,
                history: server.then(|| history::Control::new(ingress.clone())),
                selection: watch::channel(Selection {
                    enabled,
                    id: Uuid::nil(),
                    peer: None,
                    lease: None,
                })
                .0,
            })
            .ok()
    }

    pub(super) fn history(&self) -> Option<&history::Control> {
        self.0.get()?.history.as_ref()
    }

    pub(crate) async fn select_history(&self, profile: Option<&str>) {
        if let Some(history) = self.history() {
            history.select(profile).await;
        }
    }

    pub(super) fn subscribe(&self) -> Option<watch::Receiver<Selection>> {
        Some(self.0.get()?.selection.subscribe())
    }

    fn server(&self) -> Option<&watch::Sender<Selection>> {
        let setup = self.0.get()?;
        setup.server.then_some(&setup.selection)
    }

    pub(in crate::adapters::roon) fn pending(
        &self,
        core: &roon_api::Core,
        shutdown: &CancellationToken,
    ) -> Option<Registration> {
        self.server()?;
        self.registration(core, shutdown, None)
    }

    pub(in crate::adapters::roon) fn registered(
        &self,
        core: &roon_api::Core,
        shutdown: &CancellationToken,
        token: &str,
    ) -> Option<Registration> {
        self.registration(core, shutdown, Some(token.to_owned()))
    }

    fn registration(
        &self,
        core: &roon_api::Core,
        shutdown: &CancellationToken,
        token: Option<String>,
    ) -> Option<Registration> {
        let setup = self.0.get()?;
        let config = match &setup.pin {
            Some(pin) if pin.core_id == core.id() => Some(pin.clone()),
            Some(_) => None,
            None => Uuid::parse_str(core.id()).ok().and_then(|id| {
                NativeConfig::new(
                    core.id().into(),
                    (core.peer_ip(), 9332).into(),
                    id.to_bytes_le(),
                )
                .ok()
            }),
        };
        let peer = Arc::new(Peer {
            name: core.display_name.clone(),
            config,
            paired: token.is_some(),
            shutdown: shutdown.clone(),
            publisher: Semaphore::new(1),
        });
        // Never infer approval from discovery or the saved token. A registered
        // peer waits for the matching live pairing event before it can start.
        if !peer.paired || peer.config.is_none() {
            setup
                .selection
                .send_modify(|s| s.select(Some(peer.clone()), false));
        }
        Some(Registration {
            selection: setup.selection.clone(),
            peer,
            token,
        })
    }

    pub(crate) async fn allow(&self, enabled: bool) {
        let Some(selection) = self.server() else {
            return;
        };
        let mut drain = None;
        selection.send_if_modified(|s| {
            if s.enabled == enabled {
                return false;
            }
            s.enabled = enabled;
            drain = s.lease.as_ref().map(|l| l.peer.clone());
            s.select(s.peer.clone(), s.peer.as_ref().is_some_and(|p| p.paired));
            true
        });
        if let Some(peer) = drain {
            let _drained = peer.publisher.acquire().await;
        }
    }

    pub(crate) async fn change(&self, action: &str, session_id: &str) -> Result<()> {
        let selection = self.server().context("Direct Roon is unavailable.")?;
        let mut drain = None;
        let mut result = Ok(());
        selection.send_if_modified(|s| {
            result = (|| {
                ensure!(s.enabled, "Allow direct Roon in Settings first.");
                let peer = s
                    .peer
                    .as_ref()
                    .filter(|p| p.config.is_some() && !p.shutdown.is_cancelled())
                    .context("No eligible Roon Server.")?;
                ensure!(
                    s.id.to_string() == session_id,
                    "The Roon session changed. Check status again."
                );
                match (action, peer.paired, s.lease.is_some()) {
                    ("use_while_waiting", false, false) | ("start", true, false) => (),
                    ("stop", _, true) => drain = Some(peer.clone()),
                    _ => bail!("This action is not available for the current Roon session."),
                }
                s.select(Some(peer.clone()), action != "stop");
                Ok(())
            })();
            result.is_ok()
        });
        if let Some(peer) = drain {
            let _drained = peer.publisher.acquire().await;
        }
        result
    }

    pub(crate) fn status(
        &self,
        observation: Option<Observation>,
    ) -> Option<crate::app::api::RoonDirectStatus> {
        use crate::app::api::RoonDirectStatus;
        let selection = self.server()?.borrow();
        let mut status = RoonDirectStatus {
            state: if selection.enabled {
                "waiting"
            } else {
                "disabled"
            }
            .into(),
            server: None,
            session_id: None,
            temporary: false,
            writes_enabled: false,
        };
        if let Some(peer) = selection
            .peer
            .as_ref()
            .filter(|p| selection.enabled && !p.shutdown.is_cancelled())
        {
            status.server = Some(peer.name.clone());
            let Some(config) = &peer.config else {
                status.state = "unsupported".into();
                return Some(status);
            };
            status.session_id = Some(selection.id.to_string());
            status.state = if selection.lease.is_none() {
                if peer.paired {
                    "stopped"
                } else {
                    "available"
                }
            } else {
                status.temporary = !peer.paired;
                match observation {
                    Some(Observation::Ready {
                        core_id,
                        temporary,
                        writes_enabled,
                        ..
                    }) if config.core_id == core_id && temporary == status.temporary => {
                        status.writes_enabled = writes_enabled;
                        "ready"
                    }
                    Some(Observation::Unavailable { core_id }) if config.core_id == core_id => {
                        "unavailable"
                    }
                    _ => "connecting",
                }
            }
            .into();
        }
        Some(status)
    }
}
