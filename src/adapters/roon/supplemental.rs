//! Supplemental playlist inventory uses the existing extension's authorized connection. The
//! worker cannot discover, register, issue commands, or turn a Core address into authority.

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use roon_api::{browse::ListHint, Parsed};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::*;

const ROOT_LIMIT: usize = 64;
const PLAYLIST_LIMIT: usize = 32;
const SEND_TIMEOUT: Duration = Duration::from_millis(250);
const INSTANCE: &str = "supplemental";
pub(crate) const PROJECTION_KEY: &str = "roon:supplemental";

/// Private projection; none (stopped/disabled) and unavailable are not empty observations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoonSupplementalObservation {
    AwaitingPairedCore,
    ReadingPlaylists {
        core_id: String,
    },
    PlaylistsUnavailable {
        core_id: String,
    },
    /// The first page of the Core's Playlists collection. `total_rows` is the Core's raw
    /// count, not an inferred playlist count. Labels preserve order; keys are never retained.
    SavedPlaylists {
        core_id: String,
        total_rows: usize,
        rows: Vec<String>,
    },
}

#[derive(Default)]
pub(super) struct Pairing {
    current: OnceLock<watch::Sender<Option<Arc<PairedCore>>>>,
    epoch: AtomicU64,
}

struct PairedCore {
    id: String,
    browse: Option<Browse>,
    revoked: CancellationToken,
    pending: Mutex<Option<PendingReply>>,
}

struct PendingReply {
    session: String,
    sender: oneshot::Sender<(usize, Parsed)>,
}

/// Lives only as long as the extension event loop owns this registration.
pub(super) struct Registration {
    sender: watch::Sender<Option<Arc<PairedCore>>>,
    core: Arc<PairedCore>,
}

impl Registration {
    /// Route only the worker's unique Browse session. Ordinary extension calls retain their
    /// existing reply path. The SDK's raw request ID is checked again by the initiating read.
    pub(super) async fn route_reply(&self, raw: &Value, message: Parsed) -> Option<Parsed> {
        let session = match &message {
            Parsed::BrowseResult(_, session) | Parsed::LoadResult(_, session) => session.as_deref(),
            Parsed::Error(
                RoonApiError::BrowseInvalidItemKey((_, session))
                | RoonApiError::BrowseInvalidLevels((_, session))
                | RoonApiError::BrowseUnexpectedError((_, session))
                | RoonApiError::BrowseZoneNotFound((_, session)),
            ) => session.as_deref(),
            _ => None,
        };
        if let (Some(session), Some(id)) = (session, moo_request_id(raw)) {
            if session.starts_with("supplemental_") {
                let reply = {
                    let mut pending = self.core.pending.lock().await;
                    if pending
                        .as_ref()
                        .is_some_and(|pending| pending.session == session)
                    {
                        pending.take()
                    } else {
                        None
                    }
                };
                if let Some(reply) = reply {
                    let _ = reply.sender.send((id, message));
                    return None;
                }
            }
        }
        Some(message)
    }

    pub(super) fn still_paired(&self, state: &roon_api::RoonState) -> bool {
        state.paired_core_id.as_ref() == Some(&self.core.id)
            && state.tokens.contains_key(&self.core.id)
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.core.revoked.cancel();
        self.sender.send_if_modified(|current| {
            if current
                .as_ref()
                .is_some_and(|core| Arc::ptr_eq(core, &self.core))
            {
                *current = None;
                true
            } else {
                false
            }
        });
    }
}

impl Pairing {
    pub(super) fn enabled(&self) -> bool {
        self.current.get().is_some()
    }

    pub(super) fn registered(
        &self,
        shutdown: &CancellationToken,
        id: &str,
        token: &str,
        message: Option<&(Value, Parsed)>,
        browse: Option<Browse>,
    ) -> Option<Registration> {
        let sender = self.current.get()?;
        let (_, Parsed::RoonState(state)) = message? else {
            return None;
        };
        // The SDK hides the id on Core itself. Match the sole discovered connection's
        // reported id against the successful registration's selected id and live token.
        if state.paired_core_id.as_deref() != Some(id)
            || token.is_empty()
            || state.tokens.get(id).map(String::as_str) != Some(token)
        {
            return None;
        }
        let core = Arc::new(PairedCore {
            id: id.to_owned(),
            browse,
            revoked: shutdown.child_token(),
            pending: Mutex::new(None),
        });
        if let Some(previous) = sender.send_replace(Some(core.clone())) {
            previous.revoked.cancel();
        }
        Some(Registration {
            sender: sender.clone(),
            core,
        })
    }
}

pub(super) struct Worker {
    bridge: Arc<RoonRuntimeBridge>,
    pin: String,
    lifecycle: Semaphore,
    run: Mutex<Option<(CancellationToken, JoinHandle<()>)>>,
}

impl Worker {
    pub(super) fn build(
        adapter: &RoonAdapter,
        pin: String,
    ) -> Option<Arc<dyn crate::adapters::Startable>> {
        let bridge = adapter.runtime_bridge.as_ref()?.clone();
        bridge
            .supplemental
            .current
            .set(watch::channel(None).0)
            .ok()?;
        Some(Arc::new(Self {
            bridge,
            pin,
            lifecycle: Semaphore::new(1),
            run: Mutex::new(None),
        }))
    }

    async fn start_internal(&self) -> Result<()> {
        let _lifecycle = self.lifecycle.acquire().await?;
        let mut run = self.run.lock().await;
        if run.is_some() {
            return Ok(());
        }
        let mut current = self
            .bridge
            .supplemental
            .current
            .get()
            .context("Roon supplemental pairing channel was not initialized")?
            .subscribe();
        let shutdown = CancellationToken::new();
        let cancel = shutdown.clone();
        let bridge = self.bridge.clone();
        let pin = self.pin.clone();
        let task = tokio::spawn(async move {
            while !cancel.is_cancelled() {
                let epoch = next_epoch(&bridge);
                let paired = current
                    .borrow_and_update()
                    .clone()
                    .filter(|core| core.id == pin && !core.revoked.is_cancelled());
                if let Some(core) = paired {
                    if !publish(
                        &bridge,
                        epoch,
                        1,
                        Some(RoonSupplementalObservation::ReadingPlaylists {
                            core_id: core.id.clone(),
                        }),
                    )
                    .await
                    {
                        break;
                    }
                    let observed = read_playlists(&core, &cancel).await.unwrap_or_else(|| {
                        RoonSupplementalObservation::PlaylistsUnavailable {
                            core_id: core.id.clone(),
                        }
                    });
                    if cancel.is_cancelled() || core.revoked.is_cancelled() {
                        continue;
                    }
                    if !publish(&bridge, epoch, 2, Some(observed)).await {
                        break;
                    }
                    // A pairing change tears down this epoch even if a new Core connects
                    // before the worker wakes. Watch carries only the latest registration.
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = core.revoked.cancelled() => {},
                        _ = current.changed() => {},
                    }
                } else {
                    if !publish(
                        &bridge,
                        epoch,
                        1,
                        Some(RoonSupplementalObservation::AwaitingPairedCore),
                    )
                    .await
                    {
                        break;
                    }
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = current.changed() => {},
                    }
                }
            }
            // Join on stop, so a restart never races an earlier publisher. A fresh epoch fences
            // even a delayed snapshot carrying a larger sequence from the previous Core.
            publish(&bridge, next_epoch(&bridge), 1, None).await;
        });
        *run = Some((shutdown, task));
        Ok(())
    }

    async fn stop_internal(&self) {
        // Serialize replacement across the join, but take the handle out of the data lock
        // before waiting for the task or its final ordered projection acknowledgement.
        let Ok(_lifecycle) = self.lifecycle.acquire().await else {
            return;
        };
        let run = self.run.lock().await.take();
        if let Some((cancel, task)) = run {
            cancel.cancel();
            if let Err(error) = task.await {
                tracing::warn!(%error, "Roon supplemental worker did not stop cleanly");
            }
        }
    }
}

crate::impl_startable!(Worker, "roon-supplemental");

fn next_epoch(bridge: &RoonRuntimeBridge) -> u64 {
    bridge.supplemental.epoch.fetch_add(1, Ordering::Relaxed) + 1
}

async fn publish(
    bridge: &RoonRuntimeBridge,
    epoch: u64,
    sequence: u64,
    observation: Option<RoonSupplementalObservation>,
) -> bool {
    bridge
        .ingress
        .submit(ProjectionUpdate {
            source: ProjectionSource {
                adapter: "roon".into(),
                instance: Some(INSTANCE.into()),
                epoch,
            },
            sequence,
            kind: ProjectionKind::Snapshot,
            caused_by: None,
            entries: vec![ProjectionEntry {
                key: PROJECTION_KEY.into(),
                payload: ProjectionPayload::RoonSupplemental(observation),
            }],
        })
        .await
        .is_ok()
}

async fn read_playlists(
    core: &PairedCore,
    stop: &CancellationToken,
) -> Option<RoonSupplementalObservation> {
    let browse = core.browse.as_ref()?;
    let session = format!("supplemental_{}", uuid::Uuid::new_v4());
    let open = |key: Option<String>, level| {
        let opts = BrowseOpts {
            multi_session_key: Some(session.clone()),
            pop_all: key.is_none(),
            item_key: key,
            ..Default::default()
        };
        let session = &session;
        async move {
            let Parsed::BrowseResult(result, _) =
                request(core, stop, session, browse.browse(&opts)).await?
            else {
                return None;
            };
            let list = result.list?;
            (result.action == BrowseAction::List
                && result.is_error != Some(true)
                && list.level == level
                && list.hint != Some(ListHint::ActionList))
            .then_some(list)
        }
    };
    let load = |level, limit| {
        let opts = LoadOpts {
            multi_session_key: Some(session.clone()),
            level: Some(level),
            count: Some(limit),
            ..Default::default()
        };
        let session = &session;
        async move {
            let Parsed::LoadResult(page, _) =
                request(core, stop, session, browse.load(&opts)).await?
            else {
                return None;
            };
            (page.offset == 0
                && page.list.level == level
                && page.list.hint != Some(ListHint::ActionList)
                && page.items.len() == page.list.count.min(limit))
            .then_some(page)
        }
    };
    let root = open(None, 0).await?;
    let page = load(0, ROOT_LIMIT).await?;
    if root.title != page.list.title {
        return None;
    }
    let mut candidates = page.items.into_iter().filter(|item| {
        item.title.eq_ignore_ascii_case("Playlists")
            && item.hint == Some(ItemHint::List)
            && item.input_prompt.is_none()
    });
    // Never invoke an action row, even when it has the exact expected label.
    let key = candidates.next()?.item_key?;
    if candidates.next().is_some() {
        return None;
    }
    let collection = open(Some(key), 1).await?;
    if !collection.title.eq_ignore_ascii_case("Playlists") {
        return None;
    }
    let page = load(1, PLAYLIST_LIMIT).await?;
    if collection.title != page.list.title {
        return None;
    }
    Some(RoonSupplementalObservation::SavedPlaylists {
        core_id: core.id.clone(),
        total_rows: page.list.count,
        rows: page
            .items
            .into_iter()
            .filter(|item| !matches!(item.hint, Some(ItemHint::Action | ItemHint::Header)))
            .map(|item| item.title)
            .collect(),
    })
}

/// Arm the session before dispatch, without holding either the extension state lock or the
/// reply slot across I/O. This worker performs only one request at a time per registration.
async fn request(
    core: &PairedCore,
    stop: &CancellationToken,
    session: &str,
    send: impl Future<Output = Option<usize>>,
) -> Option<Parsed> {
    let deadline = tokio::time::Instant::now() + BROWSE_TIMEOUT;
    let (sender, response) = oneshot::channel();
    *core.pending.lock().await = Some(PendingReply {
        session: session.to_owned(),
        sender,
    });
    let result = tokio::select! {
        biased;
        _ = stop.cancelled() => None,
        _ = core.revoked.cancelled() => None,
        result = async {
            let sent = tokio::time::timeout(SEND_TIMEOUT, send).await.ok()??;
            let (received, parsed) = timeout_at(deadline, response).await.ok()?.ok()?;
            (sent == received).then_some(parsed)
        } => result,
    };
    core.pending.lock().await.take();
    result
}
