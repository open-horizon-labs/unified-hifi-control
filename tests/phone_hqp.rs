//! Exercise the phone's JSON boundary, independent of the HTTP/MCP server.
#![cfg(feature = "standalone")]

#[allow(dead_code)]
mod mock_servers {
    pub mod hqplayer;
    pub mod lms;
    pub mod marantz;
}

use std::{sync::Arc, time::Duration};

use axum::{routing::get, Router};
use mock_servers::hqplayer::{
    model::{DaemonModel, Metadata},
    wire::{WirePolicy, WireServer},
};
use serde_json::{json, Value};
use unified_hifi_control::{
    adapters::{
        denonavr::{protocol::Description, DenonAvrAdapter},
        Startable,
    },
    config::get_config_file_path,
    devices::DeviceId,
    phone::dispatch,
    standalone::StandaloneEngine,
};

const SOURCE: &str = "lms:aa:bb:cc:dd:ee:ff";

async fn call(engine: &StandaloneEngine, request: Value) -> anyhow::Result<Value> {
    Box::pin(dispatch(engine, serde_json::from_value(request)?)).await
}

async fn rooms(engine: &StandaloneEngine) -> (Value, Value) {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let rooms = call(engine, json!({"op":"rooms"})).await.unwrap();
            let rows = rooms.as_array().unwrap();
            if let (Some(source), Some(direct)) = (
                rows.iter().find(|r| r["id"] == SOURCE),
                rows.iter().find(|r| r["provider"] == "hqplayer"),
            ) {
                return (source.clone(), direct.clone());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the production adapter loops should publish LMS and HQPlayer rooms")
}

async fn link_amplifier(
    engine: &StandaloneEngine,
    target: &str,
) -> anyhow::Result<mock_servers::marantz::MockMarantz> {
    let amp = mock_servers::marantz::MockMarantz::start().await;
    let state = engine.state();
    let driver = Arc::new(DenonAvrAdapter::new(state.bus.clone()));
    state.devices.register_driver(driver.clone()).await;
    let serial = "0006781E0AB8";
    let id = DeviceId::new("marantz", serial).unwrap();
    driver
        .attach_unit(
            &id,
            "127.0.0.1",
            amp.ports(),
            Description {
                manufacturer: "Marantz".into(),
                model: "SR6008".into(),
                friendly_name: "Study amp".into(),
                serial: Some(serial.into()),
                udn: None,
            },
        )
        .await;
    tokio::time::timeout(Duration::from_secs(2), async {
        while !state
            .aggregator
            .get_device(&id)
            .await
            .is_some_and(|d| d.volume.value.is_some())
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    state
        .devices
        .set_ceiling(id.as_str(), Some(-32.0))
        .await
        .unwrap();
    state.devices.link(target, id.as_str(), None).await.unwrap();
    Ok(amp)
}

#[tokio::test]
async fn phone_hqp_requires_a_live_exact_pair_and_observes_native_readback() -> anyhow::Result<()> {
    let directory = tempfile::tempdir()?;
    std::env::set_var("CONFIG_DIR", directory.path());
    let lms = mock_servers::lms::MockLmsServer::start().await;
    lms.add_player("aa:bb:cc:dd:ee:ff", "Study").await;
    let model = DaemonModel::verified();
    model.external_change(|s| {
        s.playback = 2;
        s.track = 3;
        s.track_id = "edition-1".into();
        s.position = 42;
        s.length = 215;
        s.metadata = Some(Metadata::sample());
    });
    let daemon = WireServer::start(Arc::new(model.clone()), WirePolicy::default()).await;
    let web = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let web_port = web.local_addr()?.port();
    let profile = model.clone();
    let app = Router::new().route(
        "/config/profile/load",
        get(|| async {
            r#"<select name="profile"><option value="[default]">Base</option><option value="Default">Listening room</option></select>"#
        })
        .post(move |body: String| async move {
            assert_eq!(body, "profile=Default");
            profile.external_change(|s| s.active_configuration = "Default".into());
        }),
    );
    let web_task = tokio::spawn(async move { axum::serve(web, app).await.unwrap() });
    let mut config = json!({
        "lms":true, "lmsHost":"127.0.0.1", "lmsPort":lms.addr().port(),
        "hqplayer":true, "hqpHost":"127.0.0.1", "hqpPort":daemon.addr().port(),
        "hqpWebPort":web_port, "hqpUsername":"test", "hqpPassword":"private-test-value"
    });
    let engine = StandaloneEngine::start(serde_json::from_value(config.clone())?).await?;
    let (source, direct) = rooms(&engine).await;
    let target = direct["id"].as_str().unwrap();
    assert!(target.starts_with("hqplayer:"));
    assert_eq!(direct["hqpTarget"], target);
    assert!(source.get("hqpTarget").is_none());
    let set = json!({"op":"hqpSet", "room":SOURCE, "target":target, "setting":"convolution", "value":"true"});
    let link = json!({"op":"hqpLink", "room":SOURCE, "target":null, "instance":target});
    assert!(call(&engine, set.clone()).await.is_err());
    assert!(call(
        &engine,
        json!({"op":"hqpLink", "room":SOURCE, "target":null, "instance":"hqplayer:unknown"})
    )
    .await
    .is_err());
    call(&engine, link.clone()).await?;
    assert_eq!(rooms(&engine).await.0["hqpTarget"], target);
    assert!(
        call(&engine, link.clone()).await.is_err(),
        "stale link edit"
    );
    let mut wrong = set.clone();
    wrong["target"] = json!("hqplayer:unknown");
    assert!(call(&engine, wrong).await.is_err());
    assert_eq!(model.request_count("SetConvolution"), 0);
    model.arm(|f| f.accept_but_ignore.push("SetConvolution".into()));
    assert!(
        call(&engine, set.clone()).await.is_err(),
        "OK without a matching readback is not success"
    );
    model.arm(|f| f.accept_but_ignore.clear());
    call(&engine, set.clone()).await?;
    assert!(model.state().convolution);
    let status = json!({"op":"hqpStatus", "room":SOURCE, "target":target});
    let observed = call(&engine, status.clone()).await?;
    assert_eq!(observed["status"]["connected"], true);
    let options = &observed["status"]["options"];
    assert_eq!(options["convolution"], true);
    assert!(options["filterNx"]["choices"].is_array());
    assert_eq!(observed["room"]["id"], target);
    assert_eq!(observed["room"]["volume"], -23.5);
    assert_eq!(observed["room"]["canSeek"], true);
    assert_eq!(observed["canPrevious"], true);
    assert_eq!(observed["muted"], false);
    call(
        &engine,
        json!({"op":"control", "room":SOURCE, "action":"play"}),
    )
    .await?;
    assert!(lms
        .write_commands("aa:bb:cc:dd:ee:ff")
        .await
        .iter()
        .any(|c| c.first().is_some_and(|a| a == "play")));
    assert_eq!(model.request_count("Play"), 0);
    let control = |action: &str, value: Value| json!({"op":"hqpControl", "room":SOURCE, "target":target, "action":action, "value":value});
    call(&engine, control("pause", Value::Null)).await?;
    assert_eq!(model.state().playback, 1);
    call(&engine, control("play_pause", Value::Null)).await?;
    assert_eq!(model.state().playback, 2);
    // Same title and running time, but a different recording. Neither the
    // ordinary deck nor the paired panel may seek across this change.
    let current = &observed["room"]["current"];
    assert!(current["artworkKey"].is_string());
    let mut stale = current.clone();
    stale["artworkKey"] = json!("another-edition");
    let mut seek = control("seek", json!(61));
    seek["track"] = stale.clone();
    let ordinary = |track: &Value| json!({"op":"control", "room":target, "action":{"seek":{"seconds":62,"track":track}}});
    for request in [seek.clone(), ordinary(&stale)] {
        let error = call(&engine, request).await.unwrap_err();
        assert!(error.to_string().contains("track changed"), "{error}");
    }
    assert_eq!(model.request_count("Seek"), 0);
    seek["track"] = current.clone();
    call(&engine, seek).await?;
    assert_eq!(model.state().position, 61);
    call(&engine, ordinary(current)).await?;
    assert_eq!(model.state().position, 62);
    assert!(call(&engine, control("volume_set", Value::Null))
        .await
        .is_err());
    call(&engine, control("volume_down", json!(0.5))).await?;
    assert_eq!(model.state().volume_db, -24.0);
    call(&engine, control("mute", Value::Null)).await?;
    let muted = call(&engine, status.clone()).await?;
    assert_eq!(muted["muted"], true);
    assert_eq!(muted["room"]["volume"], muted["room"]["volumeMin"]);
    // Ordinary room gain is amplifier-owned. The separate HQPlayer gain must
    // use its own bounds without writing the amplifier or changing its ceiling.
    let amp = link_amplifier(&engine, target).await?;
    assert_eq!(rooms(&engine).await.1["volumeMax"], -32.0);
    call(&engine, control("volume_set", json!(-28.5))).await?;
    assert_eq!(model.state().volume_db, -28.5);
    assert_eq!(
        call(&engine, status.clone()).await?["room"]["volume"],
        -28.5
    );
    assert_eq!(rooms(&engine).await.1["volumeMax"], -32.0);
    assert!(amp.snapshot().await.writes().is_empty());
    let profiles = json!({"op":"hqpProfiles", "room":SOURCE, "target":target});
    // [default] is the unnamed base. A *named* Default is a loadable profile.
    assert_eq!(call(&engine, profiles.clone()).await?, json!(["Default"]));
    call(
        &engine,
        json!({"op":"hqpLoad", "room":SOURCE, "target":target, "profile":"Default"}),
    )
    .await?;
    assert_eq!(
        call(&engine, status.clone()).await?["status"]["active_profile"],
        "Default"
    );
    assert!(call(
        &engine,
        json!({"op":"hqpLink", "room":SOURCE, "target":target})
    )
    .await
    .is_err());
    assert!(call(
        &engine,
        json!({"op":"hqpLink", "room":SOURCE, "target":"hqplayer:old", "instance":null})
    )
    .await
    .is_err());
    assert_eq!(rooms(&engine).await.0["hqpTarget"], target);
    call(
        &engine,
        json!({"op":"hqpLink", "room":SOURCE, "target":target, "instance":null}),
    )
    .await?;
    assert!(rooms(&engine).await.0.get("hqpTarget").is_none());
    assert!(call(&engine, status).await.is_err());
    let disable = json!({"op":"hqpSet", "room":SOURCE, "target":target, "setting":"convolution", "value":"false"});
    assert!(call(&engine, disable).await.is_err());
    assert!(model.state().convolution);
    call(&engine, json!({"op":"hqpSet", "room":target, "target":target, "setting":"convolution", "value":"false"})).await?;
    assert!(!model.state().convolution);
    call(&engine, link).await?;
    engine.shutdown().await;
    let file = get_config_file_path("hqp-config.json");
    assert!(
        !file.exists(),
        "phone session credentials must not be persisted"
    );

    // Legacy server config must never fill missing Keychain credentials, even on restore.
    std::fs::create_dir_all(file.parent().unwrap())?;
    std::fs::write(&file, json!({"host":"localhost", "port":daemon.addr().port(), "web_port":web_port, "username":"old", "password":"old"}).to_string())?;
    config["hqpUsername"] = json!("");
    config["hqpPassword"] = json!("");
    let restored = StandaloneEngine::start(serde_json::from_value(config.clone())?).await?;
    assert_eq!(rooms(&restored).await.0["hqpTarget"], target);
    assert!(call(&restored, profiles).await.is_err());
    restored.state().hqp_instances.stop().await;
    assert!(call(&restored, set.clone()).await.is_err());
    assert!(!model.state().convolution);
    restored.shutdown().await;

    let replacement = WireServer::start(Arc::new(model.clone()), WirePolicy::default()).await;
    config["hqpPort"] = json!(replacement.addr().port());
    let switched = StandaloneEngine::start(serde_json::from_value(config)?).await?;
    let (source, direct) = rooms(&switched).await;
    assert_ne!(direct["id"], target);
    assert!(
        source.get("hqpTarget").is_none(),
        "never retarget a saved pair"
    );
    assert!(call(&switched, set).await.is_err());
    assert!(!model.state().convolution);
    switched.shutdown().await;
    web_task.abort();
    Ok(())
}
