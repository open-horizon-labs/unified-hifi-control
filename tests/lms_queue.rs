#![cfg(feature = "server")]

use axum::{extract::State, http::StatusCode, response::IntoResponse, routing::post, Json, Router};
use serde_json::{json, Value};
use std::{
    ffi::OsString,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{sync::oneshot, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use unified_hifi_control::{
    adapters::{
        hqplayer::{HqpInstanceManager, HqpZoneLinkService},
        lms::LmsAdapter,
        openhome::OpenHomeAdapter,
        roon::RoonAdapter,
        upnp::UPnPAdapter,
    },
    aggregator::ZoneAggregator,
    api::AppState,
    bus::{create_bus, BusEvent, PlaybackState, Zone},
    coordinator::AdapterCoordinator,
    knobs::KnobStore,
    mcp::tools::queue::handle_queue,
};

const PLAYER: &str = "02:00:00:00:00:01";
const OTHER: &str = "02:00:00:00:00:02";
const ZONE: &str = "lms:02:00:00:00:00:01";
const OTHER_ZONE: &str = "lms:02:00:00:00:00:02";
const PRIVATE_URL: &str = "file:///private/queue-test/";

#[derive(Default)]
struct NativeQueue {
    items: Vec<u32>,
    current: usize,
    generation: u32,
    playing: bool,
    ignore_write: bool,
    wrong_move: bool,
    refuse_write: bool,
    lose_readback: bool,
    bad_status: bool,
    requests: Vec<Value>,
}

type SharedQueue = Arc<Mutex<NativeQueue>>;

async fn replay(State(native): State<SharedQueue>, Json(body): Json<Value>) -> impl IntoResponse {
    let cmd = &body["params"][1];
    if !matches!(body["params"][0].as_str(), Some(PLAYER | OTHER)) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let mut native = native.lock().unwrap();
    native.requests.push(cmd.clone());
    let number = |ix: usize| cmd[ix].as_u64().unwrap() as usize;
    let result =
        match cmd[0].as_str().unwrap() {
            "status" => {
                if native.bad_status {
                    return StatusCode::OK.into_response();
                }
                assert!(number(2) <= 1000, "unbounded status request: {cmd}");
                let mut result = json!({
                    "playlist_tracks": native.items.len().to_string(),
                    "mode": if native.playing { "play" } else { "pause" },
                    "player_connected": 1,
                });
                if !native.items.is_empty() {
                    result["playlist_cur_index"] = if number(2) == 0 {
                        json!(native.current.to_string())
                    } else {
                        json!(native.current)
                    };
                    let time = f64::from(native.generation) + 0.125;
                    result["playlist_timestamp"] = if number(2) == 0 {
                        json!(time.to_string())
                    } else {
                        json!(time)
                    };
                }
                let rows: Vec<_> = native.items.iter().enumerate().skip(number(1)).take(number(2))
                .map(|(i, track)| json!({
                    "playlist index": if i % 2 == 0 { json!(i) } else { json!(i.to_string()) },
                    "id": track, "title": format!("Track {track}"), "artist": "The Artist",
                    "album": "The Album", "duration": "180.5", "coverid": "5f",
                    "url": format!("{PRIVATE_URL}{track}.flac"),
                })).collect();
                if !rows.is_empty() {
                    result["playlist_loop"] = json!(rows);
                }
                result
            }
            "playlist" => {
                if native.refuse_write {
                    return StatusCode::OK.into_response();
                }
                if !native.ignore_write {
                    match cmd[1].as_str().unwrap() {
                        "index" => {
                            native.current = number(2);
                            native.playing = true;
                        }
                        "move" => {
                            let moved = native.items.remove(number(2));
                            let to = if native.wrong_move { 0 } else { number(3) };
                            native.items.insert(to, moved);
                            native.generation += 1;
                        }
                        "delete" => {
                            let index = number(2);
                            assert!(index > native.current, "deleted history or current item");
                            native.items.remove(index);
                            native.generation += 1;
                        }
                        other => panic!("unexpected queue command {other}"),
                    }
                }
                if native.lose_readback {
                    native.bad_status = true;
                }
                json!({})
            }
            other => panic!("unexpected request {other}"),
        };
    Json(json!({"result": result})).into_response()
}

struct ConfigDir {
    _dir: tempfile::TempDir,
    previous: Option<OsString>,
}

impl ConfigDir {
    fn isolated() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let previous = std::env::var_os("UHC_CONFIG_DIR");
        std::env::set_var("UHC_CONFIG_DIR", dir.path());
        Self {
            _dir: dir,
            previous,
        }
    }
}

impl Drop for ConfigDir {
    fn drop(&mut self) {
        match self.previous.as_ref() {
            Some(previous) => std::env::set_var("UHC_CONFIG_DIR", previous),
            None => std::env::remove_var("UHC_CONFIG_DIR"),
        }
    }
}

struct Fixture {
    state: AppState,
    native: SharedQueue,
    tasks: [JoinHandle<()>; 2],
    _config: ConfigDir,
}

impl Fixture {
    async fn new(items: Vec<u32>, current: usize) -> Self {
        let config = ConfigDir::isolated();
        let _ = rustls::crypto::ring::default_provider().install_default();
        let native = Arc::new(Mutex::new(NativeQueue {
            items,
            current,
            generation: 100,
            ..Default::default()
        }));
        let router = Router::new()
            .route("/jsonrpc.js", post(replay))
            .with_state(native.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let bus = create_bus();
        let aggregator = Arc::new(ZoneAggregator::new(bus.clone()));
        let (ready, subscribed) = oneshot::channel();
        let watch = aggregator.clone();
        let aggregate = tokio::spawn(async move { watch.run_with_ready(ready).await });
        subscribed.await.unwrap();
        for id in [ZONE, OTHER_ZONE] {
            bus.publish(BusEvent::ZoneDiscovered {
                zone: Zone {
                    zone_id: id.into(),
                    zone_name: id.into(),
                    state: PlaybackState::Paused,
                    volume_control: None,
                    now_playing: None,
                    source: "lms".into(),
                    is_controllable: true,
                    is_seekable: true,
                    last_updated: 0,
                    is_play_allowed: true,
                    is_pause_allowed: true,
                    is_next_allowed: true,
                    is_previous_allowed: true,
                },
            });
        }
        tokio::time::timeout(Duration::from_secs(1), async {
            while aggregator.get_zone(OTHER_ZONE).await.is_none() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let lms = Arc::new(LmsAdapter::new(bus.clone()));
        lms.configure(address.ip().to_string(), Some(address.port()), None, None)
            .await;
        let hqp = Arc::new(HqpInstanceManager::new_with_native_sink(
            bus.clone(),
            aggregator.clone(),
        ));
        let state = AppState::new(
            Arc::new(RoonAdapter::new_disconnected(bus.clone())),
            hqp.get_default().await,
            hqp.clone(),
            Arc::new(HqpZoneLinkService::new(hqp)),
            lms.clone(),
            Arc::new(OpenHomeAdapter::new(bus.clone())),
            Arc::new(UPnPAdapter::new(bus.clone())),
            KnobStore::new(),
            bus.clone(),
            aggregator,
            Arc::new(AdapterCoordinator::new(bus)),
            Vec::new(),
            Instant::now(),
            CancellationToken::new(),
        );
        state.adapter_registry.register_library("lms", lms).await;
        Self {
            state,
            native,
            tasks: [server, aggregate],
            _config: config,
        }
    }

    async fn call(&self, args: Value) -> Value {
        let result = handle_queue(&self.state, serde_json::from_value(args).unwrap())
            .await
            .unwrap();
        result.structured_content.unwrap()
    }

    async fn page(&self, offset: u32, limit: u32) -> Value {
        let result = self
            .call(json!({"zone_id":ZONE, "action":"read", "offset":offset, "limit":limit}))
            .await;
        assert_eq!(result["outcome"], "ok", "{result}");
        assert_eq!(result["operation"], "queue_read");
        result["data"].clone()
    }

    fn writes(&self) -> Vec<Value> {
        self.native
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|c| c[0] == "playlist")
            .cloned()
            .collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

fn guarded(action: &str, page: &Value) -> Value {
    json!({"zone_id":ZONE, "action":action, "queue_ref":page["queue_ref"], "queue_revision":page["queue_revision"]})
}

fn id(page: &Value, ix: usize) -> Value {
    page["items"][ix]["queue_item_id"].clone()
}

#[tokio::test]
#[serial_test::serial]
async fn current_and_upcoming_are_paged_without_history_or_provider_ids() {
    let f = Fixture::new((1..=2000).collect(), 71).await;
    let read = f.call(json!({"zone_id":ZONE})).await;
    assert_eq!(read["outcome"], "ok", "{read}");
    assert_eq!(read["data"]["returned"], 50);
    let head = f.page(0, 2).await;
    let next = f.page(2, 2).await;
    assert_eq!(head["items"][0]["title"], "Track 72");
    assert_eq!(head["items"][0]["three_line"]["line1"], "Track 72");
    assert_eq!(head["items"][0]["duration_seconds"], 180.5);
    assert_eq!(head["items"][0]["artist"], "The Artist");
    assert_eq!(head["items"][0]["album"], "The Album");
    assert_eq!(next["items"][0]["title"], "Track 74");
    assert_eq!(head["count"], 1929);
    assert_eq!(head["total"], 1929);
    assert_eq!(head["returned"], 2);
    assert_eq!(head["truncated"], true);
    assert_eq!(next["offset"], 2);
    assert_eq!(head["queue_revision"], next["queue_revision"]);
    assert!(head["queue_ref"].is_string());
    assert!(id(&head, 0).as_u64().is_some_and(|id| id > 2000));
    assert!(!head.to_string().contains(PRIVATE_URL));
    assert_eq!(f.page(2000, 2).await["items"], json!([]));
    for args in [
        json!({"zone_id":ZONE, "limit":101}),
        json!({"zone_id":ZONE, "limit":0}),
        json!({"zone_id":ZONE, "item_id":"2"}),
        json!({"zone_id":ZONE, "target_zone_id":OTHER_ZONE}),
        json!({"zone_id":ZONE, "queue_ref":head["queue_ref"]}),
    ] {
        assert_eq!(f.call(args).await["outcome"], "invalid");
    }
    let native = f.native.lock().unwrap();
    assert!(native.requests.iter().all(|c| c[2].as_u64().unwrap() <= 50));
    assert!(native.requests.iter().any(|c| c[1] == 73 && c[2] == 2));
}

#[tokio::test]
#[serial_test::serial]
async fn empty_is_not_an_unknown_zone_or_a_failed_status_read() {
    let f = Fixture::new(vec![], 0).await;
    let page = f.page(0, 4).await;
    assert_eq!(page["items"], json!([]));
    assert_eq!(page["total"], 0);
    assert_eq!(page["truncated"], false);
    let unknown = f.call(json!({"zone_id":"lms:02:00:00:00:00:ff"})).await;
    assert_eq!(unknown["refusal"]["reason"], "unknown_target");
    f.native.lock().unwrap().bad_status = true;
    assert_eq!(f.call(json!({"zone_id":ZONE})).await["outcome"], "error");
    assert!(f.writes().is_empty());
}

#[tokio::test]
#[serial_test::serial]
async fn stale_cross_zone_forged_and_incompatible_requests_never_write() {
    let f = Fixture::new(vec![10, 11, 12, 13], 1).await;
    let page = f.page(0, 3).await;
    let mut jump = guarded("jump", &page);
    jump["queue_item_id"] = id(&page, 1);
    for (key, invalid) in [
        ("zone_id", json!(OTHER_ZONE)),
        ("queue_item_id", json!(2)),
        ("queue_ref", json!("not-a-queue-ref")),
        ("queue_revision", json!("unknown")),
        ("queue_ref", Value::Null),
        ("queue_revision", Value::Null),
        ("item_id", json!("2")),
        ("offset", json!(0)),
        ("target_zone_id", json!(OTHER_ZONE)),
        ("placement", json!("next")),
    ] {
        let mut args = jump.clone();
        args[key] = invalid;
        let result = f.call(args).await;
        assert_ne!(result["outcome"], "accepted", "{key}: {result}");
    }
    let mut remove = guarded("remove", &page);
    for selected in [
        json!([id(&page, 0)]),
        json!([id(&page, 1), id(&page, 1)]),
        json!([]),
    ] {
        remove["queue_item_ids"] = selected;
        assert_ne!(f.call(remove.clone()).await["outcome"], "accepted");
    }
    let mut reorder = guarded("reorder", &page);
    reorder["queue_item_ids"] = json!([id(&page, 2)]);
    reorder["placement"] = json!("before");
    for anchor in [Value::Null, id(&page, 0), id(&page, 2)] {
        reorder["anchor_item_id"] = anchor;
        assert_ne!(f.call(reorder.clone()).await["outcome"], "accepted");
    }
    let mut transfer = guarded("transfer", &page);
    transfer["target_zone_id"] = json!(OTHER_ZONE);
    assert_ne!(f.call(transfer).await["outcome"], "accepted");
    f.native.lock().unwrap().current += 1;
    assert_ne!(f.call(jump).await["outcome"], "accepted");
    assert_ne!(f.call(guarded("clear", &page)).await["outcome"], "accepted");
    let next = f.page(0, 3).await;
    let mut stale_item = guarded("jump", &next);
    stale_item["queue_item_id"] = id(&page, 2);
    assert_ne!(f.call(stale_item).await["outcome"], "accepted");
    let mut mixed = guarded("clear", &next);
    mixed["queue_ref"] = page["queue_ref"].clone();
    assert_ne!(f.call(mixed).await["outcome"], "accepted");
    f.native.lock().unwrap().generation += 1;
    assert_ne!(f.call(guarded("clear", &next)).await["outcome"], "accepted");
    assert!(f.writes().is_empty());
}

#[tokio::test]
#[serial_test::serial]
async fn jump_move_remove_and_clear_match_native_guarded_edit_meanings() {
    let f = Fixture::new(vec![10, 11, 12, 13, 14, 15, 16, 17], 1).await;
    let page = f.page(0, 4).await;
    let tail = f.page(4, 4).await;
    let mut jump = guarded("jump", &page);
    jump["queue_item_id"] = json!(id(&page, 1).as_u64().unwrap().to_string());
    assert_eq!(f.call(jump).await["data"]["status"], "confirmed");
    assert_eq!(f.page(0, 1).await["items"][0]["title"], "Track 12");
    assert_ne!(f.call(guarded("clear", &tail)).await["outcome"], "accepted");

    let page = f.page(0, 3).await;
    let tail = f.page(3, 3).await;
    let mut reorder = guarded("reorder", &page);
    reorder["queue_item_ids"] = json!([id(&tail, 2), id(&page, 2)]);
    reorder["placement"] = json!("before");
    reorder["anchor_item_id"] = id(&page, 1);
    let result = f.call(reorder).await;
    assert_eq!(result["data"]["moved"], 2, "{result}");
    assert_eq!(
        f.native.lock().unwrap().items,
        [10, 11, 12, 14, 17, 13, 15, 16]
    );

    let page = f.page(0, 6).await;
    let mut remove = guarded("remove", &page);
    remove["queue_item_ids"] = json!([id(&page, 1), id(&page, 4)]);
    let result = f.call(remove).await;
    assert_eq!(result["data"]["removed"], 2, "{result}");
    assert_eq!(f.native.lock().unwrap().items, [10, 11, 12, 17, 13, 16]);

    let page = f.page(0, 1).await;
    let result = f.call(guarded("clear", &page)).await;
    assert_eq!(result["data"]["removed"], 3, "{result}");
    assert_eq!(f.native.lock().unwrap().items, [10, 11, 12]);
    assert_eq!(f.page(0, 2).await["items"][0]["title"], "Track 12");
}

#[tokio::test]
#[serial_test::serial]
async fn reorder_placements_keep_the_selection_in_queue_order() {
    let f = Fixture::new(vec![10, 11, 12, 13, 14, 15], 0).await;
    for (placement, anchor, expected) in [
        ("next", None, [10, 12, 14, 11, 13, 15]),
        ("end", None, [10, 11, 13, 15, 12, 14]),
        ("after", Some(3), [10, 11, 13, 12, 14, 15]),
    ] {
        {
            let mut native = f.native.lock().unwrap();
            native.items = vec![10, 11, 12, 13, 14, 15];
            native.generation += 1;
        }
        let page = f.page(0, 6).await;
        let mut reorder = guarded("reorder", &page);
        reorder["queue_item_ids"] = json!([id(&page, 4), id(&page, 2)]);
        reorder["placement"] = json!(placement);
        if let Some(ix) = anchor {
            reorder["anchor_item_id"] = id(&page, ix);
        }
        let result = f.call(reorder).await;
        assert_eq!(
            result["data"]["status"], "confirmed",
            "{placement}: {result}"
        );
        assert_eq!(f.native.lock().unwrap().items, expected, "{placement}");
    }
}

#[tokio::test]
#[serial_test::serial]
async fn a_transport_failure_wrong_order_or_missing_readback_is_not_confirmation() {
    let f = Fixture::new(vec![10, 11, 12, 13, 14], 1).await;
    let page = f.page(0, 4).await;
    let mut reorder = guarded("reorder", &page);
    reorder["queue_item_ids"] = json!([id(&page, 2), id(&page, 3)]);
    reorder["placement"] = json!("next");
    for mode in ["refuse", "ignore", "wrong", "lose"] {
        {
            let mut native = f.native.lock().unwrap();
            native.items = vec![10, 11, 12, 13, 14];
            native.generation = 100;
            native.bad_status = false;
            native.requests.clear();
            native.refuse_write = mode == "refuse";
            native.ignore_write = mode == "ignore";
            native.wrong_move = mode == "wrong";
            native.lose_readback = mode == "lose";
        }
        let result = f.call(reorder.clone()).await;
        assert_eq!(result["outcome"], "error", "{mode}: {result}");
        assert_eq!(
            f.writes().len(),
            1,
            "must not chain unconfirmed moves: {mode}"
        );
    }
}
