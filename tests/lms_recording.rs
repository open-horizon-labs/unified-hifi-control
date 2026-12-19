//! Consumer contract for the extended MCP read. The base response is a recorded
//! Lyrion 9.1.2 status reply; tag-gated additions model Slim::Control::Queries.
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::{extract::State, http::StatusCode, response::IntoResponse, routing::post, Json, Router};
use serde_json::{json, Value};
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
    bus::{create_bus, BusEvent, Zone},
    coordinator::AdapterCoordinator,
    knobs::KnobStore,
    mcp::tools::zones::{handle_now_playing, HifiNowPlayingTool},
};

const PLAYER: &str = "02:00:00:00:00:11";
const ZONE: &str = "lms:02:00:00:00:00:11";
const PRIVATE_URL: &str = "https://user:pass@example.test/song?secret=key";
const LOCAL_PATH: &str = "/private/music/Ember.flac";
const LRC: &str = "[ar:Aurora Borealis Trio]\n[00:00.10] First line\n[00:02.00] Second line";

#[derive(Clone, Copy)]
enum Scenario {
    Plain,
    Timed,
    Sparse,
    Oversized,
    Mismatched,
    Loading,
    UnsafeTitle,
    Stopped,
    BackendError,
}

#[derive(Clone)]
struct Fixture(Arc<Mutex<(Scenario, usize)>>);

impl Fixture {
    fn select(&self, scenario: Scenario) {
        self.0.lock().unwrap().0 = scenario;
    }

    fn reads(&self) -> usize {
        self.0.lock().unwrap().1
    }
}

async fn replay(State(fixture): State<Fixture>, Json(body): Json<Value>) -> impl IntoResponse {
    let (player, cmd) = (&body["params"][0], &body["params"][1]);
    let scenario = {
        let mut fixture = fixture.0.lock().unwrap();
        fixture.1 += 1;
        fixture.0
    };
    if player != PLAYER || cmd[0] != "status" || cmd[1] != "-" || cmd[2] != 1 {
        return StatusCode::BAD_REQUEST.into_response();
    }
    if matches!(scenario, Scenario::BackendError) {
        // The underlying RPC includes parts of a non-JSON body in its error.
        return (StatusCode::OK, PRIVATE_URL).into_response();
    }
    let recorded: Value =
        serde_json::from_str(include_str!("fixtures/lms/status_tags_aAdltKc.json")).unwrap();
    let mut status = recorded["result"].clone();
    status["time"] = json!("1.5");
    status["playlist repeat"] = json!("1");
    status["playlist shuffle"] = json!(2);
    status["mode"] = json!(match scenario {
        Scenario::Stopped => "stop",
        Scenario::Loading => "play", // With the fixture's waitingToPlay flag.
        _ => "pause",
    });
    let row = status["playlist_loop"][0].as_object_mut().unwrap();
    let tags = cmd[3].as_str().unwrap().strip_prefix("tags:").unwrap();
    for (tag, key) in [
        ('a', "artist"),
        ('A', "albumartist"),
        ('A', "trackartist"),
        ('d', "duration"),
        ('l', "album"),
    ] {
        if !tags.contains(tag) {
            row.remove(key);
        }
    }
    for (tag, key, value) in [
        ('y', "year", json!("2025")),
        ('A', "composer", json!("Ada Lovelace")),
        ('A', "conductor", json!("Mary Lou Williams")),
        ('G', "genres", json!("Jazz, Soul")),
        ('c', "coverid", json!("923d4762640dc8f2")),
        (
            'w',
            "lyrics",
            match scenario {
                Scenario::Sparse => json!("  \n\t"),
                Scenario::Timed => json!(LRC),
                Scenario::Oversized => json!("a".repeat(64 * 1024 + 1)),
                _ => json!("First line\nSecond line"),
            },
        ),
    ] {
        if tags.contains(tag) {
            row.insert(key.into(), value);
        }
    }
    if matches!(scenario, Scenario::Sparse) {
        row.insert("coverid".into(), json!(PRIVATE_URL));
    }
    if matches!(scenario, Scenario::Mismatched) {
        row.insert("playlist index".into(), json!(1));
    }
    if matches!(scenario, Scenario::UnsafeTitle) {
        row.insert("title".into(), json!(PRIVATE_URL));
    }
    // These unexpected fields must never be passed through. Real remote status
    // may also attach provider-specific data outside the playlist row.
    row.insert("url".into(), json!(LOCAL_PATH));
    row.insert("artwork_url".into(), json!(PRIVATE_URL));
    status["remoteMeta"] = json!({"lyrics":"Different track", "url":PRIVATE_URL});
    Json(json!({"result":status})).into_response()
}

struct ConfigGuard(Option<std::ffi::OsString>);
impl Drop for ConfigGuard {
    fn drop(&mut self) {
        if let Some(value) = &self.0 {
            std::env::set_var("UHC_CONFIG_DIR", value);
        } else {
            std::env::remove_var("UHC_CONFIG_DIR");
        }
    }
}

async fn now(state: &AppState, zone: &str, extended: Option<bool>) -> Value {
    handle_now_playing(
        state,
        HifiNowPlayingTool {
            zone_id: zone.into(),
            extended,
        },
    )
    .await
    .unwrap()
    .structured_content
    .unwrap()
}

#[tokio::test]
async fn lyrion_now_playing_reads_only_the_requested_rooms_current_recording() {
    let config = tempfile::tempdir().unwrap();
    let _guard = ConfigGuard(std::env::var_os("UHC_CONFIG_DIR"));
    std::env::set_var("UHC_CONFIG_DIR", config.path());

    let fixture = Fixture(Arc::new(Mutex::new((Scenario::Plain, 0))));
    let server = Router::new()
        .route("/jsonrpc.js", post(replay))
        .with_state(fixture.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });

    let bus = create_bus();
    let lms = Arc::new(LmsAdapter::new(bus.clone()));
    lms.configure(address.ip().to_string(), Some(address.port()), None, None)
        .await;
    let aggregator = Arc::new(ZoneAggregator::new(bus.clone()));
    let (ready, subscribed) = tokio::sync::oneshot::channel();
    let aggregate = tokio::spawn({
        let aggregator = aggregator.clone();
        async move { aggregator.run_with_ready(ready).await }
    });
    subscribed.await.unwrap();
    let zone: Zone = serde_json::from_value(json!({
        "zone_id": ZONE, "zone_name": "Study", "state": "stopped", "source": "lms",
        "volume_control": null, "now_playing": null, "is_controllable": true,
        "is_seekable": true, "last_updated": 0, "is_play_allowed": true,
        "is_pause_allowed": false, "is_next_allowed": true, "is_previous_allowed": true,
    }))
    .unwrap();
    bus.publish(BusEvent::ZoneDiscovered { zone });
    tokio::time::timeout(Duration::from_secs(1), async {
        while aggregator.get_zone(ZONE).await.is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let instances = Arc::new(HqpInstanceManager::new_with_native_sink(
        bus.clone(),
        aggregator.clone(),
    ));
    let state = AppState::new(
        Arc::new(RoonAdapter::new_disconnected(bus.clone())),
        instances.get_default().await,
        instances.clone(),
        Arc::new(HqpZoneLinkService::new(instances)),
        lms.clone(),
        Arc::new(OpenHomeAdapter::new(bus.clone())),
        Arc::new(UPnPAdapter::new(bus.clone())),
        KnobStore::new(),
        bus.clone(),
        aggregator,
        Arc::new(AdapterCoordinator::new(bus)),
        vec![],
        Instant::now(),
        CancellationToken::new(),
    );
    state.adapter_registry.register_library("lms", lms).await;

    let basic = now(&state, ZONE, None).await;
    assert_eq!(basic, now(&state, ZONE, Some(false)).await);
    assert_eq!(basic["data"]["state"], "stopped");
    assert_eq!(basic["data"]["title"], Value::Null);
    assert_eq!(
        now(&state, "lms:02:00:00:00:00:12", Some(true)).await["refusal"]["reason"],
        "unknown_target"
    );
    assert_eq!(fixture.reads(), 0);

    let result = now(&state, ZONE, Some(true)).await;
    assert_eq!(result["outcome"], "ok");
    assert_eq!(result["scope"]["provider"], "lms");
    let data = &result["data"];
    assert_eq!(data["title"], "Ember Rising");
    assert_eq!(data["artist"], "Aurora Borealis Trio");
    assert_eq!(data["three_line"]["line3"], "Ember Light");
    assert_eq!(data["duration_seconds"], 3);
    assert_eq!(data["seek_position"], 1.5);
    assert_eq!(data["state"], "paused");
    assert_eq!(data["repeat_mode"], "one");
    assert_eq!(data["shuffle"], true);
    assert_eq!(data["is_seek_allowed"], true);
    assert_eq!(data["genres"], json!(["Jazz", "Soul"]));
    assert_eq!(data["year"], 2025);
    let credits = data["credits"].as_array().unwrap();
    assert!(credits.contains(&json!({"name":"Ada Lovelace","role":1})));
    assert!(credits.contains(&json!({"name":"Mary Lou Williams","role":2})));
    assert!(credits.contains(&json!({"name":"Aurora Borealis Trio","role":3})));
    assert_eq!(data["lyrics"], json!({"text":"First line\nSecond line"}));
    assert_eq!(data["image_key"], "923d4762640dc8f2");
    assert!(!result.to_string().contains(PRIVATE_URL));
    assert!(!result.to_string().contains(LOCAL_PATH));
    assert_eq!(fixture.reads(), 1);

    fixture.select(Scenario::Timed);
    assert_eq!(
        now(&state, ZONE, Some(true)).await["data"]["lyrics"],
        json!({"lrc":LRC})
    );
    for scenario in [Scenario::Sparse, Scenario::Oversized] {
        fixture.select(scenario);
        let data = now(&state, ZONE, Some(true)).await["data"].clone();
        assert_eq!(data["title"], "Ember Rising");
        assert!(data.get("lyrics").is_none());
        assert!(!data.to_string().contains(PRIVATE_URL));
    }

    fixture.select(Scenario::Loading);
    let result = now(&state, ZONE, Some(true)).await;
    assert_eq!(result["data"]["state"], "loading");
    assert!(result["data"].get("lyrics").is_none());
    for scenario in [Scenario::Stopped, Scenario::UnsafeTitle] {
        fixture.select(scenario);
        let result = now(&state, ZONE, Some(true)).await;
        assert_eq!(result["outcome"], "ok");
        assert!(result["data"].is_null());
        assert!(!result.to_string().contains(PRIVATE_URL));
    }
    for scenario in [Scenario::Mismatched, Scenario::BackendError] {
        fixture.select(scenario);
        let result = now(&state, ZONE, Some(true)).await;
        assert_eq!(result["refusal"]["reason"], "backend_error");
        assert!(!result.to_string().contains(PRIVATE_URL));
        assert!(!result.to_string().contains("First line"));
    }

    aggregate.abort();
    server.abort();
}
