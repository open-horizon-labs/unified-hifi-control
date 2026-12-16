#![cfg(feature = "server")]

#[allow(dead_code)]
#[path = "mock_servers/roon_core.rs"]
mod roon_core;

use std::{sync::Arc, time::Duration};

use roon_core::{FakeItem, FakeLibrary, FakeRoonCore};
use tokio::task::JoinHandle;
use unified_hifi_control::{
    adapters::{
        roon::{supplemental::RoonSupplementalObservation, RoonAdapter, RoonRuntimeBridge},
        Startable,
    },
    aggregator::ZoneAggregator,
    bus::{
        create_bus,
        runtime::{
            build_runtime, ProjectionCommit, ProjectionEntry, ProjectionIngress, ProjectionKind,
            ProjectionPayload, ProjectionSource, ProjectionUpdate,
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
            runtime.commands,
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

#[tokio::test]
async fn paired_core_context_coexists_and_retires_independently() {
    let core = FakeRoonCore::start_with(FakeLibrary {
        root_items: vec![
            FakeItem::action("Playlists"),
            FakeItem::list("Playlists").with_children(
                (0..40)
                    .map(|i| FakeItem::list(&format!("Playlist {i}")))
                    .collect(),
            ),
        ],
        ..FakeLibrary::standard()
    })
    .await;
    let core_id = core.core_id().await;
    let h = Harness::new(&core, None).await;
    let worker = h.adapter.supplemental_worker(core_id.clone()).unwrap();
    h.coordinator
        .register_companion("roon", worker.clone())
        .await;
    assert!(h.coordinator.start_enabled(&h.extension).await.unwrap());

    let observed = RoonSupplementalObservation::SavedPlaylists {
        core_id,
        total_rows: 40,
        rows: (0..32).map(|i| format!("Playlist {i}")).collect(),
    };
    eventually("playlist rows and extension zone", async || {
        h.aggregate.get_zone(ZONE).await.is_some()
            && h.aggregate.roon_supplemental().await == Some(observed.clone())
    })
    .await;
    worker.stop().await;
    assert_eq!(h.aggregate.roon_supplemental().await, None);
    assert_eq!(h.aggregate.zone_count().await, 1);
    assert!(h.aggregate.get_zone(ZONE).await.is_some());

    h.coordinator
        .start_adapter_and_track(worker.as_ref())
        .await
        .unwrap();
    eventually("fresh playlist rows after worker restart", async || {
        h.aggregate.roon_supplemental().await == Some(observed.clone())
    })
    .await;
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
    let browses = core.browse_requests().await;
    let loads = core.load_requests().await;
    assert_eq!(browses.len(), 4);
    assert_eq!(loads.len(), 4);
    for (browse, load) in browses.chunks_exact(2).zip(loads.chunks_exact(2)) {
        let session = &browse[0].body["multi_session_key"];
        assert_eq!(browse[0].body["pop_all"], true);
        assert!(browse[0].body["item_key"].is_null());
        assert!(browse[0].body["input"].is_null());
        assert!(browse[1].body["item_key"].is_string());
        assert_eq!(browse[1].body["pop_all"], false);
        assert!(browse[1].body["input"].is_null());
        assert_eq!(&browse[1].body["multi_session_key"], session);
        assert_eq!(&load[0].body["multi_session_key"], session);
        assert_eq!(&load[1].body["multi_session_key"], session);
        assert_eq!(load[0].body["level"], 0);
        assert_eq!(load[1].body["level"], 1);
        assert_eq!(load[1].body["count"], 32);
    }
    assert_ne!(
        browses[0].body["multi_session_key"],
        browses[2].body["multi_session_key"]
    );
    core.assert_no_unhandled_requests().await;

    core.disconnect().await;
    eventually("Core-loss retirement", async || {
        h.aggregate.roon_supplemental().await
            == Some(RoonSupplementalObservation::AwaitingPairedCore)
            && h.aggregate.get_zone(ZONE).await.is_none()
    })
    .await;
    h.extension.start().await.unwrap();
    eventually("playlist rows and extension zone", async || {
        h.aggregate.get_zone(ZONE).await.is_some()
            && h.aggregate.roon_supplemental().await == Some(observed.clone())
    })
    .await;
    h.coordinator.stop_one(&h.extension).await;
    assert_eq!(h.aggregate.roon_supplemental().await, None);
}

#[tokio::test]
async fn disabled_wrong_pin_and_wrong_pairing_leave_extension_zones_alone() {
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
        .supplemental_worker("not-this-core".into())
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
    let worker = wrong_pair.adapter.supplemental_worker(unpaired_id).unwrap();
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
}

#[tokio::test]
async fn empty_is_observed_but_a_refused_read_is_unavailable() {
    let core = FakeRoonCore::start_with(FakeLibrary {
        root_items: vec![FakeItem::list("Playlists")],
        ..FakeLibrary::standard()
    })
    .await;
    let core_id = core.core_id().await;
    let h = Harness::new(&core, None).await;
    let worker = h.adapter.supplemental_worker(core_id.clone()).unwrap();
    h.coordinator
        .register_companion("roon", worker.clone())
        .await;
    h.coordinator.start_enabled(&h.extension).await.unwrap();
    eventually("Core-confirmed empty collection", async || {
        h.aggregate.roon_supplemental().await
            == Some(RoonSupplementalObservation::SavedPlaylists {
                core_id: core_id.clone(),
                total_rows: 0,
                rows: vec![],
            })
    })
    .await;

    worker.stop().await;
    core.reject_next_browse().await;
    h.coordinator
        .start_adapter_and_track(worker.as_ref())
        .await
        .unwrap();
    eventually("Core-refused collection", async || {
        h.aggregate.roon_supplemental().await
            == Some(RoonSupplementalObservation::PlaylistsUnavailable {
                core_id: core_id.clone(),
            })
    })
    .await;
    assert_eq!(core.load_requests().await.len(), 2);
    assert!(h.aggregate.get_zone(ZONE).await.is_some());
    core.assert_no_unhandled_requests().await;
    h.coordinator.stop_one(&h.extension).await;
}

#[tokio::test]
async fn stopping_during_a_read_retires_without_waiting_for_the_core() {
    let core = FakeRoonCore::start().await;
    core.set_delay_for_load_level(0, Duration::from_secs(20))
        .await;
    let h = Harness::new(&core, None).await;
    let worker = h.adapter.supplemental_worker(core.core_id().await).unwrap();
    h.coordinator
        .register_companion("roon", worker.clone())
        .await;
    h.coordinator.start_enabled(&h.extension).await.unwrap();
    eventually("in-flight root load", async || {
        !core.load_requests().await.is_empty()
    })
    .await;
    // The extension's normal Browse session can finish while the supplemental load is pending.
    let extension_browse = roon_api::browse::BrowseOpts {
        multi_session_key: Some("extension_browse".into()),
        pop_all: true,
        ..Default::default()
    };
    let reply = tokio::time::timeout(Duration::from_secs(1), h.adapter.browse(extension_browse))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.list.unwrap().title, "Explore");
    tokio::time::timeout(Duration::from_secs(1), worker.stop())
        .await
        .unwrap();
    assert_eq!(h.aggregate.roon_supplemental().await, None);
    assert!(h.aggregate.get_zone(ZONE).await.is_some());
    assert_eq!(
        core.browse_requests()
            .await
            .iter()
            .filter(|request| {
                request.body["multi_session_key"]
                    .as_str()
                    .is_some_and(|key| key.starts_with("supplemental_"))
            })
            .count(),
        1,
        "stop must prevent the next supplemental Browse step"
    );
    h.coordinator.stop_one(&h.extension).await;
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
    let observation = |id: &str| {
        Some(RoonSupplementalObservation::SavedPlaylists {
            core_id: id.into(),
            total_rows: 1,
            rows: vec![id.into()],
        })
    };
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
