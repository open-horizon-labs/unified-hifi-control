//! The extension's transport endpoint deals in zone commands with asynchronous
//! confirmation. A native request can instead address a profile or a library and
//! return private data. Give it its own bounded lane on the same request router;
//! never put the response in the command ledger or the public event stream.
use super::{lock, CommandDeadlines, CommandGateway};
use crate::adapters::roon::{
    native::{Request, Response},
    supplemental::RoonSupplementalObservation,
};
use crate::aggregator::ZoneAggregator;
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use tokio::{
    sync::{mpsc, oneshot},
    time::{timeout_at, Instant},
};
use tokio_util::sync::CancellationToken;

pub(super) struct Route {
    epoch: u64,
    sender: mpsc::Sender<NativeRoonWork>,
}

pub(crate) struct NativeRoonWork {
    pub(crate) request: Request,
    pub(crate) deadlines: CommandDeadlines,
    write_grant: Option<CancellationToken>,
    reply: oneshot::Sender<Result<Response>>,
}

impl NativeRoonWork {
    pub(crate) fn cancelled(&self) -> bool {
        self.reply.is_closed()
    }

    pub(crate) fn write_authorized(&self) -> bool {
        !self.request.is_write()
            || self
                .write_grant
                .as_ref()
                .is_some_and(|grant| !grant.is_cancelled())
    }

    pub(crate) async fn write_revoked(&self) {
        match &self.write_grant {
            Some(grant) => grant.cancelled().await,
            None => std::future::pending().await,
        }
    }

    pub(crate) fn project(
        self,
        result: Result<Value>,
        revoked: CancellationToken,
    ) -> Arc<NativeRoonProjection> {
        Arc::new(NativeRoonProjection {
            pending: Mutex::new(Some(Completion {
                reply: self.reply,
                result,
                revoked,
            })),
        })
    }
}

struct Completion {
    reply: oneshot::Sender<Result<Response>>,
    result: Result<Value>,
    revoked: CancellationToken,
}

/// Private one-use payload. Only the aggregator releases the response, after
/// accepting this session's ordered projection. Cloning an update does not copy
/// its data or let a late duplicate deliver a second reply.
pub struct NativeRoonProjection {
    pending: Mutex<Option<Completion>>,
}
impl std::fmt::Debug for NativeRoonProjection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NativeRoonProjection")
    }
}
impl PartialEq for NativeRoonProjection {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}
impl NativeRoonProjection {
    pub(crate) fn commit(&self, epoch: u64, revision: u64) {
        if let Some(c) = lock(&self.pending).take() {
            if c.revoked.is_cancelled() {
                return;
            }
            let response = c.result.map(|data| Response {
                epoch,
                revision,
                data,
            });
            if c.reply.send(response).is_err() {
                tracing::trace!(revision, "Roon request watcher dropped");
            }
        }
    }
}

impl CommandGateway {
    pub(crate) fn register_roon_native(
        &self,
        epoch: u64,
    ) -> Result<mpsc::Receiver<NativeRoonWork>> {
        let mut route = lock(&self.roon_native);
        if route.as_ref().is_some_and(|r| !r.sender.is_closed()) {
            anyhow::bail!("native Roon session already registered");
        }
        let (sender, receiver) = mpsc::channel(16);
        *route = Some(Route { epoch, sender });
        Ok(receiver)
    }

    /// The sole native ingress. Pin admission to the epoch currently visible in
    /// the aggregator. Never carry work across reconnection or replay a write.
    pub async fn request_roon_native(
        &self,
        aggregate: &ZoneAggregator,
        request: Request,
        deadlines: CommandDeadlines,
    ) -> Result<Response> {
        self.request_roon_at_epoch(aggregate, request, deadlines, None)
            .await
    }

    pub(crate) async fn request_roon_at_epoch(
        &self,
        aggregate: &ZoneAggregator,
        request: Request,
        deadlines: CommandDeadlines,
        expected: Option<u64>,
    ) -> Result<Response> {
        ensure!(
            Instant::now() < deadlines.dispatch_by && deadlines.dispatch_by <= deadlines.confirm_by,
            "invalid or expired Roon request deadline"
        );
        let is_write = request.is_write();
        let write_grant = if is_write {
            aggregate.roon_native_write_grant()
        } else {
            None
        };
        let Some(RoonSupplementalObservation::Ready { epoch, .. }) =
            aggregate.roon_supplemental().await
        else {
            anyhow::bail!("native Roon session is not ready")
        };
        ensure!(
            expected.is_none_or(|e| e == epoch),
            "native Roon session changed"
        );
        ensure!(
            !is_write
                || write_grant
                    .as_ref()
                    .is_some_and(|grant| !grant.is_cancelled()),
            "native Roon writes are disabled by the owner"
        );
        let sender = lock(&self.roon_native)
            .as_ref()
            .filter(|r| r.epoch == epoch)
            .map(|r| r.sender.clone())
            .context("native Roon session changed")?;
        let permit = timeout_at(deadlines.dispatch_by, sender.reserve())
            .await
            .context("Roon admission timed out")?
            .context("native Roon session stopped")?;
        ensure!(
            !write_grant
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled),
            "native Roon write authorization was revoked"
        );
        let (reply, rx) = oneshot::channel();
        let () = permit.send(NativeRoonWork {
            request,
            deadlines,
            write_grant,
            reply,
        });
        timeout_at(deadlines.confirm_by, rx)
            .await
            .context("native Roon deadline elapsed; outcome unknown")?
            .context("native Roon session ended; outcome unknown")?
    }
}
