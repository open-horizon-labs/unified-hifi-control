//! Exercise both Roon protocols behind the phone's private request boundary.
#![cfg(feature = "standalone")]

#[allow(dead_code)]
#[path = "mock_servers/roon_core.rs"]
mod roon_core;
#[path = "mock_servers/roon_native.rs"]
mod roon_native;

use roon_core::FakeRoonCore;
use serde_json::{json, Value};
use std::time::Duration;
use tokio::{net::TcpListener, task::JoinHandle, time::timeout};
use unified_hifi_control::{
    phone::{companion_request, dispatch, Request},
    standalone::{StandaloneConfig, StandaloneEngine},
};

const WAIT: Duration = Duration::from_secs(5);

async fn observe(engine: &StandaloneEngine, op: &str, expected: impl Fn(&Value) -> bool) -> Value {
    let mut last = Value::Null;
    timeout(WAIT, async {
        loop {
            last = companion_request(engine, json!({"op":op})).await.unwrap();
            if expected(&last) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {op}, last response: {last}"));
    last
}

async fn consent(engine: &StandaloneEngine, id: &str, enabled: bool) -> anyhow::Result<Value> {
    companion_request(
        engine,
        json!({"op":"useDirectRoon", "directID":id, "enabled":enabled}),
    )
    .await
}

async fn opt_in(engine: &StandaloneEngine, socket: &TcpListener, id: &str) -> JoinHandle<usize> {
    assert_eq!(consent(engine, id, true).await.unwrap(), json!({}));
    let (stream, _) = timeout(WAIT, socket.accept()).await.unwrap().unwrap();
    // Do not complete the handshake until the host can see that consent alone
    // is not a connection. The extension registration remains pending.
    let pending = observe(engine, "roonConnection", |v| v["direct"] == "connecting").await;
    assert_eq!(pending["state"], "authorizing");
    assert_eq!(pending["directID"], id);
    assert!(engine.rooms().await.is_empty());
    let peer = tokio::spawn(roon_native::serve(stream));
    let ready = observe(engine, "roonConnection", |v| v["direct"] == "ready").await;
    assert_eq!(ready["state"], "authorizing");
    assert_eq!(ready["directID"], id);
    assert_eq!(
        dispatch(engine, Request::LibraryStatus).await.unwrap(),
        "ready"
    );
    let rooms = observe(engine, "rooms", |v| v[0]["id"] == "roon:af").await;
    assert_eq!(rooms.as_array().unwrap().len(), 1);
    assert_eq!(rooms[0]["name"], "Desk");
    assert_eq!(rooms[0]["state"], "playing");
    assert_eq!(engine.rooms().await[0].zone_id, "roon:af");
    peer
}

#[tokio::test]
async fn direct_requires_current_consent_and_yields_to_the_extension() {
    let directory = tempfile::tempdir().unwrap();
    std::env::set_var("CONFIG_DIR", directory.path());
    std::env::set_var("UHC_CONFIG_DIR", directory.path());
    let core = FakeRoonCore::start().await;
    let approval = core.hold_registration().await;
    // Different IDs for the same room expose a stale direct projection at handoff.
    core.set_zones(vec![roon_core::default_zone("official", "Desk")])
        .await;
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = StandaloneConfig {
        roon: true,
        roon_host: core.ip().to_string(),
        roon_port: core.addr().port(),
        roon_server_id: core.core_id().await,
        roon_core_id: core.core_id().await,
        roon_broker_id: hex::encode([17; 16]),
        ..Default::default()
    };
    let engine = StandaloneEngine::start_with_roon_native_port_for_tests(
        config,
        socket.local_addr().unwrap().port(),
    )
    .await
    .unwrap();

    let waiting = observe(&engine, "roonConnection", |v| v["state"] == "authorizing").await;
    assert_eq!(waiting["server"], core.core_name().await);
    assert_eq!(waiting["direct"], "available");
    let id = waiting["directID"].as_str().unwrap();
    assert!(!id.is_empty());
    assert!(consent(&engine, "another-handshake", true).await.is_err());
    assert!(engine.rooms().await.is_empty());
    assert!(timeout(Duration::from_millis(50), socket.accept())
        .await
        .is_err());

    let peer = opt_in(&engine, &socket, id).await;
    assert_eq!(
        dispatch(&engine, Request::RefreshRoon).await.unwrap(),
        "authorizing"
    );
    // This pinned engine opted into direct writes. Crossfade has no success
    // callback; require the independent peer's zone delta before reporting it.
    for seconds in [30, 5, 0] {
        let settings = json!({"crossfade":{"on":seconds != 0,"seconds":seconds}});
        for action in ["set_crossfade", "crossfade"] {
            let mut args = json!({"zone_id":"roon:af","action":action});
            if action == "set_crossfade" {
                args["seconds"] = json!(seconds);
            }
            let result = engine
                .call_tool(
                    "hifi_control".into(),
                    Some(args.as_object().unwrap().clone()),
                )
                .await
                .unwrap();
            let env = &result["structuredContent"];
            assert_eq!(env["data"]["crossfade"], settings["crossfade"], "{result}");
            if action == "set_crossfade" {
                assert_eq!(env["data"]["status"], "confirmed");
            } else {
                assert_eq!(env["outcome"], "ok");
            }
        }
    }
    let pause = json!({"op":"control", "room":"roon:af", "action":"pause"});
    companion_request(&engine, pause.clone()).await.unwrap();
    observe(&engine, "rooms", |v| v[0]["state"] == "paused").await;
    assert!(core
        .requests_named("com.roonlabs.transport:2/subscribe_zones")
        .await
        .is_empty());
    assert_eq!(consent(&engine, id, false).await.unwrap(), json!({}));
    observe(&engine, "rooms", |v| v.as_array().unwrap().is_empty()).await;
    assert!(companion_request(&engine, pause).await.is_err());
    assert_eq!(timeout(WAIT, peer).await.unwrap().unwrap(), 1);
    let stopped = observe(&engine, "roonConnection", |v| v["direct"] == "available").await;
    assert_eq!(stopped["directID"], id);

    let peer = opt_in(&engine, &socket, id).await;
    approval.notify_one();
    let connected = observe(&engine, "roonConnection", |v| v["state"] == "connected").await;
    assert!(connected.get("direct").is_none());
    assert!(connected.get("directID").is_none());
    assert!(consent(&engine, id, true).await.is_err());
    let rooms = observe(&engine, "rooms", |v| {
        v.as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == "roon:official")
    })
    .await;
    assert_eq!(rooms.as_array().unwrap().len(), 1, "{rooms}");
    assert_eq!(rooms[0]["state"], "stopped");
    // Keep the paired library online. Without extension-first routing, the
    // native peer would receive the ordinary transport command instead.
    let (stream, _) = timeout(WAIT, socket.accept()).await.unwrap().unwrap();
    let paired = tokio::spawn(roon_native::serve(stream));
    observe(&engine, "libraryStatus", |v| v == "ready").await;
    companion_request(
        &engine,
        json!({"op":"control","room":"roon:official","action":"play"}),
    )
    .await
    .unwrap();
    observe(&engine, "rooms", |v| v[0]["state"] == "playing").await;
    let commands = core
        .requests_named("com.roonlabs.transport:2/control")
        .await;
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].body["control"], "play");
    assert_eq!(commands[0].body["zone_or_output_id"], "official");
    assert_eq!(
        core.requests_named("com.roonlabs.registry:1/register")
            .await
            .len(),
        1
    );

    // Reconnecting to the same selected server cannot inherit the previous opt-in.
    let next_approval = core.hold_registration().await;
    core.disconnect().await;
    let next = observe(&engine, "roonConnection", |v| v["state"] == "authorizing").await;
    assert_eq!(next["direct"], "available");
    assert_ne!(next["directID"].as_str().unwrap(), id);
    assert!(consent(&engine, id, true).await.is_err());
    observe(&engine, "rooms", |v| v.as_array().unwrap().is_empty()).await;
    engine.shutdown().await;
    next_approval.notify_one();
    assert_eq!(timeout(WAIT, peer).await.unwrap().unwrap(), 0);
    assert_eq!(timeout(WAIT, paired).await.unwrap().unwrap(), 0);
    core.assert_no_unhandled_requests().await;
    core.stop().await;

    // Both engines use this binary's process-wide, temporary settings directory.
    manual_server_without_library_handles_late_members_and_keeps_marks_read_only().await;
}

async fn manual_server_without_library_handles_late_members_and_keeps_marks_read_only() {
    let core = FakeRoonCore::start().await;
    core.set_core_id("11111111-1111-1111-1111-111111111111")
        .await;
    let hold = core.hold_registration().await;
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let engine = StandaloneEngine::start_with_roon_native_port_for_tests(
        StandaloneConfig {
            roon: true,
            roon_host: core.ip().to_string(),
            roon_port: core.addr().port(),
            ..Default::default()
        },
        socket.local_addr().unwrap().port(),
    )
    .await
    .unwrap();
    let offer = observe(&engine, "roonConnection", |v| v["direct"] == "available").await;
    let id = offer["directID"].as_str().unwrap();
    assert_eq!(engine.roon_library_status().await, "disabled");
    consent(&engine, id, true).await.unwrap();
    let (stream, _) = timeout(WAIT, socket.accept()).await.unwrap().unwrap();
    let peer = tokio::spawn(roon_native::serve_with_delay(stream, true));
    observe(&engine, "roonConnection", |v| v["direct"] == "ready").await;
    assert_eq!(engine.roon_library_status().await, "readOnly");
    for listener in ["1122", ""] {
        companion_request(
            &engine,
            json!({"op":"directRoonListener","directID":id,"listener":listener}),
        )
        .await
        .unwrap();
    }
    companion_request(
        &engine,
        json!({"op":"control","room":"roon:af","action":"pause"}),
    )
    .await
    .unwrap();
    observe(&engine, "rooms", |v| v[0]["state"] == "paused").await;
    core.disconnect().await;
    observe(&engine, "rooms", |v| v == &json!([])).await;
    assert_eq!(timeout(WAIT, peer).await.unwrap().unwrap(), 1);
    assert_eq!(engine.roon_library_status().await, "disabled");
    assert!(consent(&engine, id, true).await.is_err());
    engine.shutdown().await;
    hold.notify_one();
    core.stop().await;
}
