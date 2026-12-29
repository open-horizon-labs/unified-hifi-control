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
        Arc,
    },
    time::Duration,
};
use tokio::{
    sync::{Mutex, Semaphore},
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
        temporary: bool,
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

mod connection;
pub(crate) use connection::Pairing;
pub(super) use connection::Registration;

pub(super) struct Worker {
    bridge: Arc<RoonRuntimeBridge>,
    lifecycle: Semaphore,
    run: Mutex<Option<(CancellationToken, JoinHandle<()>)>>,
}
impl Worker {
    pub(super) fn build(
        adapter: &RoonAdapter,
        pin: Option<NativeConfig>,
        enabled: bool,
        server: bool,
    ) -> Option<Arc<dyn crate::adapters::Startable>> {
        let bridge = adapter.runtime_bridge.as_ref()?.clone();
        bridge
            .commands
            .roon_connection
            .initialize(pin, enabled, server, &bridge.ingress)?;
        Some(Arc::new(Self {
            bridge,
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
            .commands
            .roon_connection
            .subscribe()
            .context("native Roon pairing was not initialized")?;
        let bridge = self.bridge.clone();
        let shutdown = CancellationToken::new();
        let stop = shutdown.clone();
        let task = tokio::spawn(async move {
            while !stop.is_cancelled() {
                let lease = changes.borrow_and_update().active();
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
                lease.run(&bridge, &stop).await;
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
    Temporary { library: bool },
}

impl Access {
    fn permits(self, request: &super::native::Request) -> bool {
        if !request.is_write() {
            return true;
        }
        match self {
            Self::Paired => true,
            Self::Temporary { library } => library || request.is_session_playback(),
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
        if let Some(rooms) = source.rooms.as_mut() {
            rooms.retire(bridge).await;
        } else if let Some(history) = bridge.commands.roon_connection.history() {
            history.disconnect().await;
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
    rooms: Option<Rooms>,
}
impl<'a> Publisher<'a> {
    fn new(bridge: &'a RoonRuntimeBridge) -> Self {
        Self {
            bridge,
            epoch: NEXT_EPOCH.fetch_add(1, Ordering::Relaxed),
            sequence: 0,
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
        let temporary = self.rooms.is_some();
        let mut requests = self
            .bridge
            .commands
            .register_roon_native(self.epoch, temporary.then(|| lease.clone()))?;
        if let Some(rooms) = self.rooms.as_mut() {
            rooms.update(self.bridge, &mut session).await?;
        }
        self.status(Some(RoonSupplementalObservation::Ready {
            core_id: config.core_id.clone(),
            epoch: self.epoch,
            temporary,
            // Discovery further restricts this ceiling by the owner's live policy.
            writes_enabled: !matches!(access, Access::Temporary { library: false }),
        }))
        .await?;
        let control = self
            .bridge
            .commands
            .roon_connection
            .history()
            .filter(|_| !temporary);
        let history = async {
            if let Some(control) = control {
                control.run(config.address, config.broker_id).await;
            }
            std::future::pending::<()>().await
        };
        tokio::pin!(history);
        loop {
            let mut work = tokio::select! {
                _ = &mut history => unreachable!(),
                result=session.idle()=>{
                    result?;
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
            session.queue_dispatch = work.queue_dispatch.take();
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
            session.queue_dispatch = None;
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

/// Publish only changed rooms and withdraw exactly this session's projection
/// before the approved extension takes ownership.
#[derive(Default)]
struct Rooms {
    previous: std::collections::HashMap<String, super::BusZone>,
}

impl Rooms {
    async fn update(&mut self, bridge: &RoonRuntimeBridge, session: &mut Session) -> Result<()> {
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
            // Cancellation can arrive between submission and acknowledgement.
            self.previous.insert(id, zone.clone());
            zone.last_updated = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
            bridge.publish_zone(zone).await?;
        }
        for id in missing {
            bridge
                .publish_removed(super::PrefixedZoneId::roon(id.clone()))
                .await?;
            self.previous.remove(&id);
        }
        Ok(())
    }

    async fn retire(&mut self, bridge: &RoonRuntimeBridge) {
        for (id, _) in self.previous.drain() {
            if let Err(error) = bridge
                .publish_removed(super::PrefixedZoneId::roon(id))
                .await
            {
                tracing::warn!(%error, "failed to retire direct Roon room");
            }
        }
    }
}
