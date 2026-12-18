#![cfg(feature = "server")]

use axum::{extract::State, http::StatusCode, routing::post, Json, Router};
use serde_json::{json, Value};
use std::{
    sync::{Arc, LazyLock},
    time::Instant,
};
use tokio::{net::TcpListener, sync::Mutex, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use unified_hifi_control::{
    adapters::{
        hqplayer::{HqpInstanceManager, HqpZoneLinkService},
        lms::{LmsAdapter, LmsPlayTarget, LmsSearchResultType},
        openhome::OpenHomeAdapter,
        roon::RoonAdapter,
        upnp::UPnPAdapter,
    },
    aggregator::ZoneAggregator,
    api::{
        browse::{collections_handler, favorites_handler, play_ref_handler},
        AppState,
    },
    bus::{
        create_bus,
        runtime::{
            ProjectionCommitter, ProjectionEntry, ProjectionKind, ProjectionPayload,
            ProjectionSource, ProjectionUpdate,
        },
        PlaybackState, Zone,
    },
    coordinator::AdapterCoordinator,
    knobs::KnobStore,
    mcp::refs::RefTarget,
    music_actions::domains::handle_favorites,
};

const PLAYER: &str = "02:00:00:00:00:01";
const ZONE: &str = "lms:02:00:00:00:00:01";
const TRACK: &str = "file:///library/Private%20Path/Opening.flac";
const LEGACY_TRACK: &str = "db:track.titlesearch=OPENING";
const ALBUM: &str = "db:album.title=Greatest%20Hits&contributor.name=Aurora%20Fields";
const EDITION: &str = "db:album.title=Greatest%20Hits&contributor.name=Cosmic%20Drift";
const LEGACY_ALBUM: &str = "db:album.title=Greatest%20Hits";
const STATION: &str = "https://radio.example.test/live?token=private";

#[derive(Default)]
struct Lyrion {
    favorites: Vec<(String, String)>,
    queued: Option<String>,
    ignore_writes: bool,
    remove_interloper: bool,
    dispatch_count: usize,
    duplicate_edition: bool,
    single_edition: bool,
    #[cfg(feature = "standalone")]
    current: Option<Value>,
}

async fn replay(
    State(server): State<Arc<Mutex<Lyrion>>>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let mut server = server.lock().await;
    server.dispatch_count += 1;
    let cmd = body["params"][1].as_array().unwrap();
    let text = |index: usize| cmd.get(index).and_then(Value::as_str).unwrap_or_default();
    let tag = |name: &str| {
        cmd.iter()
            .filter_map(Value::as_str)
            .find_map(|word| word.strip_prefix(name))
    };
    let position = |index: usize| cmd[index].as_u64().unwrap() as usize;
    let result = match (text(0), text(1)) {
        ("songinfo", _)
            if tag("track_id:") == Some("17")
                || matches!(tag("url:"), Some(TRACK | LEGACY_TRACK)) =>
        {
            assert_eq!(tag("tags:"), Some("u"));
            json!({"songinfo_loop":[{"id":"17"},{"title":"Opening"},{"url":TRACK}]})
        }
        ("titles", _) if tag("search:") == Some("OPENING") => {
            json!({"count":1,"titles_loop":[{"id":17,"title":"Opening"}]})
        }
        ("albums", _) => {
            let mut rows = vec![
                json!({"id":1,"album":"Greatest Hits","artist":"Aurora Fields","favorites_url":ALBUM}),
                json!({"id":"4","album":"Greatest Hits","artist":"Cosmic Drift","favorites_url":EDITION}),
            ];
            if server.duplicate_edition {
                rows.push(json!({"id":5,"album":"Greatest Hits","artist":"Aurora Fields","favorites_url":ALBUM}));
            }
            if server.single_edition {
                rows.truncate(1);
            }
            assert!(position(2) <= 50);
            if let Some(id) = tag("album_id:") {
                rows.retain(|row| {
                    row["id"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| row["id"].to_string())
                        == id
                });
            } else {
                assert_eq!(tag("search:"), Some("Greatest Hits"));
            }
            json!({"count":rows.len(),"albums_loop":rows})
        }
        ("favorites", "exists") => {
            match server.favorites.iter().position(|(_, url)| url == text(2)) {
                Some(i) => json!({"exists":"1","index":i.to_string()}),
                None => json!({"exists":0}),
            }
        }
        ("favorites", "add") => {
            if !server.ignore_writes {
                server.favorites.push((
                    tag("title:").unwrap().to_owned(),
                    tag("url:").unwrap().to_owned(),
                ));
            }
            json!({"count":1})
        }
        ("favorites", "delete") if !server.ignore_writes => {
            // A simultaneous edit has invalidated every previously read position.
            if server.remove_interloper {
                server
                    .favorites
                    .insert(0, ("Unrelated".to_owned(), STATION.to_owned()));
            }
            if let Some(index) = tag("item_id:") {
                server.favorites.remove(index.parse::<usize>().unwrap());
            } else if let Some(url) = tag("url:") {
                if let Some(index) = server
                    .favorites
                    .iter()
                    .position(|(_, candidate)| candidate == url)
                {
                    server.favorites.remove(index);
                }
            }
            json!({})
        }
        ("favorites", "delete") => json!({}),
        ("favorites", "items") => {
            assert_eq!(tag("want_url:"), Some("1"));
            assert!(position(3) <= 50);
            let items: Vec<_> = server.favorites.iter().enumerate().skip(position(2)).take(position(3))
                .map(|(i, (name, url))| json!({"id":format!("a1b2c3d4.{i}"),"name":name,"url":url,"type":"audio","isaudio":1,"hasitems":0}))
                .collect();
            json!({"count":server.favorites.len().to_string(),"loop_loop":items})
        }
        ("playlist", "play") => {
            assert_eq!(body["params"][0], PLAYER);
            if !server.ignore_writes {
                server.queued = Some(text(2).to_owned());
            }
            json!({})
        }
        #[cfg(feature = "standalone")]
        ("status", "-") if server.current.is_some() => {
            assert_eq!(body["params"][0], PLAYER);
            assert_eq!(position(2), 1);
            json!({"mode":"play","player_connected":1,"playlist_cur_index":"7",
                   "playlist_loop":[server.current.as_ref().unwrap()]})
        }
        ("status", _) => match &server.queued {
            Some(url) => {
                json!({"mode":"play","playlist_tracks":"1","playlist_cur_index":"0","playlist_loop":[{"url":url}]})
            }
            None => json!({"mode":"stop","playlist_tracks":"0"}),
        },
        _ => return (StatusCode::BAD_REQUEST, Json(json!({"unexpected":cmd}))),
    };
    (StatusCode::OK, Json(json!({"result":result})))
}

struct Harness {
    app: AppState,
    server: Arc<Mutex<Lyrion>>,
    task: JoinHandle<()>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Harness {
    async fn start() -> Self {
        static CONFIG: LazyLock<tempfile::TempDir> = LazyLock::new(|| {
            let dir = tempfile::tempdir().unwrap();
            std::env::set_var("UHC_CONFIG_DIR", dir.path());
            dir
        });
        LazyLock::force(&CONFIG);
        let server = Arc::new(Mutex::new(Lyrion::default()));
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = Router::new()
            .route("/jsonrpc.js", post(replay))
            .with_state(server.clone());
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let bus = create_bus();
        let lms = Arc::new(LmsAdapter::new(bus.clone()));
        lms.configure(addr.ip().to_string(), Some(addr.port()), None, None)
            .await;
        let hqp = Arc::new(HqpInstanceManager::new(bus.clone()));
        let aggregator = Arc::new(ZoneAggregator::new(bus.clone()));
        aggregator
            .commit_projection(ProjectionUpdate {
                source: ProjectionSource {
                    adapter: "lms".into(),
                    instance: None,
                    epoch: 1,
                },
                sequence: 1,
                kind: ProjectionKind::Snapshot,
                caused_by: None,
                entries: vec![ProjectionEntry {
                    key: format!("zone:{ZONE}"),
                    payload: ProjectionPayload::Zone(Box::new(Zone {
                        zone_id: ZONE.into(),
                        zone_name: "Study".into(),
                        state: PlaybackState::Stopped,
                        volume_control: None,
                        now_playing: None,
                        source: "lms".into(),
                        is_controllable: true,
                        is_seekable: true,
                        last_updated: 0,
                        is_play_allowed: true,
                        is_pause_allowed: false,
                        is_next_allowed: false,
                        is_previous_allowed: false,
                    })),
                }],
            })
            .await;
        let app = AppState::new(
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
            vec![],
            Instant::now(),
            CancellationToken::new(),
        );
        app.adapter_registry.register_library("lms", lms).await;
        Self { app, server, task }
    }

    async fn reference(&self, kind: LmsSearchResultType, id: i64, title: &str) -> String {
        self.app
            .mcp_refs
            .mint(RefTarget::Lms {
                target: LmsPlayTarget::Library { kind, id },
                title: title.into(),
            })
            .await
    }

    async fn http(&self, params: Value) -> Value {
        let (status, Json(body)) = favorites_handler(
            State(self.app.clone()),
            Json(serde_json::from_value(params).unwrap()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        body
    }
}

#[cfg(feature = "standalone")]
#[tokio::test]
async fn current_favorite_checks_the_live_slot_and_library_file_before_changing_lyrion() {
    let h = Harness::start().await;
    let row = json!({"playlist index":7,"id":"17","title":"Opening","artist":"Trio",
                     "album":"Blue","url":TRACK,"duration":175.5});
    let registry = &h.app.adapter_registry;
    let favorite = |enabled: Option<bool>| async move {
        registry
            .library_content(
                "lms",
                "current_favorite",
                &json!({
                    "zone_id":ZONE,"enabled":enabled,
                    "track":{"title":"Opening","artist":"Trio","album":"Blue","duration":175.5}
                }),
            )
            .await
    };
    for (key, wrong) in [
        ("playlist index", json!(0)),
        ("url", json!(STATION)),
        ("url", json!("file:///elsewhere.flac")),
        ("id", json!(null)),
        ("artist", json!("Other")),
        ("album", json!("Deluxe")),
        ("duration", json!(100)),
    ] {
        let mut changed = row.clone();
        changed[key] = wrong;
        h.server.lock().await.current = Some(changed);
        let err = favorite(Some(true)).await.unwrap_err().to_string();
        assert!(!err.contains("://"));
        assert!(h.server.lock().await.favorites.is_empty());
    }
    h.server.lock().await.current = Some(row);
    assert_eq!(favorite(None).await.unwrap()["favorite"], false);
    for _ in 0..2 {
        let receipt = favorite(Some(true)).await.unwrap();
        assert_eq!(receipt["status"], "confirmed");
        assert_eq!(receipt["favorite"], true);
        assert!(!receipt.to_string().contains(TRACK));
    }
    assert_eq!(
        h.server.lock().await.favorites,
        [("Opening".to_owned(), TRACK.to_owned())]
    );
    h.server.lock().await.ignore_writes = true;
    assert!(favorite(Some(false)).await.is_err());
    h.server.lock().await.ignore_writes = false;
    assert_eq!(favorite(Some(false)).await.unwrap()["favorite"], false);
    assert!(h.server.lock().await.favorites.is_empty());
}

#[tokio::test]
async fn track_favorites_are_idempotent_and_remove_the_intended_url_despite_reordering() {
    let h = Harness::start().await;
    let token = h.reference(LmsSearchResultType::Track, 17, "Opening").await;
    let args = |action| json!({"zone_id":ZONE,"action":action,"profile_id":"server","ref":token});
    let out = h.http(args("status")).await;
    assert_eq!(out["data"]["favorite"], false, "{out}");
    for _ in 0..2 {
        let out = h.http(args("add")).await;
        assert_eq!(out["outcome"], "accepted", "{out}");
        assert_eq!(out["data"]["status"], "confirmed");
        assert_eq!(out["data"]["favorite"], true);
        assert_eq!(out["data"]["item_ref"], token);
        assert!(!out.to_string().contains("Private%20Path"));
    }
    {
        let mut server = h.server.lock().await;
        assert_eq!(server.favorites, [("Opening".to_owned(), TRACK.to_owned())]);
        server.remove_interloper = true;
    }
    let out = h.http(args("remove")).await;
    assert_eq!(out["data"]["favorite"], false, "{out}");
    assert_eq!(
        h.server.lock().await.favorites,
        [("Unrelated".to_owned(), STATION.to_owned())]
    );
}

#[tokio::test]
async fn legacy_track_favorite_does_not_get_added_again_and_silent_delete_is_not_confirmed() {
    let h = Harness::start().await;
    h.server.lock().await.favorites = vec![("Legacy name".to_owned(), LEGACY_TRACK.to_owned())];
    let token = h.reference(LmsSearchResultType::Track, 17, "Opening").await;
    let args = |action| json!({"zone_id":ZONE,"action":action,"profile_id":"server","ref":token});
    let out = h.http(args("add")).await;
    assert_eq!(out["data"]["favorite"], true, "{out}");
    assert_eq!(
        h.server.lock().await.favorites,
        [("Legacy name".to_owned(), LEGACY_TRACK.to_owned())]
    );
    h.server.lock().await.ignore_writes = true;
    let out = h.http(args("remove")).await;
    assert_eq!(out["outcome"], "error", "{out}");
    let out = h.http(args("status")).await;
    assert_eq!(out["data"]["favorite"], true, "{out}");
}

#[tokio::test]
async fn album_pages_mint_usable_refs_and_do_not_count_tracks_or_ambiguous_editions() {
    let h = Harness::start().await;
    let token = h
        .reference(LmsSearchResultType::Album, 4, "Greatest Hits")
        .await;
    let args = |action| json!({"zone_id":ZONE,"action":action,"profile_id":"server","ref":token});
    h.server.lock().await.favorites = vec![
        ("Opening".into(), TRACK.into()),
        ("A custom label".into(), ALBUM.into()),
        ("Radio".into(), STATION.into()),
    ];
    let added = h.http(args("add")).await;
    assert_eq!(added["data"]["favorite"], true, "{added}");
    let list = |offset| json!({"zone_id":ZONE,"action":"albums","profile_id":"server","offset":offset,"limit":1});
    let first = h.http(list(0)).await;
    assert_eq!(first["data"]["total"], 2, "{first}");
    assert_eq!(first["data"]["items"][0]["Artist"], "Aurora Fields");
    let payload = handle_favorites(&h.app, serde_json::from_value(list(1)).unwrap())
        .await
        .unwrap()
        .structured_content
        .unwrap();
    assert_eq!(payload["data"]["offset"], 1);
    let row = &payload["data"]["items"][0];
    assert_eq!(row["Artist"], "Cosmic Drift");
    let status = h
        .http(json!({"zone_id":ZONE,"action":"status","profile_id":"server","ref":row["item_ref"]}))
        .await;
    assert_eq!(status["data"]["favorite"], true, "{status}");
    assert!(!payload.to_string().contains("contributor.name="));
    h.server.lock().await.duplicate_edition = true;
    let ambiguous = h.http(list(0)).await;
    assert_eq!(ambiguous["data"]["total"], 1, "{ambiguous}");
    assert_eq!(ambiguous["data"]["items"][0]["Artist"], "Cosmic Drift");
    let collision = h
        .reference(LmsSearchResultType::Album, 5, "Greatest Hits")
        .await;
    let refused = h
        .http(json!({"zone_id":ZONE,"action":"remove","profile_id":"server","ref":collision}))
        .await;
    assert_eq!(refused["outcome"], "error", "{refused}");
    assert!(h
        .server
        .lock()
        .await
        .favorites
        .iter()
        .any(|(_, url)| url == ALBUM));
}

#[tokio::test]
async fn a_verified_title_only_album_favorite_round_trips_without_adding_a_duplicate() {
    let h = Harness::start().await;
    {
        let mut server = h.server.lock().await;
        server.single_edition = true;
        server.favorites = vec![("Legacy name".to_owned(), LEGACY_ALBUM.to_owned())];
    }
    let list = h
        .http(json!({"zone_id":ZONE,"action":"albums","profile_id":"server"}))
        .await;
    let token = list["data"]["items"][0]["item_ref"].as_str().unwrap();
    let args = |action| json!({"zone_id":ZONE,"action":action,"profile_id":"server","ref":token});
    let out = h.http(args("add")).await;
    assert_eq!(out["data"]["favorite"], true, "{out}");
    assert_eq!(
        h.server.lock().await.favorites,
        [("Legacy name".to_owned(), LEGACY_ALBUM.to_owned())]
    );
    let out = h.http(args("remove")).await;
    assert_eq!(out["data"]["favorite"], false, "{out}");
    assert!(h.server.lock().await.favorites.is_empty());
}

#[tokio::test]
async fn unknown_zones_other_profiles_and_raw_urls_cannot_mutate_and_missing_readback_is_error() {
    let h = Harness::start().await;
    let token = h.reference(LmsSearchResultType::Track, 17, "Opening").await;
    for (zone, profile, token, parameter) in [
        (ZONE, "a-roon-listener", token.as_str(), "profile_id"),
        ("lms:unknown", "server", token.as_str(), "zone_id"),
        (ZONE, "server", TRACK, "ref"),
    ] {
        let out = h
            .http(json!({"zone_id":zone,"action":"add","profile_id":profile,"ref":token}))
            .await;
        assert_eq!(out["refusal"]["parameter"], parameter, "{out}");
        assert!(!out.to_string().contains("Private%20Path"));
    }
    assert_eq!(h.server.lock().await.dispatch_count, 0);
    h.server.lock().await.ignore_writes = true;
    let out = h
        .http(json!({"zone_id":ZONE,"action":"add","profile_id":"server","ref":token}))
        .await;
    assert_eq!(out["outcome"], "error", "{out}");
    assert!(!out.to_string().contains("Private%20Path"));
}

#[tokio::test]
async fn collection_refs_revalidate_membership_and_queued_identity_without_exposing_the_url() {
    let h = Harness::start().await;
    h.server.lock().await.favorites = vec![
        ("Invalid".into(), "file:relative/path".into()),
        ("Station".into(), STATION.into()),
    ];
    let page = |offset| {
        Json(
            serde_json::from_value(
                json!({"zone_id":ZONE,"action":"favorites","limit":1,"offset":offset}),
            )
            .unwrap(),
        )
    };
    let (_, Json(first)) = collections_handler(State(h.app.clone()), page(0)).await;
    assert_eq!(first["data"]["items"], json!([]), "{first}");
    assert_eq!(first["data"]["next_offset"], 1, "{first}");
    let (_, Json(page)) = collections_handler(State(h.app.clone()), page(1)).await;
    assert_eq!(page["data"]["items"].as_array().unwrap().len(), 1, "{page}");
    assert!(!page.to_string().contains("private"));
    let token = page["data"]["items"][0]["ref"].as_str().unwrap();
    let args = || {
        Json(serde_json::from_value(json!({"zone_id":ZONE,"action":"play","ref":token})).unwrap())
    };
    h.server.lock().await.ignore_writes = true;
    let (_, Json(failed)) = play_ref_handler(State(h.app.clone()), args()).await;
    assert_eq!(failed["outcome"], "error", "{failed}");
    h.server.lock().await.ignore_writes = false;
    let (_, Json(played)) = play_ref_handler(State(h.app.clone()), args()).await;
    assert_eq!(played["outcome"], "accepted", "{played}");
    assert_eq!(h.server.lock().await.queued.as_deref(), Some(STATION));
    {
        let mut server = h.server.lock().await;
        server.favorites.remove(1);
        server.queued = Some("unrelated".into());
    }
    let (_, Json(stale)) = play_ref_handler(State(h.app.clone()), args()).await;
    assert_eq!(stale["outcome"], "error", "{stale}");
    assert!(!stale.to_string().contains("private"));
    assert_eq!(h.server.lock().await.queued.as_deref(), Some("unrelated"));
}
