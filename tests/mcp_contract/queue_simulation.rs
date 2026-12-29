//! Run with `cargo test --test mcp_contract queue_simulation -- --nocapture`.
//! Real MCP router, projection worker and TCP protocols. No household Core.
use super::{
    mock_servers,
    queue_peer::{self, Core, Fault},
    *,
};
use unified_hifi_control::adapters::roon::{
    supplemental::{NativeConfig, RoonSupplementalObservation},
    RoonRuntimeBridge,
};

const ZONE: &str = "roon:af";

async fn ready(aggregate: &ZoneAggregator, previous: Option<u64>) -> u64 {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if let Some(RoonSupplementalObservation::Ready {
                epoch,
                writes_enabled: true,
                ..
            }) = aggregate.roon_supplemental().await
            {
                if Some(epoch) != previous && aggregate.get_zone(ZONE).await.is_some() {
                    return epoch;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("paired, writable native session")
}

async fn queue(app: &TestApp) -> Value {
    let result = app
        .call_tool(
            "hifi_queue",
            json!({"zone_id":ZONE,"action":"read","limit":100}),
        )
        .await;
    let env = &result["structuredContent"];
    assert_eq!(env["outcome"], "ok", "{result}");
    env["data"].clone()
}

fn ids(data: &Value) -> Vec<u8> {
    data["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["queue_item_id"].as_u64().unwrap() as u8)
        .collect()
}

async fn remove(app: &TestApp, snapshot: &Value, selected: &[u8]) -> Value {
    let result = app
        .call_tool(
            "hifi_queue",
            json!({
                "zone_id":ZONE,"action":"remove","queue_item_ids":selected,
                "queue_ref":snapshot["queue_ref"],"queue_revision":snapshot["queue_revision"]
            }),
        )
        .await;
    if result["structuredContent"]["outcome"] == "error" {
        assert_eq!(result["isError"], true, "{result}");
    }
    result["structuredContent"].clone()
}

async fn browse_and_append(app: &TestApp, model: &Mutex<Core>) -> Value {
    let mut first = None;
    let mut first_page_held = None;
    for (i, offset) in [0, 0, 100, 200, 300].into_iter().enumerate() {
        let response = app.call_tool("hifi_library", json!({
            "action":"tracks", "zone_id":ZONE, "profile_id":"1122", "offset":offset, "limit":4
        })).await;
        let env = &response["structuredContent"];
        assert_eq!(env["outcome"], "ok", "{response}");
        let rows = env["data"]["items"].as_array().unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0]["Title"], format!("Track {}", offset + 1));
        first.get_or_insert_with(|| rows[0]["item_ref"].as_str().unwrap().to_owned());
        // GetItems is also a wire barrier: disposal and GC for the previous
        // query have reached the peer before sampling outstanding references.
        assert_eq!(ids(&queue(app).await), [101, 102, 103]);
        let observed = model.lock().unwrap();
        assert_eq!(observed.pages, i + 1);
        if offset == 0 {
            assert_eq!(
                *first_page_held.get_or_insert(observed.held),
                observed.held,
                "re-reading the same page accumulated additional tracks"
            );
        }
        eprintln!(
            "B offset={offset} projected=4 held_TrackLite={}",
            observed.held
        );
    }
    let result = app.call_tool("hifi_play_ref", json!({
        "zone_id":ZONE, "action":"queue", "kind":"track", "profile_id":"1122", "ref":first.unwrap()
    })).await;
    result["structuredContent"].clone()
}

pub(super) async fn simulate(fault: Fault) -> Value {
    let _settings = SettingsFixture::with_hqplayer(false);
    let core = mock_servers::FakeRoonCore::start().await;
    core.set_zones(vec![mock_servers::roon_core::default_zone("af", "Desk")])
        .await;
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pin =
        NativeConfig::new(core.core_id().await, socket.local_addr().unwrap(), [17; 16]).unwrap();
    let bus = create_bus();
    let aggregate = Arc::new(ZoneAggregator::new(bus.clone()));
    let runtime = build_runtime(aggregate.clone(), 8, 8);
    let actor = tokio::spawn(runtime.projection_actor.run());
    let bridge = Arc::new(RoonRuntimeBridge::new(
        runtime.projection_ingress,
        runtime.commands.clone(),
    ));
    let roon = Arc::new(RoonAdapter::new_configured_with_runtime(
        bus.clone(),
        "http://test.invalid".into(),
        KnobStore::new(),
        Some(bridge),
    ));
    let worker = roon.supplemental_worker(pin).unwrap();
    let state = state_with_aggregator(bus, None, roon.clone(), aggregate.clone())
        .await
        .with_reliable_commands(runtime.commands);
    let app = TestApp::with_state(state);
    aggregate.set_roon_native_writes(true);
    worker.start().await.unwrap();
    let runner = roon.clone();
    let (ip, port) = (core.ip(), core.port());
    let extension = tokio::spawn(async move {
        runner
            .run_event_loop_against_core_for_tests(ip, &port)
            .await
    });
    let model = Arc::new(Mutex::new(Core::new()));
    let connect = async |base| {
        let (stream, _) = tokio::time::timeout(Duration::from_secs(8), socket.accept())
            .await
            .unwrap()
            .unwrap();
        tokio::spawn(queue_peer::serve(stream, model.clone(), base))
    };
    let mut peer = connect(60).await;
    let epoch = ready(&aggregate, None).await;
    let original = queue(&app).await;
    assert_eq!(ids(&original), [101, 102, 103]);
    let (before, selected, expected) = match fault {
        Fault::GraphBeforeRemove | Fault::GraphAfterRemove | Fault::None => {
            let appended = browse_and_append(&app, &model).await;
            assert_eq!(appended["data"]["status"], "confirmed", "{appended}");
            assert_eq!(ids(&queue(&app).await), [101, 102, 103, 104]);
            // A well-formed guard from before the append must fail preflight.
            let stale = remove(&app, &original, &[103]).await;
            assert_eq!(stale["outcome"], "error", "{stale}");
            assert_eq!(stale["refusal"]["reason"], "backend_error");
            assert!(stale.get("retry_safe").is_none());
            assert!(model.lock().unwrap().submissions.is_empty());
            let expected = if fault == Fault::GraphBeforeRemove {
                vec![101, 102, 103, 104]
            } else {
                vec![101, 102, 103]
            };
            (queue(&app).await, vec![104], expected)
        }
        Fault::RemoveNeighbour => (original, vec![103], vec![101, 103]),
        Fault::IgnoreSecond | Fault::PartialClear => (original, vec![102, 103], vec![101, 103]),
        Fault::RefuseMove | Fault::IgnoreJump => (original, vec![103], vec![101, 102, 103]),
        Fault::DropMoveReply => (original, vec![103], vec![101, 103, 102]),
        Fault::DropAppendReply => (original, vec![104], vec![101, 102, 103, 104]),
        Fault::DropReadback => (original, vec![103], vec![101, 102]),
        Fault::IgnoreAndDropReadback => (original, vec![103], vec![101, 102, 103]),
    };
    model.lock().unwrap().fault = fault;
    let result = match fault {
        Fault::DropAppendReply => browse_and_append(&app, &model).await,
        Fault::PartialClear | Fault::RefuseMove | Fault::DropMoveReply | Fault::IgnoreJump => {
            let mut args = match fault {
                Fault::PartialClear => json!({"action":"clear"}),
                Fault::IgnoreJump => json!({"action":"jump","queue_item_id":103}),
                _ => json!({"action":"reorder","queue_item_ids":[103],"placement":"next"}),
            };
            args["zone_id"] = json!(ZONE);
            args["queue_ref"] = before["queue_ref"].clone();
            args["queue_revision"] = before["queue_revision"].clone();
            if fault == Fault::PartialClear {
                // The HTTP mirror must preserve the same recovery instructions.
                let request = Request::post("/api/queue")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(args.to_string()))
                    .unwrap();
                let response = app.router.clone().oneshot(request).await.unwrap();
                assert_eq!(response.status(), 200);
                let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                    .await
                    .unwrap();
                serde_json::from_slice(&bytes).unwrap()
            } else {
                let reply = app.call_tool("hifi_queue", args).await;
                assert_eq!(reply["isError"], true, "{reply}");
                reply["structuredContent"].clone()
            }
        }
        _ => remove(&app, &before, &selected).await,
    };
    eprintln!("C {fault:?}: {result}");
    if fault == Fault::None {
        assert_eq!(result["data"]["status"], "confirmed");
        assert_eq!(result["data"]["removed"], 1);
        assert!(result.get("retry_safe").is_none());
        assert!(result.get("reconcile_with").is_none());
    } else {
        assert_eq!(result["outcome"], "error", "{result}");
        assert_ne!(result["data"]["status"], "confirmed");
    }
    if matches!(
        fault,
        Fault::GraphBeforeRemove
            | Fault::GraphAfterRemove
            | Fault::DropReadback
            | Fault::IgnoreAndDropReadback
            | Fault::DropMoveReply
            | Fault::DropAppendReply
    ) {
        tokio::time::timeout(Duration::from_secs(5), peer)
            .await
            .expect("fault must retire the broken connection")
            .unwrap()
            .unwrap();
        peer = connect(80).await;
        ready(&aggregate, Some(epoch)).await;
        // Replay the old *guard* against a surviving row. Never retry the
        // removal itself. A prior epoch must fail before any wire mutation.
        let expired = remove(&app, &before, &[102]).await;
        assert_eq!(expired["outcome"], "error", "{expired}");
    }
    let recovered = queue(&app).await;
    assert_eq!(ids(&recovered), expected);
    roon.stop().await;
    worker.stop().await;
    peer.await.unwrap().unwrap();
    extension.await.unwrap().unwrap();
    core.assert_no_unhandled_requests().await;
    core.stop().await;
    actor.abort();
    let observed = model.lock().unwrap();
    let sent: &[u8] = if fault == Fault::GraphBeforeRemove {
        &[]
    } else {
        &selected
    };
    assert_eq!(
        observed.submissions, sent,
        "missing, duplicated or replayed edit"
    );
    assert_eq!(observed.items, expected);
    match fault {
        Fault::None => {
            // Four distinct 100-row pages, but only four tracks from each
            // were ever handed to the DJ as playable references.
            assert_eq!(observed.held, 16, "unprojected tracks survived disposal");
        }
        Fault::GraphBeforeRemove | Fault::RefuseMove => {
            assert_eq!(result["refusal"]["reason"], "backend_error");
            assert!(result.get("retry_safe").is_none());
            assert!(result.get("reconcile_with").is_none());
        }
        _ => {
            assert_eq!(result["refusal"]["reason"], "outcome_unknown", "{result}");
            assert_eq!(result["retry_safe"], false);
            assert_eq!(result["reconcile_with"], "hifi_queue");
            assert!(result["refusal"]["detail"]
                .as_str()
                .unwrap()
                .contains("do not repeat"));
        }
    }
    eprintln!(
        "C {fault:?}: submissions={:?}, recovered={:?}, reads={}",
        observed.submissions, observed.items, observed.reads
    );
    result
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn catalog_ref_survives_paging_and_guarded_removal() {
    simulate(Fault::None).await;
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn graph_pressure_either_side_of_one_way_removal() {
    simulate(Fault::GraphBeforeRemove).await;
    simulate(Fault::GraphAfterRemove).await;
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn disconnect_on_post_write_get_items() {
    simulate(Fault::DropReadback).await;
    simulate(Fault::IgnoreAndDropReadback).await;
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn shorter_queue_is_not_proof_of_the_requested_edit() {
    simulate(Fault::RemoveNeighbour).await;
    simulate(Fault::IgnoreSecond).await;
    simulate(Fault::PartialClear).await;
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn move_refusal_is_not_a_lost_reply() {
    simulate(Fault::RefuseMove).await;
    simulate(Fault::DropMoveReply).await;
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn lost_append_reply_and_unobserved_jump_are_not_safe_to_retry() {
    simulate(Fault::DropAppendReply).await;
    simulate(Fault::IgnoreJump).await;
}
