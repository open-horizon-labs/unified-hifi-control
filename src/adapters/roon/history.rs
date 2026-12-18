//! Owner-opted, read-only Core history. The extension alone owns discovery,
//! registration and transport. Only the aggregator retains a usable snapshot.

use std::net::IpAddr;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::bus::runtime::{
    ProjectionCommit, ProjectionEntry, ProjectionIngress, ProjectionKind, ProjectionPayload,
    ProjectionSource, ProjectionUpdate,
};

pub const HISTORY_KEY: &str = "roon:history";
pub const MAX_HISTORY_PLAYS: usize = 10_000;
const MAX_EXPORT_BYTES: usize = 8 * 1024 * 1024;
const MAX_LINE_BYTES: usize = 16 * 1024;
const EXPORT_TIMEOUT: Duration = Duration::from_secs(120);
const REFRESH: Duration = Duration::from_secs(15 * 60);

/// An upstream HistoryEvent carries neither a zone nor any preference signal.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoonHistoryPlay {
    #[serde(rename = "playedAt", deserialize_with = "played_at")]
    pub started_at: u64,
    pub artist: String,
    pub title: String,
    pub album: Option<String>,
    pub completion_pct: Option<f64>,
    #[serde(rename = "roonTrackId")]
    pub track_id: Option<String>,
    #[serde(default)]
    pub genres: Vec<String>,
}

fn played_at<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
    chrono::DateTime::<chrono::Utc>::deserialize(d)?
        .timestamp()
        .try_into()
        .map_err(serde::de::Error::custom)
}

// Based on roon-internal-api/examples/play-history.ts at arthursoares/
// roon-api-reverse-engineering@8311e7068ed2a5e2fe0ac71b3dd0b3b32b3c6ef9.
// Use the owner's local build directly, not npx. Unlike the example, never
// pick the first profile on a shared Core. A count frames the JSON lines so
// partial or silent output cannot masquerade as a successful empty history.
const EXPORT_JS: &str = r#"
const { RoonClient } = require('./dist/proto/client');
const { exportPlayHistory } = require('./dist/history-export');
async function read() {
    const profileSooid = Buffer.from(process.env.ROON_PROFILE_ID, 'hex');
    const roon = new RoonClient({
        host: process.env.ROON_HOST,
        serverBrokerId: Buffer.from(process.env.ROON_SERVER_BROKER_ID, 'hex'),
        profileSooid,
    });
    try {
        await roon.connect();
        const present = roon.graph.findByType('Profile').some(profile =>
            Object.entries(profile.fields).some(([key, id]) =>
                key.endsWith('::ProfileId') && Buffer.isBuffer(id) && id.equals(profileSooid)));
        if (!present) throw new Error('missing profile');
        const { total, events } = await exportPlayHistory(roon, { limit: Number(process.argv[1]) });
        if (total && !events.length) throw new Error('no resolved rows');
        console.log(events.length);
        for (const event of events) console.log(JSON.stringify(event));
    } finally {
        roon.close();
    }
}
read().catch(() => { process.exitCode = 1; });
"#;

fn owner_export(get: impl Fn(&str) -> Option<String>) -> Option<(String, Command)> {
    if get("UHC_ROON_HISTORY_ENABLED")? != "1" {
        return None;
    }
    let core_id = get("UHC_ROON_HISTORY_CORE_ID")?;
    let host = get("UHC_ROON_HISTORY_HOST")?.parse::<IpAddr>().ok()?;
    let broker = get("UHC_ROON_HISTORY_BROKER_ID")?;
    let profile = get("UHC_ROON_HISTORY_PROFILE_ID")?;
    let node = PathBuf::from(get("UHC_ROON_HISTORY_NODE")?);
    let api = PathBuf::from(get("UHC_ROON_HISTORY_API_DIR")?);
    let local = match host {
        IpAddr::V4(ip) => ip.is_private() || ip.is_loopback(),
        IpAddr::V6(ip) => ip.is_unique_local() || ip.is_loopback(),
    };
    if !local
        || core_id.trim().is_empty()
        || core_id == "undefined"
        || !node.is_absolute()
        || !api.is_absolute()
        || broker.len() != 32
        || !broker.bytes().all(|b| b.is_ascii_hexdigit())
        || !(2..=256).contains(&profile.len())
        || !profile.len().is_multiple_of(2)
        || !profile.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }

    let mut command = Command::new(node);
    command
        .current_dir(api)
        .env_clear()
        .env("ROON_HOST", host.to_string())
        .env("ROON_SERVER_BROKER_ID", broker)
        .env("ROON_PROFILE_ID", profile)
        .args([
            "--max-old-space-size=512",
            "--input-type=commonjs",
            "--eval",
            EXPORT_JS,
        ])
        .arg(MAX_HISTORY_PLAYS.to_string());
    Some((core_id, command))
}

async fn read_export(stream: impl AsyncRead + Unpin) -> Option<Vec<RoonHistoryPlay>> {
    // Cap the read itself, not just the decoded objects. Keep one line at a
    // time so a large import doesn't also retain a second copy of its JSON.
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    let mut remaining = MAX_EXPORT_BYTES;
    let mut rows = Vec::new();
    let mut count = None;
    loop {
        line.clear();
        let size = (&mut reader)
            .take((MAX_LINE_BYTES + 1) as u64)
            .read_until(b'\n', &mut line)
            .await
            .ok()?;
        if size == 0 {
            return (count == Some(rows.len())).then_some(rows);
        }
        remaining = remaining.checked_sub(size)?;
        if size > MAX_LINE_BYTES || !line.ends_with(b"\n") {
            return None;
        }
        let Some(expected) = count else {
            let n = serde_json::from_slice::<usize>(&line).ok()?;
            if n > MAX_HISTORY_PLAYS {
                return None;
            }
            count = Some(n);
            rows.reserve_exact(n);
            continue;
        };
        if rows.len() == expected {
            return None;
        }
        let row: RoonHistoryPlay = serde_json::from_slice(&line).ok()?;
        if row.title.trim().is_empty()
            || row
                .completion_pct
                .is_some_and(|p| !(0.0..=100.0).contains(&p))
        {
            return None;
        }
        rows.push(row);
        tokio::task::consume_budget().await;
    }
}

async fn export(command: &mut Command, timeout: Duration) -> Option<Vec<RoonHistoryPlay>> {
    tokio::time::timeout(timeout, async {
        // Killing on drop covers lost pairing and task cancellation as well as
        // a timed-out read. Never inherit stdin or forward upstream diagnostics.
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .ok()?;
        let rows = read_export(child.stdout.take()?).await?;
        child.wait().await.ok()?.success().then_some(rows)
    })
    .await
    .ok()?
}

// Core.id is private in our roon-api revision. Its Registered event supplies
// the live token and the matching Parsed::RoonState contains the token indexed
// by Core id. A stale paired_core_id alone can refer to another registration.
pub(super) fn paired(pin: &str, token: &str, state: &roon_api::RoonState) -> bool {
    !token.is_empty()
        && state.paired_core_id.as_deref() == Some(pin)
        && state.tokens.get(pin).is_some_and(|value| value == token)
        && !state
            .tokens
            .iter()
            .any(|(id, value)| id != pin && value == token)
}

/// Owned exclusively by the extension's event task. A channel close also
/// revokes the session if the supervisor aborts that task instead of joining it.
pub(super) struct Coordinator {
    pin: String,
    registration: Option<String>,
    active: watch::Sender<Option<u64>>,
}

impl Coordinator {
    pub(super) fn from_owner(
        ingress: ProjectionIngress,
        shutdown: CancellationToken,
    ) -> Option<Self> {
        let (pin, command) = owner_export(|key| std::env::var(key).ok())?;
        Some(Self::start(pin, command, ingress, shutdown))
    }

    fn start(
        pin: String,
        command: Command,
        ingress: ProjectionIngress,
        shutdown: CancellationToken,
    ) -> Self {
        let (active, sessions) = watch::channel(None);
        tokio::spawn(run(sessions, command, ingress, shutdown));
        Self {
            pin,
            registration: None,
            active,
        }
    }

    pub(super) fn registered(&mut self, token: String) {
        self.active.send_replace(None);
        self.registration = Some(token);
    }

    pub(super) fn pairing(&self, state: &roon_api::RoonState) {
        static NEXT_EPOCH: AtomicU64 = AtomicU64::new(1);
        let authorized = self
            .registration
            .as_deref()
            .is_some_and(|token| paired(&self.pin, token, state));
        self.active.send_if_modified(|epoch| {
            if authorized == epoch.is_some() {
                return false;
            }
            *epoch = authorized.then(|| NEXT_EPOCH.fetch_add(1, Ordering::Relaxed));
            true
        });
    }
}

struct Publisher<'a> {
    ingress: &'a ProjectionIngress,
    epoch: u64,
    sequence: u64,
}

impl Publisher<'_> {
    async fn publish(&mut self, plays: Option<Vec<RoonHistoryPlay>>) -> bool {
        self.sequence += 1;
        let update = ProjectionUpdate {
            source: ProjectionSource {
                adapter: "roon".into(),
                instance: Some("history".into()),
                epoch: self.epoch,
            },
            sequence: self.sequence,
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

    async fn hydrate(&mut self, command: &mut Command) {
        // Fence the previous epoch before the first potentially slow read.
        if !self.publish(None).await {
            return;
        }
        loop {
            let plays = export(command, EXPORT_TIMEOUT).await;
            if plays.is_none() {
                tracing::warn!("Roon history unavailable; check local exporter and Core settings");
            }
            if !self.publish(plays).await {
                return;
            }
            tokio::time::sleep(REFRESH).await;
        }
    }
}

async fn run(
    mut sessions: watch::Receiver<Option<u64>>,
    mut command: Command,
    ingress: ProjectionIngress,
    shutdown: CancellationToken,
) {
    loop {
        let epoch = *sessions.borrow_and_update();
        let Some(epoch) = epoch else {
            tokio::select! {
                _ = shutdown.cancelled() => return,
                changed = sessions.changed() => if changed.is_err() { return; },
            }
            continue;
        };
        let mut publisher = Publisher {
            ingress: &ingress,
            epoch,
            sequence: 0,
        };
        // Cancellation first: coalesced unpair/re-pair changes still terminate
        // the old export, even when the new registration has the same Core id.
        let stop = tokio::select! {
            biased;
            _ = shutdown.cancelled() => true,
            changed = sessions.changed() => changed.is_err(),
            () = publisher.hydrate(&mut command) => return, // stale epoch or closed ingress
        };
        if !publisher.publish(None).await || stop {
            return;
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    // The exporter emits the resolved count, then the upstream HistoryEvent JSON lines.
    const FIXTURE: &str = concat!(
        "2\n",
        r#"{"playedAt":"2025-01-01T00:00:01.999Z","artist":"A","title":"Repeat","album":"B","completionPct":72.3,"roonTrackId":"12345678901234567890"}"#,
        "\n",
        r#"{"playedAt":"2025-01-01T00:00:00Z","artist":"A","title":"Repeat"}"#,
        "\n"
    );

    #[tokio::test]
    async fn provider_plays_preserve_repeats_unknowns_and_fractional_completion() {
        let plays = read_export(FIXTURE.as_bytes()).await.unwrap();
        assert_eq!(plays.len(), 2);
        assert_eq!(
            plays[0],
            RoonHistoryPlay {
                started_at: 1_735_689_601,
                artist: "A".into(),
                title: "Repeat".into(),
                album: Some("B".into()),
                completion_pct: Some(72.3),
                track_id: Some("12345678901234567890".into()),
                genres: vec![],
            }
        );
        assert_eq!(plays[1].started_at, 1_735_689_600);
        assert_eq!(plays[1].completion_pct, None);
        assert_eq!(plays[1].track_id, None);
        assert_eq!(plays[1].album, None);
        assert!(read_export(&b"0\n"[..]).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn partial_malformed_or_over_budget_exports_are_not_valid_snapshots() {
        for output in [
            String::new(),
            "10001\n".to_string(),
            FIXTURE.replacen('2', "1", 1),
            FIXTURE.replacen('2', "3", 1),
            FIXTURE.replace("72.3", "100.1"),
            FIXTURE.replace("2025-01-01", "1960-01-01"),
            FIXTURE.replace("Repeat", &"x".repeat(MAX_LINE_BYTES)),
            format!("{FIXTURE}trailing diagnostics\n"),
            "x".repeat(MAX_EXPORT_BYTES + 1),
        ] {
            assert!(read_export(output.as_bytes()).await.is_none());
        }
    }

    #[test]
    fn owner_must_explicitly_pin_the_core_private_host_broker_and_profile() {
        let settings = |key: &str| {
            Some(
                match key {
                    "UHC_ROON_HISTORY_ENABLED" => "1",
                    "UHC_ROON_HISTORY_CORE_ID" => "owner-core",
                    "UHC_ROON_HISTORY_HOST" => "192.168.1.10",
                    "UHC_ROON_HISTORY_BROKER_ID" => "00112233445566778899aabbccddeeff",
                    "UHC_ROON_HISTORY_PROFILE_ID" => "3f0100112233445566778899aabbccddeeff",
                    "UHC_ROON_HISTORY_NODE" => "/opt/node",
                    "UHC_ROON_HISTORY_API_DIR" => "/opt/roon-internal-api",
                    _ => return None,
                }
                .to_owned(),
            )
        };
        #[cfg(unix)]
        assert!(owner_export(settings).is_some());
        for (key, invalid) in [
            ("UHC_ROON_HISTORY_ENABLED", "0"),
            ("UHC_ROON_HISTORY_CORE_ID", ""),
            ("UHC_ROON_HISTORY_HOST", "example.org"),
            ("UHC_ROON_HISTORY_HOST", "8.8.8.8"),
            ("UHC_ROON_HISTORY_BROKER_ID", "00"),
            ("UHC_ROON_HISTORY_PROFILE_ID", "000"),
            ("UHC_ROON_HISTORY_PROFILE_ID", "GG"),
            ("UHC_ROON_HISTORY_NODE", "node"),
            ("UHC_ROON_HISTORY_API_DIR", "relative"),
        ] {
            assert!(owner_export(|name| if key == name {
                Some(invalid.to_owned())
            } else {
                settings(name)
            })
            .is_none());
        }
    }

    fn paired_state() -> roon_api::RoonState {
        roon_api::RoonState {
            paired_core_id: Some("owner-core".to_owned()),
            tokens: [("owner-core".into(), "registered".into())].into(),
        }
    }

    #[test]
    fn a_persisted_pair_or_ambiguous_token_is_not_live_authorization() {
        let mut state = paired_state();
        assert!(!paired("owner-core", "foreign", &state));
        assert!(!paired("other-core", "registered", &state));
        state
            .tokens
            .insert("other-core".into(), "registered".into());
        assert!(!paired("owner-core", "registered", &state));
        state.tokens.clear();
        assert!(!paired("owner-core", "registered", &state));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn real_ingress_revokes_on_unpair_reconnect_and_event_owner_drop() {
        use crate::bus::runtime::{build_runtime, ProjectionCommitter};
        use tokio::sync::mpsc;

        struct Capture(mpsc::Sender<ProjectionUpdate>);
        #[async_trait::async_trait]
        impl ProjectionCommitter for Capture {
            async fn commit_projection(&self, update: ProjectionUpdate) -> ProjectionCommit {
                let revision = update.sequence;
                self.0.send(update).await.unwrap();
                ProjectionCommit::Committed { revision }
            }
        }
        async fn next(rx: &mut mpsc::Receiver<ProjectionUpdate>) -> ProjectionUpdate {
            tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .expect("history publication timed out")
                .unwrap()
        }
        let (tx, mut rx) = mpsc::channel(1);
        let parts = build_runtime(Arc::new(Capture(tx)), 1, 1);
        let actor = tokio::spawn(parts.projection_actor.run());
        let mut fixture = Command::new("printf");
        fixture.arg("%s").arg(FIXTURE);
        let mut owner = Coordinator::start(
            "owner-core".into(),
            fixture,
            parts.projection_ingress.clone(),
            CancellationToken::new(),
        );
        let mut state = paired_state();
        owner.registered("registered".into());
        owner.pairing(&state);
        let fence = next(&mut rx).await;
        assert_eq!(
            fence.entries[0].payload,
            ProjectionPayload::RoonHistory(None)
        );
        let plays = next(&mut rx).await;
        assert_eq!(plays.source.identity(), "roon/history");
        assert_eq!(plays.source.epoch, fence.source.epoch);
        assert!(plays.sequence > fence.sequence);
        assert_eq!(plays.entries[0].key, HISTORY_KEY);
        assert!(matches!(&plays.entries[0].payload,
            ProjectionPayload::RoonHistory(Some(rows)) if rows[0].title == "Repeat"));
        state.paired_core_id = None;
        owner.pairing(&state);
        let revoke = next(&mut rx).await;
        assert_eq!(
            revoke.entries[0].payload,
            ProjectionPayload::RoonHistory(None)
        );
        assert_eq!(revoke.source, plays.source);
        assert!(revoke.sequence > plays.sequence);
        owner.registered("registered".into());
        owner.pairing(&paired_state());
        let renewed = next(&mut rx).await;
        assert!(renewed.source.epoch > revoke.source.epoch);
        let refreshed = next(&mut rx).await;
        assert_eq!(refreshed.entries, plays.entries);
        drop(owner);
        let final_update = next(&mut rx).await;
        assert_eq!(final_update.source, refreshed.source);
        assert_eq!(
            final_update.entries[0].payload,
            ProjectionPayload::RoonHistory(None)
        );

        // Explicit disable must revoke without waiting for a pending Core read.
        let shutdown = CancellationToken::new();
        let mut hung = Command::new("sleep");
        hung.arg("30");
        let mut pending = Coordinator::start(
            "owner-core".into(),
            hung,
            parts.projection_ingress,
            shutdown.clone(),
        );
        pending.registered("registered".into());
        pending.pairing(&paired_state());
        let started = next(&mut rx).await;
        assert!(started.source.epoch > refreshed.source.epoch);
        shutdown.cancel();
        let disabled = next(&mut rx).await;
        assert_eq!(disabled.source, started.source);
        assert!(disabled.sequence > started.sequence);
        assert_eq!(
            disabled.entries[0].payload,
            ProjectionPayload::RoonHistory(None)
        );
        tokio::time::timeout(Duration::from_secs(2), actor)
            .await
            .expect("disabled worker retained ingress")
            .unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stopping_a_pending_read_revokes_without_waiting_for_the_export_timeout() {
        use crate::bus::runtime::{build_runtime, ProjectionCommitter};
        use tokio::sync::mpsc;

        struct Revocations(mpsc::Sender<u64>);
        #[async_trait::async_trait]
        impl ProjectionCommitter for Revocations {
            async fn commit_projection(&self, update: ProjectionUpdate) -> ProjectionCommit {
                assert_eq!(
                    update.entries[0].payload,
                    ProjectionPayload::RoonHistory(None)
                );
                self.0.send(update.sequence).await.unwrap();
                ProjectionCommit::Committed {
                    revision: update.sequence,
                }
            }
        }
        let (tx, mut rx) = mpsc::channel(1);
        let parts = build_runtime(Arc::new(Revocations(tx)), 1, 1);
        let actor = tokio::spawn(parts.projection_actor.run());
        let shutdown = CancellationToken::new();
        let mut hung = Command::new("sleep");
        hung.arg("30");
        let mut owner = Coordinator::start(
            "owner-core".into(),
            hung,
            parts.projection_ingress,
            shutdown.clone(),
        );
        owner.registered("registered".into());
        owner.pairing(&paired_state());
        tokio::time::timeout(Duration::from_secs(2), async {
            assert_eq!(rx.recv().await, Some(1));
            shutdown.cancel();
            assert_eq!(rx.recv().await, Some(2));
            actor.await.unwrap();
        })
        .await
        .expect("shutdown must revoke while the registration still exists");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failed_or_hung_exporter_does_not_claim_an_empty_history() {
        assert!(export(&mut Command::new("false"), EXPORT_TIMEOUT)
            .await
            .is_none());
        let mut hung = Command::new("sleep");
        hung.arg("30");
        assert!(export(&mut hung, Duration::from_millis(10)).await.is_none());
    }
}
