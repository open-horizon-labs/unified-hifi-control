#![cfg(feature = "server")]

#[allow(dead_code)]
#[path = "mock_servers/roon_core.rs"]
mod roon_core;

use std::{sync::Arc, time::Duration};

use roon_core::FakeRoonCore;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};
use unified_hifi_control::{
    adapters::{
        roon::{
            native::{playback, Request},
            supplemental::{NativeConfig, RoonSupplementalObservation},
            RoonAdapter, RoonRuntimeBridge,
        },
        Startable,
    },
    aggregator::ZoneAggregator,
    bus::{
        create_bus,
        runtime::{
            build_runtime, CommandDeadlines, CommandGateway, ProjectionCommit, ProjectionEntry,
            ProjectionIngress, ProjectionKind, ProjectionPayload, ProjectionSource,
            ProjectionUpdate,
        },
    },
    coordinator::AdapterCoordinator,
    knobs::KnobStore,
};

const ZONE: &str = "roon:zone_fake_1";

struct LoopbackExtension {
    adapter: Arc<RoonAdapter>,
    ip: std::net::IpAddr,
    port: String,
    task: tokio::sync::Mutex<Option<JoinHandle<()>>>,
}

#[async_trait::async_trait]
impl Startable for LoopbackExtension {
    fn name(&self) -> &'static str {
        "roon"
    }

    async fn start(&self) -> anyhow::Result<()> {
        let mut active = self.task.lock().await;
        if let Some(previous) = active.take() {
            tokio::time::timeout(Duration::from_secs(1), previous).await??;
        }
        let (adapter, ip, port) = (self.adapter.clone(), self.ip, self.port.clone());
        *active = Some(tokio::spawn(async move {
            let _ = adapter
                .run_event_loop_against_core_for_tests(ip, &port)
                .await;
        }));
        Ok(())
    }

    async fn stop(&self) {
        self.adapter.stop().await;
        if let Some(task) = self.task.lock().await.take() {
            task.abort();
            let _ = task.await;
        }
    }
}

struct Harness {
    aggregate: Arc<ZoneAggregator>,
    coordinator: AdapterCoordinator,
    extension: Arc<dyn Startable>,
    adapter: Arc<RoonAdapter>,
    commands: CommandGateway,
    ingress: ProjectionIngress,
    _state: tempfile::TempDir,
}

impl Harness {
    async fn new(core: &FakeRoonCore, pairing: Option<serde_json::Value>) -> Self {
        let bus = create_bus();
        let aggregate = Arc::new(ZoneAggregator::new(bus.clone()));
        let runtime = build_runtime(aggregate.clone(), 1, 1);
        tokio::spawn(runtime.projection_actor.run());
        let bridge = Arc::new(RoonRuntimeBridge::new(
            runtime.projection_ingress.clone(),
            runtime.commands.clone(),
        ));
        let state = tempfile::tempdir().unwrap();
        let path = state.path().join("roon_state.json");
        if let Some(pairing) = pairing {
            std::fs::write(&path, serde_json::to_vec(&pairing).unwrap()).unwrap();
        }
        let adapter = Arc::new(
            RoonAdapter::new_configured_with_runtime(
                bus.clone(),
                "http://test.invalid".into(),
                KnobStore::new(),
                Some(bridge),
            )
            .with_state_path_for_tests(path),
        );
        let extension = Arc::new(LoopbackExtension {
            adapter: adapter.clone(),
            ip: core.ip(),
            port: core.port(),
            task: Default::default(),
        });
        let coordinator = AdapterCoordinator::new(bus);
        coordinator.register("roon", true).await;
        Self {
            aggregate,
            coordinator,
            extension,
            adapter,
            commands: runtime.commands,
            ingress: runtime.projection_ingress,
            _state: state,
        }
    }
}

async fn eventually(expected: &str, mut condition: impl AsyncFnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while !condition().await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("projection did not reach {expected}"));
}

// Independent remoting peer. Never implemented in terms of the adapter's encoder.
async fn read_number(peer: &mut TcpStream) -> std::io::Result<u32> {
    let mut n = 0;
    loop {
        let b = peer.read_u8().await?;
        n = n << 7 | u32::from(b & 127);
        if b < 128 {
            return Ok(n);
        }
    }
}

async fn read_frame(peer: &mut TcpStream) -> std::io::Result<(u8, u8, Vec<u8>)> {
    let header = peer.read_u8().await?;
    let id = if header & 0xc0 != 0 {
        read_number(peer).await? as u8
    } else {
        0
    };
    let len = read_number(peer).await? as usize;
    assert!(len <= 8192);
    let mut body = vec![0; len];
    peer.read_exact(&mut body).await?;
    Ok((header & 63, id, body))
}

fn define(out: &mut Vec<u8>, id: u8, name: &str, fields: &[(&str, u8)]) {
    let mut body = vec![id, name.len() as u8];
    body.extend_from_slice(name.as_bytes());
    body.push(fields.len() as u8);
    for &(member, kind) in fields {
        body.push(member.len() as u8);
        body.extend_from_slice(member.as_bytes());
        body.push(kind);
    }
    assert!(body.len() < 128);
    out.extend([7, body.len() as u8]);
    out.extend(body);
}

async fn native_peer(mut peer: TcpStream) -> std::io::Result<()> {
    let mut hello = [0; 38];
    peer.read_exact(&mut hello).await?;
    assert_eq!(&hello[..6], b"ROON\x01\x04");
    assert_eq!(&hello[6..22], &[17; 16]);
    peer.write_all(b"ROON\x01\x80").await?;
    peer.read_exact(&mut hello[..6]).await?;
    assert_eq!(&hello[..6], b"ROON\x01\x02");
    peer.write_all(b"ROON\x01\x82").await?;
    peer.write_all(&[5; 16]).await?;
    let (cmd, rid, _) = read_frame(&mut peer).await?;
    assert_eq!(cmd, 7);
    peer.write_all(&[0xc0, rid, 0]).await?;
    loop {
        let (cmd, id, body) = read_frame(&mut peer).await?;
        match cmd {
            1 => peer.write_all(&[0xc0, id, 0]).await?,
            2 => {
                assert_eq!(hex::encode(body), "bcd36e8478a3e111b2725b4a6188709b");
                let mut out = Vec::new();
                define(&mut out, 2, "Library", &[]);
                define(
                    &mut out,
                    3,
                    "Profile",
                    &[
                        ("System.Sooid Profile::ProfileId", 4),
                        ("string Profile::Name", 20),
                        ("string Profile::ScrobblerToken", 20),
                    ],
                );
                define(
                    &mut out,
                    4,
                    "Zone",
                    &[("System.Sooid Zone::ZoneId", 4), ("string Zone::Name", 20)],
                );
                out.extend([3, 3, 2, 2, 0]);
                out.extend_from_slice(
                    b"\x03\x11\x03\x03\x01\x02\x11\x22\x02\x03Sam\x03\x03key\x00",
                );
                out.extend_from_slice(b"\x03\x0c\x04\x04\x01\x01\xaf\x02\x04Desk\x00");
                out.extend([0xc0, id, 2, 0, 2]);
                peer.write_all(&out).await?;
            }
            _ => panic!("unexpected native command: {cmd}"),
        }
    }
}

async fn listen() -> (std::net::SocketAddr, JoinHandle<()>) {
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = socket.local_addr().unwrap();
    let peer = tokio::spawn(async move {
        for _ in 0..2 {
            let (stream, _) = socket.accept().await.unwrap();
            let err = native_peer(stream).await.unwrap_err();
            assert!(matches!(
                err.kind(),
                std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
            ));
        }
    });
    (address, peer)
}

fn deadlines() -> CommandDeadlines {
    let now = tokio::time::Instant::now();
    CommandDeadlines {
        dispatch_by: now + Duration::from_secs(1),
        confirm_by: now + Duration::from_secs(2),
    }
}

fn config(core_id: String, address: std::net::SocketAddr) -> NativeConfig {
    NativeConfig::new(core_id, address, [17; 16]).unwrap()
}

#[tokio::test]
async fn paired_core_context_coexists_and_retires_independently() {
    let core = FakeRoonCore::start().await;
    let (address, peer) = listen().await;
    let h = Harness::new(&core, None).await;
    let worker = h
        .adapter
        .supplemental_worker(config(core.core_id().await, address))
        .unwrap();
    h.coordinator
        .register_companion("roon", worker.clone())
        .await;
    assert!(h.coordinator.start_enabled(&h.extension).await.unwrap());

    let mut previous = None;
    for _ in 0..2 {
        if previous.is_some() {
            h.coordinator
                .start_adapter_and_track(worker.as_ref())
                .await
                .unwrap();
        }
        eventually(
            "paired native session and a single official zone",
            async || {
                h.aggregate.get_zone(ZONE).await.is_some()
                    && matches!(
                        h.aggregate.roon_supplemental().await,
                        Some(RoonSupplementalObservation::Ready { .. })
                    )
            },
        )
        .await;
        let response = h
            .commands
            .request_roon_native(&h.aggregate, Request::Inventory, deadlines())
            .await
            .unwrap();
        assert_eq!(response.data["profiles"][0]["Name"], "Sam");
        assert_eq!(response.data["zones"][0]["Name"], "Desk");
        assert!(!response.data.to_string().contains("ScrobblerToken"));
        assert!(response.revision > 0);
        if let Some(epoch) = previous {
            assert_ne!(response.epoch, epoch);
        }
        previous = Some(response.epoch);
        worker.stop().await;
        assert!(h
            .commands
            .request_roon_native(&h.aggregate, Request::Inventory, deadlines())
            .await
            .is_err());
        assert_eq!(h.aggregate.roon_supplemental().await, None);
        assert_eq!(h.aggregate.zone_count().await, 1);
    }
    tokio::time::timeout(Duration::from_secs(2), peer)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        core.requests_named("com.roonlabs.registry:1/register")
            .await
            .len(),
        1
    );
    assert_eq!(
        core.requests_named("com.roonlabs.transport:2/subscribe_zones")
            .await
            .len(),
        1
    );
    assert!(core.browse_requests().await.is_empty());
    core.assert_no_unhandled_requests().await;
    h.coordinator.stop_one(&h.extension).await;
}

#[tokio::test]
async fn disabled_wrong_pin_and_wrong_pairing_leave_extension_zones_alone() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let core = FakeRoonCore::start().await;
    let h = Harness::new(&core, None).await;
    h.coordinator.start_enabled(&h.extension).await.unwrap();
    eventually("extension zone when worker is disabled", async || {
        h.aggregate.get_zone(ZONE).await.is_some()
    })
    .await;
    assert_eq!(h.aggregate.roon_supplemental().await, None);
    h.coordinator.stop_one(&h.extension).await;
    assert!(core.browse_requests().await.is_empty());

    let pin_core = FakeRoonCore::start().await;
    let h = Harness::new(&pin_core, None).await;
    let wrong_pin = h
        .adapter
        .supplemental_worker(config("not-this-core".into(), address))
        .unwrap();
    h.coordinator.register_companion("roon", wrong_pin).await;
    h.coordinator.start_enabled(&h.extension).await.unwrap();
    eventually(
        "wrong pin refusal with an active extension zone",
        async || {
            h.aggregate.get_zone(ZONE).await.is_some()
                && h.aggregate.roon_supplemental().await
                    == Some(RoonSupplementalObservation::AwaitingPairedCore)
        },
    )
    .await;
    assert!(pin_core.browse_requests().await.is_empty());
    h.coordinator.stop_one(&h.extension).await;

    let unpaired_core = FakeRoonCore::start().await;
    let unpaired_id = unpaired_core.core_id().await;
    let wrong_pair = Harness::new(
        &unpaired_core,
        Some(serde_json::json!({
            "roonstate": {
                "paired_core_id": "previous-core",
                "tokens": { "previous-core": core.token() }
            }
        })),
    )
    .await;
    let worker = wrong_pair
        .adapter
        .supplemental_worker(config(unpaired_id, address))
        .unwrap();
    wrong_pair
        .coordinator
        .register_companion("roon", worker)
        .await;
    wrong_pair
        .coordinator
        .start_enabled(&wrong_pair.extension)
        .await
        .unwrap();
    eventually("wrong pairing refusal", async || {
        wrong_pair.adapter.get_status().await.connected
            && wrong_pair.aggregate.roon_supplemental().await
                == Some(RoonSupplementalObservation::AwaitingPairedCore)
    })
    .await;
    assert!(core.browse_requests().await.is_empty());
    assert!(core.load_requests().await.is_empty());
    assert!(unpaired_core.browse_requests().await.is_empty());
    assert!(unpaired_core.load_requests().await.is_empty());
    wrong_pair.coordinator.stop_one(&wrong_pair.extension).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn native_refusal_does_not_hide_extension_zones_or_claim_empty_results() {
    let core = FakeRoonCore::start().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let h = Harness::new(&core, None).await;
    let worker = h
        .adapter
        .supplemental_worker(config(core.core_id().await, listener.local_addr().unwrap()))
        .unwrap();
    h.coordinator.register_companion("roon", worker).await;
    h.coordinator.start_enabled(&h.extension).await.unwrap();
    let (mut peer, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept())
        .await
        .unwrap()
        .unwrap();
    peer.write_all(b"ROON\x01\x81").await.unwrap();
    drop(peer);
    eventually("native refused, extension live", async || {
        h.aggregate.get_zone(ZONE).await.is_some()
            && matches!(
                h.aggregate.roon_supplemental().await,
                Some(RoonSupplementalObservation::Unavailable { .. })
            )
    })
    .await;
    assert!(h
        .commands
        .request_roon_native(&h.aggregate, Request::Inventory, deadlines())
        .await
        .is_err());
    core.disconnect().await;
    eventually("revoke on core loss", async || {
        h.aggregate.roon_supplemental().await
            == Some(RoonSupplementalObservation::AwaitingPairedCore)
            && h.aggregate.get_zone(ZONE).await.is_none()
    })
    .await;
    h.coordinator.stop_one(&h.extension).await;
}

#[tokio::test]
async fn stopping_during_native_connect_keeps_extension_browse_live() {
    let core = FakeRoonCore::start().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let h = Harness::new(&core, None).await;
    let worker = h
        .adapter
        .supplemental_worker(config(core.core_id().await, listener.local_addr().unwrap()))
        .unwrap();
    h.coordinator
        .register_companion("roon", worker.clone())
        .await;
    h.coordinator.start_enabled(&h.extension).await.unwrap();
    let (_peer, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let opts = roon_api::browse::BrowseOpts {
        multi_session_key: Some("extension_browse".into()),
        pop_all: true,
        ..Default::default()
    };
    let reply = tokio::time::timeout(Duration::from_secs(1), h.adapter.browse(opts))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.list.unwrap().title, "Explore");
    tokio::time::timeout(Duration::from_secs(1), worker.stop())
        .await
        .unwrap();
    assert_eq!(h.aggregate.roon_supplemental().await, None);
    assert!(h.aggregate.get_zone(ZONE).await.is_some());
    h.coordinator.stop_one(&h.extension).await;
}

#[tokio::test]
async fn write_opt_in_updates_discovery_and_does_not_revive_queued_work() {
    let core = FakeRoonCore::start().await;
    let (address, peer) = listen().await;
    let h = Harness::new(&core, None).await;
    let worker = h
        .adapter
        .supplemental_worker(config(core.core_id().await, address))
        .unwrap();
    h.coordinator.register_companion("roon", worker).await;
    assert!(h.coordinator.start_enabled(&h.extension).await.unwrap());

    eventually("native session ready", async || {
        matches!(
            h.aggregate.roon_supplemental().await,
            Some(RoonSupplementalObservation::Ready { .. })
        )
    })
    .await;
    let epoch = h
        .commands
        .request_roon_native(&h.aggregate, Request::Inventory, deadlines())
        .await
        .unwrap()
        .epoch;
    let assert_discovery = async |expected| {
        assert!(matches!(
            h.aggregate.roon_supplemental().await,
            Some(RoonSupplementalObservation::Ready { epoch: actual, writes_enabled, .. })
                if actual == epoch && writes_enabled == expected
        ));
    };
    let write = || {
        Request::Playback(playback::Action::Control {
            zone_id: "missing".into(),
            command: playback::Command::Pause,
        })
    };
    assert_discovery(false).await;
    let refused = h
        .commands
        .request_roon_native(&h.aggregate, write(), deadlines())
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("disabled by the owner"));

    h.aggregate.set_roon_native_writes(true);
    assert_discovery(true).await;
    let mut queued =
        std::pin::pin!(h
            .commands
            .request_roon_native(&h.aggregate, write(), deadlines()));
    // This current-thread test drives admission and both toggles in one poll.
    assert!(futures::poll!(&mut queued).is_pending());
    h.aggregate.set_roon_native_writes(false);
    h.aggregate.set_roon_native_writes(true);
    let refused = queued.await.unwrap_err();
    assert!(refused.to_string().contains("authorization was revoked"));

    // A fresh request reaches native target validation on the same session.
    assert_discovery(true).await;
    let fresh = h
        .commands
        .request_roon_native(&h.aggregate, write(), deadlines())
        .await
        .unwrap_err();
    assert!(
        fresh.to_string().contains("no matching Roon Zone"),
        "{fresh}"
    );
    h.aggregate.set_roon_native_writes(false);
    assert_discovery(false).await;
    let read = h
        .commands
        .request_roon_native(&h.aggregate, Request::Inventory, deadlines())
        .await
        .unwrap();
    assert_eq!(read.epoch, epoch);
    h.coordinator.stop_one(&h.extension).await;
    peer.abort();
    let _ = peer.await;
}

#[tokio::test]
async fn late_observations_cannot_restore_retired_or_replaced_core_context() {
    let core = FakeRoonCore::start().await;
    let h = Harness::new(&core, None).await;
    let submit = |epoch, sequence, observation| {
        h.ingress.submit(ProjectionUpdate {
            source: ProjectionSource {
                adapter: "roon".into(),
                instance: Some("supplemental".into()),
                epoch,
            },
            sequence,
            kind: ProjectionKind::Snapshot,
            caused_by: None,
            entries: vec![ProjectionEntry {
                key: "roon:supplemental".into(),
                payload: ProjectionPayload::RoonSupplemental(observation),
            }],
        })
    };
    let observation =
        |id: &str| Some(RoonSupplementalObservation::Unavailable { core_id: id.into() });
    assert!(matches!(
        submit(1, 1, observation("old")).await.unwrap(),
        ProjectionCommit::Committed { .. }
    ));
    assert_eq!(h.aggregate.roon_supplemental().await, observation("old"));
    assert!(matches!(
        submit(2, 1, None).await.unwrap(),
        ProjectionCommit::Committed { .. }
    ));
    assert!(matches!(
        submit(1, 100, observation("old")).await.unwrap(),
        ProjectionCommit::StaleIgnored { .. }
    ));
    assert_eq!(h.aggregate.roon_supplemental().await, None);
    assert!(matches!(
        submit(3, 1, observation("new")).await.unwrap(),
        ProjectionCommit::Committed { .. }
    ));
    assert!(matches!(
        submit(1, 101, observation("old")).await.unwrap(),
        ProjectionCommit::StaleIgnored { .. }
    ));
    assert!(matches!(
        submit(2, 100, None).await.unwrap(),
        ProjectionCommit::StaleIgnored { .. }
    ));
    assert_eq!(h.aggregate.roon_supplemental().await, observation("new"));
}
