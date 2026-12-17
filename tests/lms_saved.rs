//! The same saved-playlist commands go through the existing HTTP and MCP inputs.
use std::{
    ffi::OsString,
    sync::{Arc, Mutex},
    time::Instant,
};

use axum::{extract::State, http::StatusCode, routing::post, Json, Router};
use serde_json::{json, Value};
use tokio::task::JoinHandle;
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
    api::{browse::playlist_handler, AppState},
    bus::{create_bus, BusEvent, PlaybackState, Zone},
    coordinator::AdapterCoordinator,
    knobs::KnobStore,
    music_actions::playlist::handle_playlist,
};

const PLAYER: &str = "02:00:00:00:00:01";
const OTHER_PLAYER: &str = "02:00:00:00:00:02";
const ZONE: &str = "lms:02:00:00:00:00:01";
const OTHER_ZONE: &str = "lms:02:00:00:00:00:02";

struct List {
    id: u32,
    name: String,
    url: String,
    remote: bool,
    tracks: Vec<u32>,
}

struct Library {
    lists: Vec<List>,
    configured: bool,
    other_player_playlist: Option<u32>,
    ignore_writes: bool,
    writes: usize,
}

fn tagged<'a>(cmd: &'a [Value], prefix: &str) -> Option<&'a str> {
    cmd.iter()
        .filter_map(Value::as_str)
        .find_map(|p| p.strip_prefix(prefix))
}

fn range(cmd: &[Value], position: usize) -> (usize, usize) {
    let start = cmd[position].as_u64().unwrap() as usize;
    let limit = cmd[position + 1].as_u64().unwrap() as usize;
    assert!(limit <= 100, "unbounded LMS query: {cmd:?}");
    (start, limit)
}

async fn rpc(State(state): State<Arc<Mutex<Library>>>, Json(body): Json<Value>) -> Json<Value> {
    let player = &body["params"][0];
    let cmd = body["params"][1].as_array().unwrap();
    let verb = cmd[0].as_str().unwrap();
    if verb != "status" {
        assert_eq!(
            player, "",
            "saved playlists belong to the server, not one player"
        );
    }
    let mut db = state.lock().unwrap();
    let id = || tagged(cmd, "playlist_id:").unwrap().parse::<u32>().unwrap();
    let result = match (verb, cmd[1].as_str()) {
        ("playlists", None) => {
            let (start, limit) = range(cmd, 1);
            let selected: Vec<_> = db
                .lists
                .iter()
                .filter(|p| {
                    tagged(cmd, "search:")
                        .is_none_or(|q| p.name.to_lowercase().contains(&q.to_lowercase()))
                })
                .collect();
            assert!(tagged(cmd, "tags:").is_some_and(|t| t.contains('u') && t.contains('x')));
            if start >= selected.len() || limit == 0 {
                json!({}) // playlistsQuery emits neither count nor loop for an invalid window.
            } else {
                let rows: Vec<_> = selected.iter().skip(start).take(limit).map(|p| json!({
                    "id":p.id.to_string(), "playlist":p.name, "url":p.url, "remote":u32::from(p.remote),
                })).collect();
                json!({"count": selected.len().to_string(), "playlists_loop":rows})
            }
        }
        ("playlists", Some("tracks")) => {
            let (start, limit) = range(cmd, 2);
            let Some(list) = db.lists.iter().find(|p| p.id == id()) else {
                return Json(json!({"result":{"count":0}}));
            };
            let rows: Vec<_> = list.tracks.iter().enumerate().skip(start).take(limit).map(|(index, track)| json!({
                "playlist index":if index % 2 == 0 { json!(index.to_string()) } else { json!(index) },
                "id":track, "title":format!("Track {track}"), "album":"Set", "artist":format!("Artist {track}"),
                "url":format!("file:///music/{track}.flac"),
            })).collect();
            json!({"__playlistTitle":list.name, "count":list.tracks.len().to_string(), "playlisttracks_loop":rows})
        }
        ("genres", None) => {
            assert_eq!(range(cmd, 1), (0, 1));
            json!({"count":"2","genres_loop":[{"id":"3","genre":"Jazz"}]})
        }
        ("pref", Some("playlistdir")) => {
            assert_eq!(cmd[2], "?");
            json!({"_p2": if db.configured { "/saved" } else { "" }})
        }
        ("players", None) => {
            assert!(range(cmd, 1).1 >= 2);
            json!({"count":"2", "players_loop":[{"playerid":PLAYER},{"playerid":OTHER_PLAYER}]})
        }
        ("status", None) => {
            assert_eq!(range(cmd, 1), (0, 0));
            assert!(player == PLAYER || player == OTHER_PLAYER);
            let mut value = json!({"mode":"stop","playlist_tracks":"0"});
            if let Some(id) = db.other_player_playlist.filter(|_| player == OTHER_PLAYER) {
                value["playlist_id"] = json!(id.to_string());
            }
            value
        }
        ("playlists", Some("edit" | "new" | "delete")) => {
            db.writes += 1;
            match cmd[1].as_str().unwrap() {
                "new" => {
                    let name = tagged(cmd, "name:").unwrap();
                    if db.lists.iter().any(|p| p.name.eq_ignore_ascii_case(name)) {
                        return Json(json!({"result":{"overwritten_playlist_id":7}}));
                    }
                    if !db.ignore_writes {
                        db.lists.push(List {
                            id: 99,
                            name: name.into(),
                            url: format!("file:///saved/{}.m3u", name.replace(' ', "%20")),
                            remote: false,
                            tracks: vec![],
                        });
                    }
                    json!({"playlist_id":"99"})
                }
                "delete" => {
                    if !db.ignore_writes {
                        db.lists.retain(|p| p.id != id());
                    }
                    json!({})
                }
                "edit" => {
                    if !db.ignore_writes {
                        let tracks =
                            &mut db.lists.iter_mut().find(|p| p.id == id()).unwrap().tracks;
                        let from = tagged(cmd, "index:").unwrap().parse::<usize>().unwrap();
                        let track = tracks.remove(from);
                        if tagged(cmd, "cmd:") == Some("move") {
                            let to = tagged(cmd, "toindex:").unwrap().parse::<usize>().unwrap();
                            tracks.insert(to, track);
                        } else {
                            assert_eq!(tagged(cmd, "cmd:"), Some("delete"));
                        }
                    }
                    json!({})
                }
                _ => unreachable!(),
            }
        }
        _ => panic!("unexpected LMS command {cmd:?}"),
    };
    Json(json!({"result":result}))
}

struct Harness {
    state: AppState,
    db: Arc<Mutex<Library>>,
    tasks: [JoinHandle<()>; 2],
    _config: tempfile::TempDir,
    old_config: Option<OsString>,
}

impl Harness {
    async fn start() -> Self {
        let config = tempfile::tempdir().unwrap();
        let old_config = std::env::var_os("UHC_CONFIG_DIR");
        std::env::set_var("UHC_CONFIG_DIR", config.path());
        let db = Arc::new(Mutex::new(Library {
            configured: true,
            ignore_writes: false,
            other_player_playlist: None,
            writes: 0,
            lists: vec![
                List {
                    id: 7,
                    name: "Opening Set".into(),
                    url: "file:///saved/Opening%20Set.m3u".into(),
                    remote: false,
                    tracks: vec![11, 22, 33, 44, 55],
                },
                List {
                    id: 8,
                    name: "External Set".into(),
                    url: "https://private.invalid/list?secret=not-public".into(),
                    remote: true,
                    tracks: vec![22],
                },
            ],
        }));
        let app = Router::new()
            .route("/jsonrpc.js", post(rpc))
            .with_state(db.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let peer = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let bus = create_bus();
        let lms = Arc::new(LmsAdapter::new(bus.clone()));
        lms.configure(addr.ip().to_string(), Some(addr.port()), None, None)
            .await;
        let instances = Arc::new(HqpInstanceManager::new(bus.clone()));
        let aggregator = Arc::new(ZoneAggregator::new(bus.clone()));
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
            aggregator.clone(),
            Arc::new(AdapterCoordinator::new(bus.clone())),
            Vec::new(),
            Instant::now(),
            CancellationToken::new(),
        );
        state.adapter_registry.register_library("lms", lms).await;
        let (ready, started) = tokio::sync::oneshot::channel();
        let aggregate = tokio::spawn({
            let aggregator = aggregator.clone();
            async move { aggregator.run_with_ready(ready).await }
        });
        let h = Self {
            state,
            db,
            tasks: [peer, aggregate],
            _config: config,
            old_config,
        };
        started.await.unwrap();
        for zone_id in [ZONE, OTHER_ZONE] {
            bus.publish(BusEvent::ZoneDiscovered {
                zone: Zone {
                    zone_id: zone_id.into(),
                    zone_name: "Room".into(),
                    state: PlaybackState::Stopped,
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
            tokio::time::timeout(std::time::Duration::from_secs(1), async {
                while aggregator.get_zone(zone_id).await.is_none() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
        }
        h
    }

    async fn call(&self, action: &str, mut fields: Value) -> Value {
        fields["action"] = json!(action);
        if fields.get("zone_id").is_none() {
            fields["zone_id"] = json!(ZONE);
        }
        handle_playlist(&self.state, serde_json::from_value(fields).unwrap())
            .await
            .unwrap()
            .structured_content
            .unwrap()
    }

    async fn opening(&self) -> Value {
        self.call("list", json!({"profile_id":"server", "kind":"Plain"}))
            .await["data"]["playlists"][0]["playlist_ref"]
            .clone()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
        match &self.old_config {
            Some(previous) => std::env::set_var("UHC_CONFIG_DIR", previous),
            None => std::env::remove_var("UHC_CONFIG_DIR"),
        }
    }
}

#[tokio::test]
#[serial_test::serial]
async fn playlists_page_and_align_tracks_without_leaking_urls_or_confusing_profiles() {
    let h = Harness::start().await;
    let args =
        json!({"zone_id":ZONE, "action":"list", "profile_id":"server", "offset":1, "limit":1});
    let (status, Json(http)) = playlist_handler(
        State(h.state.clone()),
        Json(serde_json::from_value(args).unwrap()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let mcp = h
        .call(
            "list",
            json!({"profile_id":"server", "offset":1, "limit":1}),
        )
        .await;
    assert_eq!(mcp["data"]["total"], http["data"]["total"]);
    assert_eq!(http["data"]["total"], 2);
    assert_eq!(mcp["data"]["playlists"][0]["name"], "External Set");
    assert_eq!(http["data"]["playlists"][0]["kind"], "External");
    assert!(!http.to_string().contains("not-public"));
    assert_eq!(
        h.call("list", json!({"profile_id":"roon-listener"})).await["outcome"],
        "invalid"
    );
    assert_eq!(
        h.call("list", json!({"offset":20})).await["data"]["total"],
        2
    );
    let genres = h.call("genres", json!({"limit":1})).await;
    assert_eq!(genres["data"]["items"][0]["name"], "Jazz");
    let p = h.opening().await;
    assert!(p.as_str().is_some());
    let page = h
        .call("items", json!({"playlist_ref":p,"offset":1,"limit":2}))
        .await;
    assert_eq!(page["data"]["total"], 5);
    let row = &page["data"]["items"][0];
    assert_eq!(row["offset"], 1);
    assert_eq!(row["row"]["title"], "Track 22");
    assert_eq!(row["row"]["artist"], "Artist 22");
    assert!(row["item_ref"].is_string());
    let artists = h
        .call(
            "artists",
            json!({"playlist_ref":p,"titles":["Track 33","missing"],"max_tracks":5}),
        )
        .await;
    assert_eq!(artists["data"]["artists"], json!(["Artist 33", null]));
    assert_eq!(
        h.call("get", json!({"zone_id":OTHER_ZONE,"playlist_ref":p}))
            .await["outcome"],
        "invalid"
    );
    assert_eq!(
        h.call("create_smart", json!({"name":"Dynamic","focus":{}}))
            .await["outcome"],
        "unsupported"
    );
    h.db.lock().unwrap().lists[0].tracks = (1..=250).collect();
    let page = h
        .call("items", json!({"playlist_ref":p, "offset":120, "limit":2}))
        .await;
    assert_eq!(page["data"]["total"], 250);
    assert_eq!(page["data"]["items"][1]["row"]["title"], "Track 122");
}

fn position(page: &Value, i: usize) -> Value {
    let row = &page["data"]["items"][i];
    json!({"offset":row["offset"], "item_ref":row["item_ref"]})
}

#[tokio::test]
#[serial_test::serial]
async fn saved_edits_refuse_stale_or_misplaced_rows_and_confirm_exact_order() {
    let h = Harness::start().await;
    let p = h.opening().await;
    let page = h.call("items", json!({"playlist_ref":p})).await;
    h.db.lock().unwrap().lists[0].tracks.swap(2, 3); // Same count, selected rows and anchor still match.
    let moving = json!({"playlist_ref":p, "count":5, "items":[position(&page,0),position(&page,1)], "placement":"after", "relative":position(&page,4)});
    assert_ne!(
        h.call("move_items", moving).await["data"]["status"],
        "confirmed"
    );
    assert_eq!(h.db.lock().unwrap().writes, 0);
    let page = h.call("items", json!({"playlist_ref":p})).await;
    let changed = h.call("move_items", json!({"playlist_ref":p, "count":5, "items":[position(&page,0),position(&page,1)], "placement":"after", "relative":position(&page,4)})).await;
    assert_eq!(changed["data"]["status"], "confirmed", "{changed}");
    assert_eq!(h.db.lock().unwrap().lists[0].tracks, [44, 33, 55, 11, 22]);
    let page = h.call("items", json!({"playlist_ref":p})).await;
    let mut wrong = position(&page, 0);
    wrong["offset"] = json!(1);
    assert_eq!(
        h.call(
            "remove_items",
            json!({"playlist_ref":p,"count":5,"items":[wrong]})
        )
        .await["outcome"],
        "invalid"
    );
    h.db.lock().unwrap().ignore_writes = true;
    let result = h
        .call(
            "remove_items",
            json!({"playlist_ref":p,"count":5,"items":[position(&page,0)]}),
        )
        .await;
    assert_eq!(result["outcome"], "error", "{result}");
    assert_eq!(h.db.lock().unwrap().lists[0].tracks, [44, 33, 55, 11, 22]);

    h.db.lock().unwrap().ignore_writes = false;
    let result = h
        .call(
            "remove_items",
            json!({"playlist_ref":p,"count":5,"items":[position(&page,1),position(&page,3)]}),
        )
        .await;
    assert_eq!(result["data"]["status"], "confirmed", "{result}");
    assert_eq!(h.db.lock().unwrap().lists[0].tracks, [44, 55, 22]);
}

#[tokio::test]
#[serial_test::serial]
async fn create_and_delete_check_config_identity_and_other_players() {
    let h = Harness::start().await;
    h.db.lock().unwrap().configured = false;
    assert_ne!(
        h.call("create", json!({"name":"Test Set"})).await["data"]["status"],
        "confirmed"
    );
    assert_eq!(h.db.lock().unwrap().writes, 0);
    h.db.lock().unwrap().configured = true;
    let result = h.call("create", json!({"name":"Test Set"})).await;
    assert_eq!(result["data"]["status"], "confirmed", "{result}");
    assert_eq!(result["data"]["playlist"]["name"], "Test Set");
    assert_ne!(
        h.call("create", json!({"name":"Test Set"})).await["data"]["status"],
        "confirmed"
    );
    assert_eq!(h.db.lock().unwrap().writes, 1);
    let p = h.opening().await;
    let get = h.call("get", json!({"playlist_ref":p})).await;
    let p = &get["data"]["playlist_ref"];
    assert!(p.is_string(), "{get}");
    h.db.lock().unwrap().other_player_playlist = Some(7);
    let result = h
        .call("delete", json!({"playlist_ref":p,"kind":"Plain"}))
        .await;
    assert_ne!(result["data"]["status"], "confirmed");
    assert_eq!(h.db.lock().unwrap().writes, 1);
    h.db.lock().unwrap().other_player_playlist = None;
    h.db.lock().unwrap().lists[0].tracks.swap(0, 1);
    let result = h
        .call("delete", json!({"playlist_ref":p,"kind":"Plain"}))
        .await;
    assert_ne!(result["data"]["status"], "confirmed");
    assert_eq!(h.db.lock().unwrap().writes, 1);
    h.db.lock().unwrap().lists[0].tracks.swap(0, 1);
    let result = h
        .call("delete", json!({"playlist_ref":p,"kind":"Plain"}))
        .await;
    assert_eq!(result["data"]["status"], "confirmed", "{result}");
    assert_eq!(
        h.call("get", json!({"playlist_ref":p})).await["outcome"],
        "error"
    );
}
