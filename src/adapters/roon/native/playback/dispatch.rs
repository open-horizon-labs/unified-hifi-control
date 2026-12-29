//! A transport write and delivery of its result are separate failure points.
//! Keep the dispatch boundary visible even if the worker or projection is lost.
use super::{super::Request, Action, Method, PlayMode};
use anyhow::{ensure, Result};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

#[derive(Debug, thiserror::Error)]
#[error("Queue change may have applied (writes attempted: {attempts}). Refresh with hifi_queue action=read offset=0; do not repeat the edit.")]
pub(crate) struct QueueOutcomeUnknown {
    attempts: usize,
}

/// Number of mutations started, never the number confirmed. The gateway can
/// expire the request during preflight, so checking and advancing must be atomic.
#[derive(Default)]
pub(crate) struct QueueDispatch(AtomicUsize);

impl QueueDispatch {
    pub(crate) fn for_request(request: &Request) -> Option<Arc<Self>> {
        matches!(
            request,
            Request::Playback(
                Action::EditQueue { .. }
                    | Action::Play {
                        mode: PlayMode::Next | PlayMode::Queue,
                        ..
                    }
            )
        )
        .then(Arc::default)
    }

    pub(in crate::adapters::roon::native) fn mutation(method: Method) -> bool {
        matches!(
            method,
            Method::QueueMoveItems
                | Method::QueueRemoveItems
                | Method::QueuePlayFromHere
                | Method::PlayTrack
                | Method::PlayAlbum
                | Method::PlayPlaylist
        )
    }

    pub(in crate::adapters::roon::native) fn begin(&self) -> Result<()> {
        // MAX is the terminal state. A timeout that won this race must never
        // be followed by a write, including the next member of a batch.
        ensure!(
            self.0
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
                .is_ok(),
            "queue request expired before dispatch"
        );
        Ok(())
    }

    pub(in crate::adapters::roon::native) fn refused(&self) {
        // A definite refusal only clears uncertainty about THIS mutation.
        // Do not reopen an expired request or clear earlier batch members.
        let _ = self
            .0
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                if n == usize::MAX {
                    None
                } else {
                    n.checked_sub(1)
                }
            });
    }

    pub(crate) fn failed(&self, error: anyhow::Error) -> anyhow::Error {
        let attempts = self.0.swap(usize::MAX, Ordering::Relaxed);
        if attempts == 0 {
            error
        } else {
            error.context(QueueOutcomeUnknown { attempts })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadline_winning_preflight_prevents_the_late_send() {
        let dispatch = QueueDispatch::default();
        let err = dispatch.failed(anyhow::anyhow!("deadline"));
        assert!(!err.is::<QueueOutcomeUnknown>());
        assert!(dispatch.begin().is_err());
    }

    #[test]
    fn refusal_cannot_erase_an_earlier_write_or_reopen_a_timed_out_batch() {
        let dispatch = QueueDispatch::default();
        dispatch.begin().unwrap();
        dispatch.begin().unwrap();
        dispatch.refused();
        let err = dispatch.failed(anyhow::anyhow!("worker lost"));
        assert_eq!(
            err.downcast_ref::<QueueOutcomeUnknown>().unwrap().attempts,
            1
        );
        dispatch.refused();
        assert!(dispatch.begin().is_err());
    }
}
