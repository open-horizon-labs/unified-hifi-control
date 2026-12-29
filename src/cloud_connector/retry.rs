//! Persisted outage recovery. All live scheduling uses a monotonic clock;
//! wall time is only a restart bridge and is clamped when it moves backwards.
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

pub(super) const MAX_DELAY_MS: u64 = 930_000;
const HEALTHY_FOR: Duration = Duration::from_secs(15 * 60);
const PAIRING_WINDOW_MS: u64 = 15 * 60 * 1000;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Admission {
    Attempt,
    Wait(Duration),
    Quarantined,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedRetry {
    last_ms: u64,
    next_ms: u64,
    step: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    revoked_installation: Option<String>,
}

pub(super) struct RetryPolicy {
    epoch: PathBuf,
    saved: SavedRetry,
}

pub(super) fn validate(epoch: &Path) -> std::io::Result<()> {
    read(epoch).map(|_| ())
}
fn read(epoch: &Path) -> std::io::Result<SavedRetry> {
    let Some(text) = super::safety::read_regular(&epoch.with_extension("retry"))? else {
        return Ok(SavedRetry::default());
    };
    let state: SavedRetry = serde_json::from_str(&text).map_err(std::io::Error::other)?;
    if state.step > 3
        || state.next_ms < state.last_ms
        || state.next_ms - state.last_ms > MAX_DELAY_MS
    {
        return Err(std::io::Error::other("invalid reconnect schedule"));
    }
    Ok(state)
}

impl RetryPolicy {
    pub(super) fn load(epoch: &Path, now: u64) -> std::io::Result<Self> {
        let mut policy = Self {
            epoch: epoch.to_owned(),
            saved: read(epoch)?,
        };
        if now < policy.saved.last_ms {
            let delay = policy.saved.next_ms - policy.saved.last_ms;
            policy.saved.last_ms = now;
            policy.saved.next_ms = now.saturating_add(delay);
            policy.save()?;
        }
        Ok(policy)
    }
    /// A confirmed replacement may restart the short retry sequence once per
    /// device per 15 minutes. Persist the gate first: a crash can lose the
    /// opportunity, but neither a restart nor another reset can refill it.
    /// Keep the gate separate so older packages can still read the retry file.
    pub(super) fn begin_pairing(
        epoch: &Path,
        installation_id: &str,
        now: u64,
    ) -> std::io::Result<()> {
        if super::safety::pause_reason(epoch).is_some() {
            return Ok(());
        }
        let mut policy = Self::load(epoch, now)?;
        if policy.was_revoked(installation_id) {
            return Ok(());
        }
        let gate = epoch.with_extension("pairing-retry");
        if let Some(text) = super::safety::read_regular(&gate)? {
            let (last, previous): (u64, String) =
                serde_json::from_str(&text).map_err(std::io::Error::other)?;
            if previous == installation_id || now.saturating_sub(last) < PAIRING_WINDOW_MS {
                return Ok(());
            }
        }
        save_json(&gate, &(now, installation_id))?;
        // reserve() still charges every attempt and enforces quarantine.
        policy.saved.step = 0;
        policy.saved.last_ms = now;
        policy.saved.next_ms = now;
        policy.save()
    }

    /// Revocation is terminal only for the installation that received it.
    /// A new enrollment still observes the device's traffic budget.
    pub(super) fn was_revoked(&self, installation_id: &str) -> bool {
        self.saved.revoked_installation.as_deref() == Some(installation_id)
    }

    pub(super) fn mark_revoked(&mut self, installation_id: &str) -> std::io::Result<()> {
        self.saved.revoked_installation = Some(installation_id.to_owned());
        self.save()
    }

    #[cfg(test)]
    pub(super) fn next_ms(&self) -> u64 {
        self.saved.next_ms
    }
    pub(super) fn reserve(&mut self, now: u64) -> std::io::Result<Admission> {
        match super::safety::pause_reason(&self.epoch) {
            Some("cost_limit") => return Ok(Admission::Quarantined),
            Some(_) => return Err(std::io::Error::other("persisted safety state unavailable")),
            None => {}
        }
        if now < self.saved.next_ms {
            return Ok(Admission::Wait(Duration::from_millis(
                self.saved.next_ms - now,
            )));
        }
        if !super::safety::admit_reconnect(&self.epoch, now)? {
            return Ok(Admission::Wait(super::safety::reconnect_budget_delay(
                &self.epoch,
                now,
            )?));
        }
        // Reserve the NEXT attempt before network I/O. A crash can spend a
        // reservation but cannot reset the sequence or create a retry burst.
        let minimum = match self.saved.step {
            0 => 5_000,
            1 => 30_000,
            _ => 900_000,
        };
        let jitter = rand::random::<u64>() % 30_001;
        self.saved.revoked_installation = None;
        self.saved.step = self.saved.step.saturating_add(1).min(3);
        self.saved.last_ms = now;
        self.saved.next_ms = now.saturating_add(minimum + jitter);
        self.save()?;
        Ok(Admission::Attempt)
    }
    pub(super) fn connected_for(&mut self, elapsed: Duration, now: u64) -> std::io::Result<()> {
        if elapsed >= HEALTHY_FOR {
            match super::safety::pause_reason(&self.epoch) {
                Some("cost_limit") => return Ok(()),
                Some(_) => return Err(std::io::Error::other("persisted safety state unavailable")),
                None => {}
            }
            self.saved.step = 0;
            self.saved.last_ms = now;
            self.saved.next_ms = now;
            self.save()?;
        }
        Ok(())
    }
    fn save(&self) -> std::io::Result<()> {
        save_json(&self.epoch.with_extension("retry"), &self.saved)
    }
}

fn save_json(path: &Path, value: &impl Serialize) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(&serde_json::to_vec(value).map_err(std::io::Error::other)?)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)?;
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::File::open(parent)?.sync_all()?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    fn epoch(dir: &tempfile::TempDir) -> std::path::PathBuf {
        dir.path().join("epoch")
    }

    #[test]
    fn confirmed_pairing_gets_three_attempts_without_refills_on_reset_or_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = epoch(&dir);
        let mut retry = RetryPolicy::load(&path, 0).unwrap();
        for time in [0, 40_000, 110_000] {
            assert_eq!(retry.reserve(time).unwrap(), Admission::Attempt);
        }
        let paired = 120_000;
        RetryPolicy::begin_pairing(&path, "replacement", paired).unwrap();
        let mut now = paired;
        for (min, max) in [(5_000, 35_000), (30_000, 60_000), (900_000, 930_000)] {
            let mut retry = RetryPolicy::load(&path, now).unwrap();
            assert_eq!(retry.reserve(now).unwrap(), Admission::Attempt);
            let next = retry.next_ms();
            assert!((min..=max).contains(&(next - now)));
            RetryPolicy::begin_pairing(&path, "another", now + 1).unwrap();
            let mut restarted = RetryPolicy::load(&path, now + 1).unwrap();
            assert!(matches!(
                restarted.reserve(now + 1).unwrap(),
                Admission::Wait(_)
            ));
            assert_eq!(restarted.next_ms(), next);
            now = next;
        }
        assert_eq!(
            super::super::safety::reconnect_attempt_count(&path),
            Some(6)
        );
        let later = paired + PAIRING_WINDOW_MS;
        RetryPolicy::begin_pairing(&path, "replacement", later).unwrap();
        assert_eq!(RetryPolicy::load(&path, later).unwrap().next_ms(), now);
        RetryPolicy::begin_pairing(&path, "newer", later).unwrap();
        assert_eq!(RetryPolicy::load(&path, later).unwrap().next_ms(), later);
    }

    #[test]
    fn fresh_pairing_respects_quarantine_revocation_and_the_hourly_budget() {
        let dir = tempfile::tempdir().unwrap();
        let path = epoch(&dir);
        let mut retry = RetryPolicy::load(&path, 1).unwrap();
        retry.reserve(1).unwrap();
        retry.mark_revoked("old").unwrap();
        RetryPolicy::begin_pairing(&path, "old", 2).unwrap();
        let unchanged = RetryPolicy::load(&path, 2).unwrap();
        assert!(unchanged.was_revoked("old"));
        assert_eq!(unchanged.next_ms(), retry.next_ms());

        std::fs::write(path.with_extension("attempts"), "[1,32]").unwrap();
        RetryPolicy::begin_pairing(&path, "replacement", 3).unwrap();
        let mut retry = RetryPolicy::load(&path, 3).unwrap();
        assert_eq!(
            retry.reserve(3).unwrap(),
            Admission::Wait(Duration::from_millis(3_599_998))
        );
        super::super::safety::quarantine(&path).unwrap();
        RetryPolicy::begin_pairing(&path, "third", 3_600_001).unwrap();
        let mut retry = RetryPolicy::load(&path, 3_600_001).unwrap();
        assert_eq!(retry.reserve(3_600_001).unwrap(), Admission::Quarantined);
        assert_eq!(
            super::super::safety::reconnect_attempt_count(&path),
            Some(32)
        );
    }

    #[test]
    fn unreadable_pairing_gate_does_not_bypass_or_block_normal_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let path = epoch(&dir);
        let mut retry = RetryPolicy::load(&path, 1).unwrap();
        retry.reserve(1).unwrap();
        let next = retry.next_ms();
        std::fs::write(path.with_extension("pairing-retry"), "broken").unwrap();
        assert!(RetryPolicy::begin_pairing(&path, "new", 2).is_err());
        let mut restarted = RetryPolicy::load(&path, 2).unwrap();
        assert!(matches!(restarted.reserve(2).unwrap(), Admission::Wait(_)));
        assert_eq!(restarted.reserve(next).unwrap(), Admission::Attempt);
    }

    #[test]
    fn day_long_outage_recovers_without_manual_reset_or_hourly_bursts() {
        let dir = tempfile::tempdir().unwrap();
        let path = epoch(&dir);
        let mut retry = RetryPolicy::load(&path, 10_000).unwrap();
        let mut attempts = Vec::new();
        for now in (10_000..=86_410_000).step_by(1000) {
            if retry.reserve(now).unwrap() == Admission::Attempt {
                attempts.push(now);
            }
        }
        assert!(attempts.len() < 103 && attempts.len() > 90, "{attempts:?}");
        for pair in attempts[3..].windows(2) {
            assert!(pair[1] - pair[0] >= 900_000);
        }
        assert_eq!(super::super::safety::pause_reason(&path), None);
        let next = retry.next_ms();
        assert!(next - 86_410_000 <= MAX_DELAY_MS);
        assert_eq!(retry.reserve(next).unwrap(), Admission::Attempt);
    }

    #[test]
    fn restart_and_brief_connections_cannot_refill_fast_retries() {
        let dir = tempfile::tempdir().unwrap();
        let path = epoch(&dir);
        let mut now = 10_000;
        for i in 0..12 {
            let mut retry = RetryPolicy::load(&path, now).unwrap();
            assert_eq!(retry.reserve(now).unwrap(), Admission::Attempt);
            retry.connected_for(Duration::from_secs(1), now).unwrap();
            let next = retry.next_ms();
            if i >= 2 {
                assert!(next - now >= 900_000);
            }
            for _ in 0..10 {
                let mut restarted = RetryPolicy::load(&path, now + 1).unwrap();
                assert!(matches!(
                    restarted.reserve(now + 1).unwrap(),
                    Admission::Wait(_)
                ));
                assert_eq!(restarted.next_ms(), next);
            }
            now = next;
        }
    }

    #[test]
    fn healthy_connection_restores_fast_retry_but_never_refills_hourly_budget() {
        let dir = tempfile::tempdir().unwrap();
        let path = epoch(&dir);
        let mut retry = RetryPolicy::load(&path, 10_000).unwrap();
        let mut now = 10_000;
        for _ in 0..4 {
            assert_eq!(retry.reserve(now).unwrap(), Admission::Attempt);
            now = retry.next_ms();
        }
        retry.connected_for(Duration::from_secs(900), now).unwrap();
        assert_eq!(retry.reserve(now).unwrap(), Admission::Attempt);
        assert!(retry.next_ms() - now < 60_000);
        std::fs::write(path.with_extension("attempts"), format!("[{now},32]")).unwrap();
        let next = retry.next_ms();
        assert!(matches!(retry.reserve(next).unwrap(), Admission::Wait(_)));
        assert_eq!(super::super::safety::pause_reason(&path), None);
        assert_eq!(retry.reserve(now + 3_600_000).unwrap(), Admission::Attempt);
    }

    #[test]
    fn clock_jumps_across_restart_do_not_strand_or_refill_retry_sequence() {
        let dir = tempfile::tempdir().unwrap();
        let path = epoch(&dir);
        let mut now = 10_000_000;
        let mut retry = RetryPolicy::load(&path, now).unwrap();
        for _ in 0..4 {
            retry.reserve(now).unwrap();
            now = retry.next_ms();
        }
        let mut backward = RetryPolicy::load(&path, 1000).unwrap();
        assert!(matches!(
            backward.reserve(1000).unwrap(),
            Admission::Wait(_)
        ));
        assert!(backward.next_ms() <= 1000 + MAX_DELAY_MS);
        now = backward.next_ms();
        assert_eq!(backward.reserve(now).unwrap(), Admission::Attempt);
        let mut forward = RetryPolicy::load(&path, 1_000_000_000).unwrap();
        assert_eq!(forward.reserve(1_000_000_000).unwrap(), Admission::Attempt);
        assert!(forward.next_ms() >= 1_000_900_000);
    }

    #[test]
    fn backward_clock_preserves_exhausted_budget_and_eventually_recovers() {
        let dir = tempfile::tempdir().unwrap();
        let path = epoch(&dir);
        std::fs::write(path.with_extension("attempts"), "[10000000,32]").unwrap();
        let mut retry = RetryPolicy::load(&path, 1000).unwrap();
        assert_eq!(
            retry.reserve(1000).unwrap(),
            Admission::Wait(Duration::from_secs(3600))
        );
        let mut restarted = RetryPolicy::load(&path, 2000).unwrap();
        assert_eq!(
            restarted.reserve(2000).unwrap(),
            Admission::Wait(Duration::from_millis(3_599_000))
        );
        assert_eq!(restarted.reserve(3_601_000).unwrap(), Admission::Attempt);
    }

    #[test]
    fn corruption_after_load_is_not_overwritten_by_success_or_an_attempt() {
        let dir = tempfile::tempdir().unwrap();
        let path = epoch(&dir);
        let mut retry = RetryPolicy::load(&path, 1000).unwrap();
        retry.reserve(1000).unwrap();
        std::fs::write(path.with_extension("retry"), "broken").unwrap();
        assert!(retry
            .connected_for(Duration::from_secs(900), 901_000)
            .is_err());
        assert!(retry.reserve(901_000).is_err());
        assert_eq!(
            std::fs::read_to_string(path.with_extension("retry")).unwrap(),
            "broken"
        );
    }

    #[test]
    fn legacy_quarantine_and_corrupt_state_are_never_released() {
        let dir = tempfile::tempdir().unwrap();
        let path = epoch(&dir);
        super::super::safety::quarantine(&path).unwrap();
        let mut retry = RetryPolicy::load(&path, 10_000).unwrap();
        assert_eq!(retry.reserve(100_000_000).unwrap(), Admission::Quarantined);
        assert!(path.with_extension("quarantine").exists());
        std::fs::write(path.with_extension("retry"), "broken").unwrap();
        assert!(RetryPolicy::load(&path, 10_000).is_err());
        assert!(super::super::safety::resume(&path, 10_000).is_err());
    }
}
