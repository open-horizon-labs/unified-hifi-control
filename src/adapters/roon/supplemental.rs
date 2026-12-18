//! Coordinator-owned native Roon worker. Registration with the extension is a
//! revocable lease, not an alternative command path. The extension never shares
//! Browse keys, sockets or its provider endpoint with the native adapter.
use super::{history, native::Session, RoonAdapter, RoonRuntimeBridge};
use crate::bus::runtime::{
    ProjectionCommit, ProjectionEntry, ProjectionKind, ProjectionPayload, ProjectionSource,
    ProjectionUpdate,
};
use anyhow::{bail, ensure, Context, Result};
use std::{
    net::{IpAddr, SocketAddr},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, OnceLock,
    },
    time::Duration,
};
use tokio::{
    sync::{watch, Mutex, Semaphore},
    task::JoinHandle,
    time::{timeout, timeout_at, Instant},
};
use tokio_util::sync::CancellationToken;

pub(crate) const PROJECTION_KEY: &str = "roon:supplemental";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
static NEXT_EPOCH: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoonSupplementalObservation {
    AwaitingPairedCore,
    Connecting {
        core_id: String,
    },
    Unavailable {
        core_id: String,
    },
    Ready {
        core_id: String,
        epoch: u64,
        writes_enabled: bool,
    },
}

/// Only owner configuration determines where to connect. Clients may not
/// supply addresses, pairing tokens, or arbitrary native method names.
#[derive(Clone)]
pub struct NativeConfig {
    pub(super) core_id: String,
    address: SocketAddr,
    pub(super) broker_id: [u8; 16],
}
impl NativeConfig {
    pub fn new(core_id: String, address: SocketAddr, broker_id: [u8; 16]) -> Result<Self> {
        let local = match address.ip() {
            IpAddr::V4(ip) => ip.is_private() || ip.is_loopback(),
            IpAddr::V6(ip) => ip.is_unique_local() || ip.is_loopback(),
        };
        ensure!(
            local && address.port() != 0,
            "native Roon needs a LAN or loopback address"
        );
        ensure!(
            !core_id.trim().is_empty() && core_id != "undefined" && broker_id != [0; 16],
            "invalid native Roon identity"
        );
        if let Ok(id) = uuid::Uuid::parse_str(&core_id) {
            ensure!(
                broker_id == id.to_bytes_le() || broker_id == *id.as_bytes(),
                "broker ID does not match the pinned Roon Core"
            );
        }
        Ok(Self {
            core_id,
            address,
            broker_id,
        })
    }

    /// Supplying a Core ID opts in. Default broker order is the .NET Guid
    /// layout. No discovery, connection attempts or writes on the default path.
    pub fn from_owner() -> Result<Option<Self>> {
        let Ok(pin) = std::env::var("UHC_ROON_NATIVE_CORE_ID") else {
            return Ok(None);
        };
        let pin = pin.trim().to_owned();
        let host = std::env::var("UHC_ROON_NATIVE_HOST")
            .context("missing UHC_ROON_NATIVE_HOST")?
            .parse::<IpAddr>()?;
        let broker_id = match std::env::var("UHC_ROON_NATIVE_BROKER_ID") {
            Ok(value) => {
                let mut bytes = [0; 16];
                hex::decode_to_slice(value, &mut bytes)
                    .context("invalid UHC_ROON_NATIVE_BROKER_ID")?;
                bytes
            }
            Err(_) => uuid::Uuid::parse_str(&pin)
                .context("non-UUID Core requires UHC_ROON_NATIVE_BROKER_ID")?
                .to_bytes_le(),
        };
        Self::new(pin, SocketAddr::new(host, 9332), broker_id).map(Some)
    }
}

type Lease = Arc<CancellationToken>;
#[derive(Default)]
pub(super) struct Pairing {
    channel: OnceLock<(String, watch::Sender<Option<Lease>>)>,
}

pub(super) struct Registration {
    sender: watch::Sender<Option<Lease>>,
    pin: String,
    token: String,
    shutdown: CancellationToken,
    active: Option<Lease>,
}
impl Pairing {
    pub(super) fn registered(
        &self,
        shutdown: &CancellationToken,
        token: &str,
    ) -> Option<Registration> {
        let (pin, sender) = self.channel.get()?;
        Some(Registration {
            sender: sender.clone(),
            pin: pin.clone(),
            token: token.to_owned(),
            shutdown: shutdown.clone(),
            active: None,
        })
    }
}
impl Registration {
    pub(super) fn pairing(&mut self, state: &roon_api::RoonState) {
        if !history::paired(&self.pin, &self.token, state) {
            self.revoke();
        } else if self.active.is_none() {
            let lease = Arc::new(self.shutdown.child_token());
            self.active = Some(lease.clone());
            if let Some(previous) = self.sender.send_replace(Some(lease)) {
                previous.cancel();
            }
        }
    }
    fn revoke(&mut self) {
        if let Some(active) = self.active.take() {
            active.cancel();
            self.sender.send_if_modified(|value| {
                if value.as_ref().is_some_and(|v| Arc::ptr_eq(v, &active)) {
                    *value = None;
                    true
                } else {
                    false
                }
            });
        }
    }
}
impl Drop for Registration {
    fn drop(&mut self) {
        self.revoke();
    }
}

pub(super) struct Worker {
    bridge: Arc<RoonRuntimeBridge>,
    config: NativeConfig,
    lifecycle: Semaphore,
    run: Mutex<Option<(CancellationToken, JoinHandle<()>)>>,
}
impl Worker {
    pub(super) fn build(
        adapter: &RoonAdapter,
        config: NativeConfig,
    ) -> Option<Arc<dyn crate::adapters::Startable>> {
        let bridge = adapter.runtime_bridge.as_ref()?.clone();
        bridge
            .supplemental
            .channel
            .set((config.core_id.clone(), watch::channel(None).0))
            .ok()?;
        Some(Arc::new(Self {
            bridge,
            config,
            lifecycle: Semaphore::new(1),
            run: Mutex::new(None),
        }))
    }
    async fn start_internal(&self) -> Result<()> {
        let _permit = self.lifecycle.acquire().await?;
        if self.run.lock().await.is_some() {
            return Ok(());
        }
        let mut changes = self
            .bridge
            .supplemental
            .channel
            .get()
            .context("native Roon pairing was not initialized")?
            .1
            .subscribe();
        let bridge = self.bridge.clone();
        let config = self.config.clone();
        let shutdown = CancellationToken::new();
        let stop = shutdown.clone();
        let task = tokio::spawn(async move {
            while !stop.is_cancelled() {
                let lease = changes
                    .borrow_and_update()
                    .clone()
                    .filter(|l| !l.is_cancelled());
                let Some(lease) = lease else {
                    let mut source = Publisher::new(&bridge);
                    if source
                        .status(Some(RoonSupplementalObservation::AwaitingPairedCore))
                        .await
                        .is_err()
                    {
                        break;
                    }
                    tokio::select! { _=stop.cancelled()=>break, _=changes.changed()=>{} }
                    continue;
                };
                supervise(&bridge, &config, &lease, &stop, Access::Paired).await;
            }
            if Publisher::new(&bridge).status(None).await.is_err() {
                tracing::debug!("native Roon projection stopped before retirement");
            }
        });
        *self.run.lock().await = Some((shutdown, task));
        Ok(())
    }
    async fn stop_internal(&self) {
        let Ok(_permit) = self.lifecycle.acquire().await else {
            return;
        };
        let run = self.run.lock().await.take();
        if let Some((cancel, task)) = run {
            cancel.cancel();
            if let Err(error) = task.await {
                tracing::warn!(%error,"native Roon worker failed to stop cleanly");
            }
        }
    }
}
crate::impl_startable!(Worker, "roon-supplemental");

#[derive(Clone, Copy)]
enum Access {
    Paired,
    #[cfg(feature = "standalone")]
    Temporary {
        library: bool,
    },
}

impl Access {
    fn permits(self, request: &super::native::Request) -> bool {
        if !request.is_write() {
            return true;
        }
        match self {
            Self::Paired => true,
            #[cfg(feature = "standalone")]
            Self::Temporary { library } => {
                use super::native::{playback::Action, Request};
                library
                    || matches!(
                        request,
                        Request::Playback(
                            Action::Control { .. }
                                | Action::ControlOutput { .. }
                                | Action::Play { .. }
                                | Action::EditQueue { .. }
                        )
                    )
            }
        }
    }
}

/// A temporary DJ lease and a paired extension share the same socket owner,
/// retry policy, epoch checks and one-shot command lane. They never overlap.
#[cfg(feature = "standalone")]
pub(super) async fn serve_direct(
    bridge: &RoonRuntimeBridge,
    config: &NativeConfig,
    lease: &CancellationToken,
    library: bool,
) {
    supervise(bridge, config, lease, lease, Access::Temporary { library }).await;
    let waiting = library.then_some(RoonSupplementalObservation::AwaitingPairedCore);
    if let Err(error) = Publisher::new(bridge).status(waiting).await {
        tracing::debug!(%error, "direct Roon projection already retired");
    }
}

async fn supervise(
    bridge: &RoonRuntimeBridge,
    config: &NativeConfig,
    lease: &CancellationToken,
    stop: &CancellationToken,
    access: Access,
) {
    let mut delay = Duration::from_secs(2);
    loop {
        let mut source = Publisher::new(bridge);
        #[cfg(feature = "standalone")]
        if matches!(access, Access::Temporary { .. }) {
            source.rooms = Some(Default::default());
        }
        let started = Instant::now();
        let attempt = tokio::select! {
            biased;
            _ = stop.cancelled() => None,
            _ = lease.cancelled() => None,
            result = source.serve(config, lease, access) => Some(result),
        };
        #[cfg(feature = "standalone")]
        if let Some(rooms) = source.rooms.as_mut() {
            rooms.retire(bridge).await;
        }
        let Some(result) = attempt else { break };
        if let Err(error) = result {
            tracing::warn!(%error, "native Roon session unavailable");
        }
        if source
            .status(Some(RoonSupplementalObservation::Unavailable {
                core_id: config.core_id.clone(),
            }))
            .await
            .is_err()
        {
            break;
        }
        if started.elapsed() > Duration::from_secs(60) {
            delay = Duration::from_secs(2);
        }
        tokio::select! {
            _ = stop.cancelled() => break,
            _ = lease.cancelled() => break,
            _ = tokio::time::sleep(delay) => delay = (delay * 2).min(Duration::from_secs(60)),
        }
    }
}

struct Publisher<'a> {
    bridge: &'a RoonRuntimeBridge,
    epoch: u64,
    sequence: u64,
    #[cfg(feature = "standalone")]
    rooms: Option<super::direct::Rooms>,
}
impl<'a> Publisher<'a> {
    fn new(bridge: &'a RoonRuntimeBridge) -> Self {
        Self {
            bridge,
            epoch: NEXT_EPOCH.fetch_add(1, Ordering::Relaxed),
            sequence: 0,
            #[cfg(feature = "standalone")]
            rooms: None,
        }
    }
    async fn status(&mut self, status: Option<RoonSupplementalObservation>) -> Result<()> {
        self.publish(ProjectionPayload::RoonSupplemental(status))
            .await
    }
    async fn publish(&mut self, payload: ProjectionPayload) -> Result<()> {
        self.sequence += 1;
        let commit = self
            .bridge
            .ingress
            .submit(ProjectionUpdate {
                source: ProjectionSource {
                    adapter: "roon".into(),
                    instance: Some("supplemental".into()),
                    epoch: self.epoch,
                },
                sequence: self.sequence,
                kind: ProjectionKind::Snapshot,
                caused_by: None,
                entries: vec![ProjectionEntry {
                    key: PROJECTION_KEY.into(),
                    payload,
                }],
            })
            .await
            .map_err(|_| anyhow::anyhow!("native Roon projection ingress closed"))?;
        ensure!(
            matches!(commit, ProjectionCommit::Committed { .. }),
            "native Roon projection superseded"
        );
        Ok(())
    }

    async fn serve(
        &mut self,
        config: &NativeConfig,
        lease: &CancellationToken,
        access: Access,
    ) -> Result<()> {
        self.status(Some(RoonSupplementalObservation::Connecting {
            core_id: config.core_id.clone(),
        }))
        .await?;
        let mut session = timeout(
            CONNECT_TIMEOUT,
            Session::connect(config.address, config.broker_id, self.epoch),
        )
        .await
        .context("native Roon connection timed out")??;
        let mut requests = self.bridge.commands.register_roon_native(self.epoch)?;
        #[cfg(feature = "standalone")]
        if let Some(rooms) = self.rooms.as_mut() {
            rooms.update(self.bridge, &mut session).await?;
        }
        self.status(Some(RoonSupplementalObservation::Ready {
            core_id: config.core_id.clone(),
            epoch: self.epoch,
            // Discovery overlays the owner's live policy; the session reports connectivity only.
            writes_enabled: false,
        }))
        .await?;
        loop {
            let work = tokio::select! {
                result=session.idle()=>{
                    result?;
                    #[cfg(feature = "standalone")]
                    if let Some(rooms) = self.rooms.as_mut() {
                        // Coalesce graph fragments, not a poll of the server.
                        session.settle(40).await?;
                        rooms.update(self.bridge, &mut session).await?;
                    }
                    continue;
                }
                work=requests.recv()=>work.context("native Roon request router closed")?,
            };
            if work.cancelled() {
                continue;
            }
            let result = if Instant::now() >= work.deadlines.dispatch_by {
                Err(anyhow::anyhow!(
                    "native Roon request expired before dispatch"
                ))
            } else if !work.write_authorized() || !access.permits(&work.request) {
                Err(anyhow::anyhow!(
                    "native Roon write authorization was revoked"
                ))
            } else {
                // Revocation also stops an in-progress operation that has more work to do.
                // A partially written frame or unanswered call makes the session unsafe to reuse.
                tokio::select! {
                    biased;
                    _ = work.write_revoked() => bail!("native Roon write revoked during dispatch; outcome unknown"),
                    result = timeout_at(work.deadlines.confirm_by, work.request.execute(&mut session)) => {
                        match result {
                            Ok(result) => result,
                            Err(_) => bail!("native request timed out; outcome unknown"),
                        }
                    }
                }
            };
            #[cfg(feature = "standalone")]
            if let Some(rooms) = self.rooms.as_mut() {
                rooms.update(self.bridge, &mut session).await?;
            }
            self.publish(ProjectionPayload::RoonNativeReply(
                work.project(result, lease.clone()),
            ))
            .await?;
            ensure!(!session.broken, "native Roon session interrupted");
        }
    }
}
