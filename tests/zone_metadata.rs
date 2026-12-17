#![cfg(feature = "server")]

use std::{fs, sync::Arc, time::Instant};

use axum::{
    body::{to_bytes, Body},
    http::{header, Method, Request, StatusCode},
    middleware::from_fn_with_state,
    routing::{get as get_route, post, put as put_route},
    Router,
};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;
use unified_hifi_control::{
    adapters::{
        hqplayer::{HqpInstanceManager, HqpZoneLinkService},
        lms::LmsAdapter,
        openhome::OpenHomeAdapter,
        roon::RoonAdapter,
        upnp::UPnPAdapter,
    },
    aggregator::ZoneAggregator,
    api::{self, controller_auth, zone_metadata, AppState},
    bus::create_bus,
    coordinator::AdapterCoordinator,
    knobs::KnobStore,
};

const ROON: &str = "/api/zones/roon:00:11:22:33:44:55/metadata";
const LMS: &str = "/api/zones/lms:00:11:22:33:44:55/metadata";
const SETTINGS: &str = "/api/settings";

async fn app() -> (Router, controller_auth::ControllerAuthState) {
    let bus = create_bus();
    let instances = Arc::new(HqpInstanceManager::new(bus.clone()));
    let state = AppState::new(
        Arc::new(RoonAdapter::new_disconnected(bus.clone())),
        instances.get_default().await,
        instances.clone(),
        Arc::new(HqpZoneLinkService::new(instances)),
        Arc::new(LmsAdapter::new(bus.clone())),
        Arc::new(OpenHomeAdapter::new(bus.clone())),
        Arc::new(UPnPAdapter::new(bus.clone())),
        KnobStore::new(),
        bus.clone(),
        Arc::new(ZoneAggregator::new(bus.clone())),
        Arc::new(AdapterCoordinator::new(bus)),
        vec![],
        Instant::now(),
        CancellationToken::new(),
    );
    let auth = state.controller_auth.clone();
    let router = Router::new()
        .route(
            "/api/zones/{zone_id}/metadata",
            get_route(zone_metadata::get_handler),
        )
        .route(
            "/api/zones/{zone_id}/metadata",
            put_route(zone_metadata::put_handler),
        )
        .route(SETTINGS, get_route(api::api_settings_get_handler))
        .route(SETTINGS, post(api::api_settings_post_handler))
        .route("/api/zones/name", post(api::zone_name_post))
        .layer(from_fn_with_state(
            auth.clone(),
            controller_auth::middleware,
        ))
        .with_state(state);
    (router, auth)
}

async fn request(
    app: &Router,
    method: Method,
    path: &str,
    body: Option<Value>,
    headers: &[(&str, &str)],
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    let req = match body {
        Some(body) => req
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string())),
        None => req.body(Body::empty()),
    }
    .unwrap();
    let response = app.clone().oneshot(req).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 16384).await.unwrap();
    let body = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, body)
}

async fn get(app: &Router, path: &str) -> (StatusCode, Value) {
    request(app, Method::GET, path, None, &[]).await
}

async fn put(app: &Router, path: &str, metadata: Value) -> (StatusCode, Value) {
    request(
        app,
        Method::PUT,
        path,
        Some(json!({"metadata": metadata})),
        &[],
    )
    .await
}

fn roon(metadata: Value) -> (StatusCode, Value) {
    (
        StatusCode::OK,
        json!({"zone_id": "roon:00:11:22:33:44:55", "metadata": metadata}),
    )
}

fn lms(metadata: Value) -> (StatusCode, Value) {
    (
        StatusCode::OK,
        json!({"zone_id": "lms:00:11:22:33:44:55", "metadata": metadata}),
    )
}

// The environment gates and config location are process-global. Keep these scenarios in
// one test executable with a single test and an isolated config/data directory.
#[tokio::test]
async fn room_metadata_http_contract() {
    let config = tempfile::tempdir().unwrap();
    std::env::set_var("UHC_CONFIG_DIR", config.path());
    std::env::set_var("UHC_DATA_DIR", config.path());
    std::env::set_var("UHC_BOOTSTRAP_TOKEN", "zone-metadata-test");
    std::env::remove_var("UHC_REQUIRE_CONTROLLER_AUTH");
    std::env::remove_var("LMS_UNIFIEDHIFI_STARTED");
    let (app, auth) = app().await;
    let dir = config.path().join("unified-hifi");
    let settings_path = dir.join("app-settings.json");

    assert_eq!(get(&app, ROON).await, roon(json!({})));
    assert!(!settings_path.exists(), "GET must not create settings");
    let defaults = get(&app, SETTINGS).await;
    assert_eq!(
        put(&app, ROON, json!({"listening": "Window"})).await,
        roon(json!({"listening": "Window"}))
    );
    assert_eq!(get(&app, SETTINGS).await, defaults);
    fs::remove_file(&settings_path).unwrap();

    // Only write the new field, even when starting from a pre-v4 settings file.
    let legacy = json!({
        "adapters": {"roon": false},
        "hideKnobsPage": true,
        "hiddenZones": ["roon:another"],
        "zoneNames": {"lms:retired": "Old room"},
        "future_preference": {"keep": true}
    });
    fs::write(config.path().join("app-settings.json"), legacy.to_string()).unwrap();
    let original = json!({"equipment": "Vacuum tubes", "listening position": "Window"});
    let other = json!({"treatment": "Curtains"});
    assert_eq!(
        put(&app, ROON, original.clone()).await,
        roon(original.clone())
    );
    let mut stored: Value = serde_json::from_slice(&fs::read(&settings_path).unwrap()).unwrap();
    stored.as_object_mut().unwrap().remove("zone_metadata");
    assert_eq!(stored, legacy);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&settings_path).unwrap().permissions().mode() & 0o077,
            0
        );
    }
    assert_eq!(get(&app, LMS).await, lms(json!({})));
    assert_eq!(put(&app, LMS, other.clone()).await, lms(other.clone()));
    assert_eq!(get(&app, ROON).await, roon(original));

    // Bulk settings still persist ordinary changes but neither return nor accept private data.
    let replacement = json!({"listening": "By the door"});
    assert_eq!(
        put(&app, ROON, replacement.clone()).await,
        roon(replacement.clone())
    );
    let (status, mut settings) = get(&app, SETTINGS).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(settings["hide_knobs_page"], true);
    assert!(settings.get("zone_metadata").is_none());
    settings["hide_knobs_page"] = json!(false);
    settings["zone_metadata"] = json!({"roon:00:11:22:33:44:55": {"injected": "must not apply"}});
    let saved = request(&app, Method::POST, SETTINGS, Some(settings), &[]).await;
    assert_eq!(saved, (StatusCode::OK, json!({"ok": true})));
    let (_, settings) = get(&app, SETTINGS).await;
    assert_eq!(settings["hide_knobs_page"], false);
    assert!(settings.get("zone_metadata").is_none());
    let (status, _) = request(
        &app,
        Method::POST,
        "/api/zones/name",
        Some(json!({"zone_id": "lms:retired", "name": "Renamed room"})),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(get(&app, ROON).await, roon(replacement));
    assert_eq!(get(&app, LMS).await, lms(other.clone()));
    assert_eq!(put(&app, ROON, json!({})).await, roon(json!({})));
    assert_eq!(get(&app, ROON).await, roon(json!({})));
    assert_eq!(get(&app, LMS).await, lms(other.clone()));
    assert_eq!(
        get(&app, SETTINGS).await.1["zone_names"]["lms:retired"],
        "Renamed room"
    );

    for id in ["offline", "room:offline", "roon:", "%20roon:offline"] {
        let path = format!("/api/zones/{id}/metadata");
        assert_eq!(get(&app, &path).await.0, StatusCode::BAD_REQUEST, "{id}");
        assert_eq!(
            put(&app, &path, json!({})).await.0,
            StatusCode::BAD_REQUEST,
            "{id}"
        );
    }
    for key in ["", " padded", "padded ", "\u{2003}"] {
        let metadata = json!({(key): "value"});
        assert_eq!(
            put(&app, LMS, metadata).await.0,
            StatusCode::BAD_REQUEST,
            "{key:?}"
        );
    }
    for body in [
        json!({}),
        json!({"equipment": "unwrapped"}),
        json!([{}]),
        json!({"metadata": {}, "zone_id": "roon:other"}),
        json!({"metadata": {"equipment": ["not flat"]}}),
        json!({"metadata": {"equipment": 42}}),
        json!({"metadata": null}),
    ] {
        assert!(
            request(&app, Method::PUT, LMS, Some(body.clone()), &[])
                .await
                .0
                .is_client_error(),
            "accepted invalid PUT body {body}"
        );
    }
    assert_eq!(get(&app, LMS).await, lms(other));

    // {"x":"..."} is eight bytes before the value. Test compact UTF-8 with a JSON escape.
    let limit = json!({"x": format!("{}\n", "é".repeat(2043))});
    let oversized = json!({"x": format!("{}\na", "é".repeat(2043))});
    assert_eq!(put(&app, ROON, limit.clone()).await, roon(limit.clone()));
    assert_eq!(put(&app, ROON, oversized).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(get(&app, ROON).await, roon(limit.clone()));

    // With owner auth on, reads need a session and writes additionally need same-origin CSRF.
    std::env::set_var("UHC_REQUIRE_CONTROLLER_AUTH", "1");
    assert_eq!(get(&app, ROON).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(put(&app, ROON, json!({})).await.0, StatusCode::UNAUTHORIZED);
    let (session, csrf, _) = auth.bootstrap("zone-metadata-test").await.unwrap();
    let cookie = format!("uhc_controller={session}");
    let session_headers = [("cookie", cookie.as_str())];
    assert_eq!(
        request(&app, Method::GET, ROON, None, &session_headers).await,
        roon(limit)
    );
    for (origin, csrf_token) in [
        ("https://elsewhere.test", csrf.as_str()),
        ("https://uhc.test", "wrong"),
    ] {
        let headers = [
            session_headers[0],
            ("host", "uhc.test"),
            ("origin", origin),
            ("x-uhc-csrf-token", csrf_token),
        ];
        assert_eq!(
            request(
                &app,
                Method::PUT,
                ROON,
                Some(json!({"metadata": {}})),
                &headers
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
    }
    let headers = [
        session_headers[0],
        ("host", "uhc.test"),
        ("origin", "https://uhc.test"),
        ("x-uhc-csrf-token", csrf.as_str()),
    ];
    assert_eq!(
        request(
            &app,
            Method::PUT,
            ROON,
            Some(json!({"metadata": {}})),
            &headers
        )
        .await,
        roon(json!({}))
    );
    std::env::remove_var("UHC_REQUIRE_CONTROLLER_AUTH");

    // Storage errors are not indistinguishable from absent metadata and don't wipe the file.
    for corrupt in [
        "{broken",
        r#"{"zone_metadata":null}"#,
        r#"{"zone_metadata":{"roon:other":{"x":1}}}"#,
    ] {
        fs::write(&settings_path, corrupt).unwrap();
        assert_eq!(get(&app, ROON).await.0, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            put(&app, ROON, json!({"x": "y"})).await.0,
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(fs::read_to_string(&settings_path).unwrap(), corrupt);
    }
    let blocked = config.path().join("blocked");
    fs::write(&blocked, "not a directory").unwrap();
    std::env::set_var("UHC_CONFIG_DIR", &blocked);
    assert_eq!(
        put(&app, ROON, json!({"x": "y"})).await.0,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(fs::read_to_string(&blocked).unwrap(), "not a directory");
}
