//! Read-only history belongs to one selected profile on a live, paired lease.
//! Only the aggregator retains the resulting snapshot.
use super::native::Session;
use crate::bus::runtime::{
    ProjectionCommit, ProjectionEntry, ProjectionIngress, ProjectionKind, ProjectionPayload,
    ProjectionSource, ProjectionUpdate,
};
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio::sync::watch;

pub const HISTORY_KEY: &str = "roon:history";
pub const MAX_HISTORY_PLAYS: usize = 10_000;
pub(crate) const HISTORY_DAYS: u64 = 28;
const READ_TIMEOUT: Duration = Duration::from_secs(120);
const REFRESH: Duration = Duration::from_secs(15 * 60);

/// Roon supplies neither a zone nor a preference signal for a history play.
#[derive(Clone, Debug, PartialEq)]
pub struct RoonHistoryPlay {
    pub started_at: u64,
    pub artist: String,
    pub title: String,
    pub album: Option<String>,
    pub completion_pct: Option<f64>,
    pub track_id: Option<String>,
    pub genres: Vec<String>,
}

// Match the live registration token as well as the Core ID. A stale
// paired_core_id alone can refer to another registration.
pub(super) fn paired(pin: &str, token: &str, state: &roon_api::RoonState) -> bool {
    !token.is_empty()
        && state.paired_core_id.as_deref() == Some(pin)
        && state.tokens.get(pin).is_some_and(|value| value == token)
        && !state
            .tokens
            .iter()
            .any(|(id, value)| id != pin && value == token)
}

#[derive(Clone, Default)]
struct Choice {
    epoch: u64,
    profile: Option<Arc<str>>,
}

pub(super) struct Control {
    ingress: ProjectionIngress,
    choice: watch::Sender<Choice>,
}

impl Control {
    pub(super) fn new(ingress: ProjectionIngress) -> Self {
        Self {
            ingress,
            choice: watch::channel(Choice::default()).0,
        }
    }

    pub(super) async fn select(&self, profile: Option<&str>) {
        self.change(|choice| {
            if choice.profile.as_deref() == profile {
                return false;
            }
            choice.profile = profile.map(Arc::from);
            true
        })
        .await;
    }

    pub(super) async fn disconnect(&self) {
        self.change(|choice| choice.profile.is_some()).await;
    }

    // Advancing the epoch and replacing consent are one operation. A previous
    // read already in ingress cannot restore a revoked snapshot, even on A→B→A.
    async fn change(&self, edit: impl FnOnce(&mut Choice) -> bool) {
        let mut epoch = 0;
        if self.choice.send_if_modified(|choice| {
            if !edit(choice) {
                return false;
            }
            choice.epoch += 1;
            epoch = choice.epoch;
            true
        }) {
            self.publish(epoch, 1, None).await;
        }
    }

    async fn publish(
        &self,
        epoch: u64,
        sequence: u64,
        plays: Option<Vec<RoonHistoryPlay>>,
    ) -> bool {
        let update = ProjectionUpdate {
            source: ProjectionSource {
                adapter: "roon".into(),
                instance: Some("history".into()),
                epoch,
            },
            sequence,
            kind: ProjectionKind::Snapshot,
            caused_by: None,
            entries: vec![ProjectionEntry {
                key: HISTORY_KEY.into(),
                payload: ProjectionPayload::RoonHistory(plays.map(Arc::new)),
            }],
        };
        matches!(
            self.ingress.submit(update).await,
            Ok(ProjectionCommit::Committed { .. })
        )
    }

    pub(super) async fn run(&self, address: SocketAddr, broker: [u8; 16]) {
        let mut changes = self.choice.subscribe();
        loop {
            let Choice { epoch, profile } = changes.borrow_and_update().clone();
            let Some(profile) = profile else {
                if changes.changed().await.is_err() {
                    return;
                }
                continue;
            };
            tokio::select! {
                biased;
                _ = changes.changed() => (),
                _ = self.refresh(address, broker, epoch, &profile) => {
                    // If a newer epoch won admission, keep watching its selection.
                    if !changes.has_changed().unwrap_or(false) { return; }
                }
            }
        }
    }

    async fn refresh(&self, address: SocketAddr, broker: [u8; 16], epoch: u64, profile: &str) {
        let mut sequence = 1;
        loop {
            // Never hold up the interactive command socket or mix its graph
            // with a history query. Cancelling this future closes the reader.
            let read = async {
                let mut session = Session::connect(address, broker, epoch).await?;
                let now = chrono::Utc::now().timestamp().max(0) as u64;
                session
                    .read_history(profile, now.saturating_sub(HISTORY_DAYS * 86_400))
                    .await
            };
            let rows = match tokio::time::timeout(READ_TIMEOUT, read).await {
                Ok(Ok(rows)) => Some(rows),
                _ => {
                    tracing::warn!(
                        "Roon history unavailable; check the paired server and selected profile"
                    );
                    None
                }
            };
            sequence += 1;
            if !self.publish(epoch, sequence, rows).await {
                return;
            }
            tokio::time::sleep(REFRESH).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_persisted_pair_or_ambiguous_token_is_not_live_authorization() {
        let mut state = roon_api::RoonState {
            paired_core_id: Some("owner-core".to_owned()),
            tokens: [("owner-core".into(), "registered".into())].into(),
        };
        assert!(!paired("owner-core", "foreign", &state));
        assert!(!paired("other-core", "registered", &state));
        state
            .tokens
            .insert("other-core".into(), "registered".into());
        assert!(!paired("owner-core", "registered", &state));
        state.tokens.clear();
        assert!(!paired("owner-core", "registered", &state));
    }
}
