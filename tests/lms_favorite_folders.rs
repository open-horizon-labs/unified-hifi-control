//! Collection consumers against a synthetic Lyrion XMLBrowser peer. Row flags,
//! count and IDs follow the Lyrion 9.1.2 captures in `fixtures/lms` and #403;
//! nested IDs are positional (`<session>.<parent>.<child>`) per XMLBrowser.pm.
use std::{
    ffi::OsString,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{extract::State, routing::post, Json, Router};
use serde_json::{json, Value};
use tokio::{net::TcpListener, task::JoinHandle};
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
    mcp::{
        collection_locations::{CollectionLocation, CollectionLocationStore, CollectionStep},
        tools::{collections::handle_collections, library::handle_play_ref},
    },
};

const PLAYER: &str = "02:00:00:00:00:01";
const ZONE: &str = "lms:02:00:00:00:00:01";
const FOLDER: &str = "Night: \"sets\"";
const STREAM: &str = "http://example.test/downtempo.m3u";
const TRACK: &str = "db:track.titlesearch=FIRST LIGHT";
const TRACK_FILE: &str = "file:///library/First%20Light.flac";

#[derive(Default)]
struct Lyrion {
    session: u32,
    favorites_moved: bool,
    duplicate_folders: bool,
    no_favorites: bool,
    plugin_failed: bool,
    queued_urls: Vec<String>,
}

fn folder(name: &str) -> Value {
    json!({"name":name,"hasitems":"1","isaudio":0,"image":"html/images/favorites.png"})
}

fn audio(name: &str, url: &str) -> Value {
    json!({"name":name,"type":"audio","hasitems":0,"isaudio":"1","url":url})
}

fn error() -> Json<Value> {
    Json(json!({"error":{"message":"unexpected player, command or expired menu"}}))
}

async fn rpc(State(lyrion): State<Arc<Mutex<Lyrion>>>, Json(body): Json<Value>) -> Json<Value> {
    let player = &body["params"][0];
    let cmd = &body["params"][1];
    let verb = cmd[0].as_str().unwrap();
    let mut lms = lyrion.lock().unwrap();
    let result = match (verb, cmd[1].as_str()) {
        ("serverstatus", _) => return Json(json!({"result":{}})),
        ("favorites", Some("exists")) if player == "" => {
            let exists = !lms.no_favorites && matches!(cmd[2].as_str(), Some(STREAM | TRACK));
            json!({"exists": u8::from(exists)})
        }
        ("songinfo", _) if player == "" && cmd[3] == format!("url:{TRACK}") => {
            json!({"songinfo_loop":[{"id":17},{"url":TRACK_FILE}]})
        }
        ("titles", _) if player == "" && cmd[3] == "search:FIRST LIGHT" => {
            json!({"count":1,"titles_loop":[{"id":17,"title":"First Light"}]})
        }
        ("playlistcontrol", Some("cmd:add")) if player == PLAYER && cmd[2] == "track_id:17" => {
            lms.queued_urls.push(TRACK.to_owned());
            json!({})
        }
        ("status", _) if player == PLAYER => {
            let tracks = lms.queued_urls.len();
            let row = cmd[1]
                .as_u64()
                .and_then(|index| lms.queued_urls.get(index as usize))
                .map(|url| {
                    if url == TRACK {
                        json!({"id":17,"url":TRACK_FILE})
                    } else {
                        json!({"url":url})
                    }
                });
            json!({"playlist_tracks":tracks,"playlist_cur_index":0,"playlist_loop":row.into_iter().collect::<Vec<_>>()})
        }
        ("playlist", Some("add")) if player == PLAYER => {
            lms.queued_urls.push(cmd[2].as_str().unwrap().into());
            return Json(json!({"result":{}}));
        }
        ("playlist", Some("insert")) if player == PLAYER => {
            let next = lms.queued_urls.len().min(1);
            lms.queued_urls
                .insert(next, cmd[2].as_str().unwrap().into());
            json!({})
        }
        ("radios", _) if player == PLAYER => {
            let menus = [json!({"name":"My Presets","cmd":"presets","type":"xmlbrowser"})];
            let offset = cmd[1].as_u64().unwrap() as usize;
            let limit = cmd[2].as_u64().unwrap() as usize;
            assert!((1..=50).contains(&limit));
            json!({"count":menus.len(),"radioss_loop":menus.iter().skip(offset).take(limit).collect::<Vec<_>>()})
        }
        ("favorites" | "presets", Some("items")) => {
            assert_eq!(player, if verb == "favorites" { "" } else { PLAYER });
            let offset = cmd[2].as_u64().unwrap() as usize;
            let limit = cmd[3].as_u64().unwrap() as usize;
            assert!(
                (1..=50).contains(&limit),
                "every feed read must be bounded: {cmd}"
            );
            let flags = &cmd.as_array().unwrap()[4..];
            let item_id = flags
                .iter()
                .filter_map(Value::as_str)
                .find_map(|part| part.strip_prefix("item_id:"));
            let want_url = flags.iter().any(|flag| flag == "want_url:1");
            if lms.plugin_failed && verb == "presets" && item_id.is_some() {
                return Json(
                    json!({"result":{"networkerror":"plugin could not retrieve a feed","count":0}}),
                );
            }
            let parent = match item_id {
                Some(id) => id.to_owned(),
                None => {
                    lms.session += 1;
                    format!("{:08x}", lms.session)
                }
            };
            let positional_path = item_id
                .and_then(|id| id.split_once('.'))
                .map(|(_, path)| path);
            // The Favorites plugin rebuilds its OPML, so a stale ID can address
            // the new item at its old index. Remote XMLBrowser feeds use their
            // cached session. Model the expired-radio case by rejecting old IDs.
            if verb == "presets" && !parent.starts_with(&format!("{:08x}", lms.session)) {
                return error();
            }
            let rows = match (verb, positional_path) {
                ("favorites", None) if lms.no_favorites => vec![],
                ("favorites", None) => {
                    let label =
                        json!({"name":"Local selections","type":"text","hasitems":0,"isaudio":0});
                    let mut root = if lms.favorites_moved {
                        let mut rows = vec![label; 51];
                        rows[1] = folder("Unrelated");
                        rows.push(folder(FOLDER));
                        rows
                    } else {
                        vec![label, folder(FOLDER), folder("Unrelated")]
                    };
                    if lms.duplicate_folders {
                        root.push(folder(FOLDER));
                    }
                    root
                }
                ("favorites", Some("51")) if lms.favorites_moved => {
                    vec![folder("Saved stations"), audio("First Light", TRACK)]
                }
                ("favorites", Some("1")) if !lms.favorites_moved => {
                    vec![folder("Saved stations"), audio("First Light", TRACK)]
                }
                ("favorites", Some("51.0")) if lms.favorites_moved => {
                    vec![audio("Downtempo", STREAM)]
                }
                ("favorites", Some("1.0")) if !lms.favorites_moved => {
                    vec![audio("Downtempo", STREAM)]
                }
                ("favorites", Some("1" | "2")) => {
                    vec![audio("Wrong station", "http://example.test/wrong")]
                }
                ("presets", None) => vec![json!({
                    "name":"Local favorites","type":"link","hasitems":1,"isaudio":0,
                    "url":"http://example.test/Browse.ashx?id=hidden",
                })],
                ("presets", Some("0")) => vec![audio("Downtempo", STREAM)],
                _ => return error(),
            };
            let count = rows.len();
            if count == 0 || offset >= count {
                json!({"count": count.to_string()})
            } else {
                let page = rows
                    .into_iter()
                    .enumerate()
                    .skip(offset)
                    .take(limit)
                    .map(|(index, mut row)| {
                        row["id"] = json!(format!("{parent}.{index}"));
                        if !want_url {
                            row.as_object_mut().unwrap().remove("url");
                        }
                        row
                    })
                    .collect::<Vec<_>>();
                json!({"count":count.to_string(),"loop_loop":page})
            }
        }
        _ => return error(),
    };
    Json(json!({"result":result}))
}

struct Harness {
    app: AppState,
    lyrion: Arc<Mutex<Lyrion>>,
    tasks: [JoinHandle<()>; 2],
    old_config: Option<OsString>,
    _config: tempfile::TempDir,
}

impl Harness {
    async fn start() -> Self {
        let config = tempfile::tempdir().unwrap();
        let old_config = std::env::var_os("UHC_CONFIG_DIR");
        std::env::set_var("UHC_CONFIG_DIR", config.path());
        let lyrion = Arc::new(Mutex::new(Lyrion::default()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = Router::new()
            .route("/jsonrpc.js", post(rpc))
            .with_state(lyrion.clone());
        let server_task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let bus = create_bus();
        let lms = Arc::new(LmsAdapter::new(bus.clone()));
        lms.configure(addr.ip().to_string(), Some(addr.port()), None, None)
            .await;
        let hqp_instances = Arc::new(HqpInstanceManager::new(bus.clone()));
        let aggregator = Arc::new(ZoneAggregator::new(bus.clone()));
        let app = AppState::new(
            Arc::new(RoonAdapter::new_disconnected(bus.clone())),
            hqp_instances.get_default().await,
            hqp_instances.clone(),
            Arc::new(HqpZoneLinkService::new(hqp_instances)),
            lms.clone(),
            Arc::new(OpenHomeAdapter::new(bus.clone())),
            Arc::new(UPnPAdapter::new(bus.clone())),
            KnobStore::new(),
            bus.clone(),
            aggregator.clone(),
            Arc::new(AdapterCoordinator::new(bus.clone())),
            vec![],
            Instant::now(),
            CancellationToken::new(),
        );
        app.adapter_registry.register_library("lms", lms).await;
        let (ready, started) = tokio::sync::oneshot::channel();
        let aggregator_task = tokio::spawn({
            let aggregator = aggregator.clone();
            async move { aggregator.run_with_ready(ready).await }
        });
        let harness = Self {
            app,
            lyrion,
            tasks: [server_task, aggregator_task],
            old_config,
            _config: config,
        };
        started.await.unwrap();
        bus.publish(BusEvent::ZoneDiscovered {
            zone: Zone {
                zone_id: ZONE.into(),
                zone_name: "Listening Room".into(),
                state: PlaybackState::Stopped,
                volume_control: None,
                now_playing: None,
                source: "lms".into(),
                is_controllable: true,
                is_seekable: false,
                last_updated: 0,
                is_play_allowed: true,
                is_pause_allowed: false,
                is_next_allowed: false,
                is_previous_allowed: false,
            },
        });
        tokio::time::timeout(Duration::from_secs(1), async {
            while aggregator.get_zone(ZONE).await.is_none() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        harness
    }

    async fn call(&self, mut args: Value) -> Value {
        if args.get("zone_id").is_none() {
            args["zone_id"] = json!(ZONE);
        }
        handle_collections(&self.app, serde_json::from_value(args).unwrap())
            .await
            .unwrap()
            .structured_content
            .unwrap()
    }

    async fn page(&self, args: Value) -> Value {
        let result = self.call(args).await;
        assert_eq!(result["outcome"], "ok", "{result}");
        result["data"].clone()
    }

    async fn play(&self, action: &str, reference: &Value) {
        let result = handle_play_ref(
            &self.app,
            serde_json::from_value(json!({
                "zone_id":ZONE,"action":action,"ref":reference,
            }))
            .unwrap(),
        )
        .await
        .unwrap()
        .structured_content
        .unwrap();
        assert_eq!(result["outcome"], "accepted", "{result}");
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        match &self.old_config {
            Some(previous) => std::env::set_var("UHC_CONFIG_DIR", previous),
            None => std::env::remove_var("UHC_CONFIG_DIR"),
        }
    }
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn favorites_are_paged_and_nested_locations_survive_reorder_and_restart() {
    let mut h = Harness::start().await;
    let page = h.page(json!({"action":"favorites","limit":1})).await;
    assert_eq!(page["items"], json!([]));
    assert_eq!(
        page["next_offset"], 1,
        "unclickable label still occupies a native offset"
    );
    let page = h
        .page(json!({"action":"favorites","limit":1,"offset":page["next_offset"]}))
        .await;
    let row = &page["items"][0];
    assert_eq!(row["title"], FOLDER);
    assert!(row.get("ref").is_none());
    assert!(row["location"].as_str().unwrap().starts_with("loc_"));
    assert!(row["path"].as_str().unwrap().starts_with("ref_"));
    assert!(row["image"]
        .as_str()
        .unwrap()
        .starts_with("/api/collections/image?ref="));

    let child = h
        .page(json!({"action":"favorites","path":row["path"],"limit":1}))
        .await;
    assert_eq!(child["breadcrumbs"][0]["location"], row["location"]);
    assert_eq!(child["next_offset"], 1);
    let deeper = child["items"][0]["location"].clone();
    let track = h
        .page(json!({"action":"browse","location":row["location"],"offset":1}))
        .await;
    assert_eq!(track["items"][0]["title"], "First Light");
    assert!(!track.to_string().contains(TRACK));
    assert!(track.get("next_offset").is_none());
    h.play("queue", &track["items"][0]["ref"]).await;

    h.lyrion.lock().unwrap().favorites_moved = true;
    h.app.collection_locations = CollectionLocationStore::default();
    h.app.mcp_refs = Default::default();
    let station = h.page(json!({"action":"browse","location":deeper})).await;
    assert_eq!(station["items"][0]["title"], "Downtempo");
    assert_eq!(station["breadcrumbs"][1]["title"], "Saved stations");
    assert!(!station.to_string().contains(STREAM));
    h.play("next", &station["items"][0]["ref"]).await;
    assert_eq!(h.lyrion.lock().unwrap().queued_urls, [TRACK, STREAM]);

    h.lyrion.lock().unwrap().duplicate_folders = true;
    let ambiguous = h.call(json!({"action":"browse","location":deeper})).await;
    assert_eq!(
        ambiguous["outcome"], "error",
        "must not choose a duplicate: {ambiguous}"
    );
    h.lyrion.lock().unwrap().no_favorites = true;
    let missing = h.call(json!({"action":"browse","location":deeper})).await;
    assert_eq!(
        missing["outcome"], "error",
        "an old folder cannot redirect to the new occupant"
    );
    let empty = h.page(json!({"action":"favorites"})).await;
    assert_eq!(empty["items"], json!([]));
    assert!(empty.get("next_offset").is_none());
}

#[tokio::test]
#[serial_test::serial(uhc_config_dir)]
async fn radio_preset_folders_use_the_player_and_rewalk_expired_xmlbrowser_sessions() {
    let h = Harness::start().await;
    let root = h
        .page(json!({"action":"favorites","media_type":"radio","limit":500}))
        .await;
    assert_eq!(root["items"][0]["title"], "My Presets");
    let presets = h
        .page(json!({"action":"browse","location":root["items"][0]["location"]}))
        .await;
    let folder = &presets["items"][0];
    assert_eq!(folder["title"], "Local favorites");
    assert!(
        folder.get("ref").is_none(),
        "an OPML browse URL cannot be queued"
    );
    assert!(!presets.to_string().contains("Browse.ashx"));
    h.lyrion.lock().unwrap().session += 100;
    let station = h
        .page(json!({"action":"favorites","media_type":"radio","location":folder["location"]}))
        .await;
    assert_eq!(station["items"][0]["title"], "Downtempo");
    h.play("queue", &station["items"][0]["ref"]).await;
    assert_eq!(h.lyrion.lock().unwrap().queued_urls, [STREAM]);

    let legacy = h
        .app
        .collection_locations
        .mint(CollectionLocation::Lms {
            steps: vec![
                CollectionStep::new("My Presets", "radio:presets"),
                CollectionStep::new("Local favorites", "radio:presets:00000001.0"),
            ],
        })
        .unwrap();
    let reopened = h.page(json!({"action":"browse","location":legacy})).await;
    assert_eq!(reopened["items"][0]["title"], "Downtempo");

    let forged = h
        .call(json!({"action":"browse","path":"presets:00000001.0"}))
        .await;
    assert_eq!(forged["outcome"], "invalid");
    let other_zone = h.call(json!({"action":"browse","location":folder["location"],"zone_id":"lms:02:00:00:00:00:02"})).await;
    assert_eq!(other_zone["outcome"], "invalid");
    h.lyrion.lock().unwrap().plugin_failed = true;
    let offline = h
        .call(json!({"action":"browse","location":folder["location"]}))
        .await;
    assert_eq!(
        offline["outcome"], "error",
        "plugin failure is not an empty folder"
    );
}
