//! One test owns the process environment; no other test shares the temporary binding.
#![cfg(all(unix, feature = "server"))]

use std::{os::unix::fs::PermissionsExt, sync::Arc, time::Instant};

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    middleware::from_fn_with_state,
    routing::post,
    Router,
};
use base64::Engine;
use ed25519_dalek::SigningKey;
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
    api::{controller_auth, hiphi_pairing, AppState},
    bus::create_bus,
    coordinator::AdapterCoordinator,
    knobs::KnobStore,
};

async fn state() -> AppState {
    let bus = create_bus();
    let aggregator = Arc::new(ZoneAggregator::new(bus.clone()));
    let instances = Arc::new(HqpInstanceManager::new_with_native_sink(
        bus.clone(),
        aggregator.clone(),
    ));
    AppState::new(
        Arc::new(RoonAdapter::new_disconnected(bus.clone())),
        instances.get_default().await,
        instances.clone(),
        Arc::new(HqpZoneLinkService::new(instances)),
        Arc::new(LmsAdapter::new(bus.clone())),
        Arc::new(OpenHomeAdapter::new(bus.clone())),
        Arc::new(UPnPAdapter::new(bus.clone())),
        KnobStore::new(),
        bus.clone(),
        aggregator,
        Arc::new(AdapterCoordinator::new(bus)),
        vec![],
        Instant::now(),
        CancellationToken::new(),
    )
}

fn issuer(seed: u8) -> Value {
    let key = SigningKey::from_bytes(&[seed; 32]).verifying_key();
    json!({"version": 1, "keys": [{
        "kid": format!("issuer-{seed}"),
        "key": base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(key.to_bytes())
    }]})
}

#[tokio::test]
async fn reset_requires_controller_consent_and_the_current_installation() {
    let dir = tempfile::tempdir().unwrap();
    std::env::set_var("UHC_CONFIG_DIR", dir.path());
    std::env::set_var("UHC_DATA_DIR", dir.path());
    std::env::remove_var("UHC_HIPHI_RELAY_URL");
    std::env::set_var("UHC_REQUIRE_CONTROLLER_AUTH", "1");
    std::env::set_var("UHC_BOOTSTRAP_TOKEN", "test-bootstrap");
    let installation_id = "11111111-1111-4111-8111-111111111111";
    let binding = dir.path().join("hiphi.env");
    let contents = format!(
        "UHC_HIPHI_RELAY_URL=wss://cloud.invalid/v1/relay/connect\n\
         UHC_HIPHI_INSTALLATION_ID={installation_id}\n\
         UHC_HIPHI_SESSION_ISSUER_KEYS={}\n\
         UHC_HIPHI_COMMAND_ISSUER_KEYS={}\n",
        issuer(41),
        issuer(42)
    );
    std::fs::write(&binding, &contents).unwrap();
    std::fs::set_permissions(&binding, std::fs::Permissions::from_mode(0o600)).unwrap();

    let state = state().await;
    let auth = state.controller_auth.clone();
    let (session, csrf, _) = auth.bootstrap("test-bootstrap").await.unwrap();
    let app = Router::new()
        .route("/api/hiphi/pairing/reset", post(hiphi_pairing::reset))
        .layer(from_fn_with_state(auth, controller_auth::middleware))
        .with_state(state);
    let cookie = format!("uhc_controller={session}");
    let send = |body: Value, session: &str, token: &str, origin: &str| {
        app.clone().oneshot(
            Request::post("/api/hiphi/pairing/reset")
                .header("content-type", "application/json")
                .header("host", "localhost")
                .header("origin", origin)
                .header("cookie", session)
                .header("x-uhc-csrf-token", token)
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
    };
    let valid = json!({"installation_id": installation_id});
    let local = "http://localhost";
    for (session, token, origin, expected) in [
        ("", csrf.as_str(), local, StatusCode::UNAUTHORIZED),
        (cookie.as_str(), "", local, StatusCode::FORBIDDEN),
        (
            cookie.as_str(),
            csrf.as_str(),
            "https://other.invalid",
            StatusCode::FORBIDDEN,
        ),
    ] {
        let response = send(valid.clone(), session, token, origin).await.unwrap();
        assert_eq!(response.status(), expected);
    }
    for invalid in [
        json!({}),
        json!({"installation_id": installation_id, "force": true}),
    ] {
        let response = send(invalid, &cookie, &csrf, local).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
    let stale = json!({"installation_id": "22222222-2222-4222-8222-222222222222"});
    let response = send(stale, &cookie, &csrf, local).await.unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let message = std::str::from_utf8(&body).unwrap();
    assert!(!message.contains(installation_id));
    assert!(!message.contains(dir.path().to_str().unwrap()));
    assert_eq!(std::fs::read_to_string(&binding).unwrap(), contents);

    let response = send(valid, &cookie, &csrf, local).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap(),
        json!({
            "paired": false, "installation_id": null, "connector_state": "unconfigured",
            "pause_reason": null, "can_resume": false
        })
    );
    assert!(!binding.exists());
}
