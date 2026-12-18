//! Exercise the existing DJ contract against a loopback Lyrion JSON-RPC replay.
//! The replies use the tagged-list shapes in the #402 inventory and Lyrion's CLI reference.
use axum::{extract::State, routing::post, Json, Router};
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, LazyLock, Mutex,
    },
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
    api::{browse, AppState},
    bus::{create_bus, BusEvent, PlaybackState, Zone},
    coordinator::AdapterCoordinator,
    knobs::KnobStore,
    music_actions::domains::handle_library,
};

const PLAYER: &str = "02:00:00:00:00:01";
const ZONE: &str = "lms:02:00:00:00:00:01";

fn scratch_config() {
    static SCRATCH: LazyLock<tempfile::TempDir> = LazyLock::new(|| {
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("UHC_CONFIG_DIR", dir.path());
        dir
    });
    LazyLock::force(&SCRATCH);
}

#[derive(Clone, Default)]
struct Replay {
    calls: Arc<Mutex<Vec<Value>>>,
    rescanned: Arc<AtomicBool>,
}

fn album(id: i64, title: &str, artist: &str, artist_id: i64, tags: &str) -> Value {
    let mut row = json!({"id": id.to_string(), "favorites_url":"db:album.should_not_leak"});
    for (tag, key, value) in [
        ('l', "album", json!(title)),
        ('t', "title", json!(title)),
        ('a', "artist", json!(artist)),
        ('S', "artist_id", json!(artist_id)),
        ('y', "year", json!("1959")),
        ('j', "artwork_track_id", json!("art-42")),
        ('R', "role_ids", json!("1,2,1")),
    ] {
        if tags.contains(tag) {
            row[key] = value;
        }
    }
    row
}

fn track(id: i64, title: &str, disc: u32, number: u32, tags: &str) -> Value {
    let mut row = json!({"id": id, "title": title});
    for (tag, key, value) in [
        ('a', "artist", json!("Miles Davis")),
        ('e', "album_id", json!("42")),
        ('l', "album", json!("Kind of Blue")),
        ('d', "duration", json!("545.63")),
        ('i', "disc", json!(disc.to_string())),
        ('t', "tracknum", json!(number)),
        ('u', "url", json!("file:///private/music.flac")),
    ] {
        if tags.contains(tag) {
            row[key] = value;
        }
    }
    row
}

fn page(cmd: &[Value], key: &str, rows: Vec<Value>) -> Value {
    let offset = cmd[1].as_u64().unwrap() as usize;
    let limit = cmd[2].as_u64().unwrap() as usize;
    assert!((1..=50).contains(&limit), "unbounded request: {cmd:?}");
    let mut reply = json!({"count": rows.len().to_string()});
    let slice = rows
        .into_iter()
        .skip(offset)
        .take(limit)
        .collect::<Vec<_>>();
    if !slice.is_empty() {
        reply[key] = json!(slice);
    }
    reply
}

async fn reply(State(mock): State<Replay>, Json(request): Json<Value>) -> Json<Value> {
    let args = &request["params"];
    mock.calls.lock().unwrap().push(args.clone());
    let cmd = args[1].as_array().unwrap();
    let tag = |name: &str| {
        cmd.iter()
            .filter_map(Value::as_str)
            .find_map(|word| word.split_once(':').filter(|(key, _)| *key == name))
            .map(|(_, v)| v)
    };
    let tags = tag("tags").unwrap_or_default();
    let verb = cmd[0].as_str().unwrap();
    let scope = match verb {
        "globalsearch" | "status" | "playlist" | "playlistcontrol" => PLAYER,
        _ => "",
    };
    assert_eq!(args[0], scope, "wrong scope for {cmd:?}");
    let data = match verb {
        "players" => json!({"count":1, "players_loop":[
            {"playerid":PLAYER,"name":"Study","model":"squeezelite","connected":1,"power":1}
        ]}),
        "status" => json!({"mode":"stop","power":1,"mixer volume":40,"playlist_tracks":0}),
        "syncgroups" => json!({}),
        "globalsearch" => {
            assert_eq!(cmd[1], "items", "search must not mutate playback");
            let offset = cmd[2].as_u64().unwrap();
            assert!((1..=50).contains(&cmd[3].as_u64().unwrap()));
            match (tag("search"), tag("item_id")) {
                (Some("Ocean"), None) => match offset {
                    0 => json!({"count":"2","loop_loop":[{"id":"badbabe0.0","name":"Info"}]}),
                    1 => json!({"count":"2","loop_loop":[
                        {"id":"abcd1234.1","name":"Streaming","hasitems":"1"}
                    ]}),
                    _ => panic!("unexpected provider offset {offset}"),
                },
                (Some("Ocean"), Some("abcd1234.1")) => match offset {
                    0 => json!({"count":2,"items_loop":[
                        {"id":"abcd1234.1.0","name":"Artists","hasitems":1}
                    ]}),
                    1 => json!({"count":2,"items_loop":[
                        {"id":"abcd1234.1.1","name":"Songs","hasitems":1}
                    ]}),
                    _ => panic!("unexpected category offset {offset}"),
                },
                (Some("Ocean"), Some("abcd1234.1.1")) => {
                    assert_eq!(tag("want_url"), Some("1"));
                    let rows: Vec<_> = (offset..61.min(offset + 13))
                        .map(|n| {
                            let mut row = json!({
                                "id":format!("abcd1234.1.1.{n}"),
                                "name":"Ocean","artist":format!("Performer {n}"),"isaudio":"1",
                            });
                            // Positional-only LMS refs are intentionally not selectable.
                            if n != 4 {
                                row["url"] = json!(format!("https://example.test/track/{n}"));
                            }
                            row
                        })
                        .collect();
                    json!({"count":61,"loop_loop":rows})
                }
                (Some("Blue"), None) => json!({"count":1,"loop_loop":[
                    {"id":"abcd1234.0","name":"A breadcrumb is not a playback ref","isaudio":1}
                ]}),
                (Some("Repeating"), None) => {
                    assert!(offset <= 1, "repeated page should have been rejected");
                    json!({"count":2,"loop_loop":[
                        {"id":format!("{:08x}.0", offset + 1),"name":"Same provider"}
                    ]})
                }
                (_, None) => json!({}),
                (_, Some(id)) => panic!("unexpected search path {id}"),
            }
        }
        "albums" => {
            let mut entries = vec![
                (11, "Kind of Blue", "Another Artist", 8),
                (42, "Kind of Blue", "Miles Davis", 7),
                (43, "Kind of Blue Live", "Miles Davis", 7),
            ];
            if mock.rescanned.load(Ordering::Relaxed) {
                entries[1].1 = "Different Album";
            }
            entries.retain(|&(id, title, _, artist)| {
                tag("album_id").is_none_or(|v| v == id.to_string())
                    && tag("artist_id").is_none_or(|v| v == artist.to_string())
                    && tag("search")
                        .is_none_or(|v| title.to_lowercase().contains(&v.to_lowercase()))
            });
            page(
                cmd,
                "albums_loop",
                entries
                    .into_iter()
                    .map(|(id, t, a, p)| album(id, t, a, p, tags))
                    .collect(),
            )
        }
        "artists" => {
            let mut rows = vec![
                json!({"id":"7","artist":"Miles Davis"}),
                json!({"id":8,"artist":"Another Artist"}),
            ];
            rows.retain(|r| {
                tag("artist_id").is_none_or(|v| v == r["id"].as_str().unwrap_or("8"))
                    && tag("search").is_none_or(|v| {
                        r["artist"]
                            .as_str()
                            .unwrap()
                            .to_lowercase()
                            .contains(&v.to_lowercase())
                    })
            });
            page(cmd, "artists_loop", rows)
        }
        "titles" => {
            let blue = [(501, "So What", 1, 1), (502, "Flamenco Sketches", 2, 1)];
            let mut rows = Vec::new();
            for blue_album in [11, 42, 43] {
                if tag("album_id")
                    .is_some_and(|ids| !ids.split(',').any(|id| id == blue_album.to_string()))
                {
                    continue;
                }
                for (id, title, disc, number) in blue {
                    if tag("search")
                        .is_some_and(|query| !title.to_lowercase().contains(&query.to_lowercase()))
                    {
                        continue;
                    }
                    let mut row = track(
                        if blue_album == 42 {
                            id
                        } else {
                            id + blue_album
                        },
                        title,
                        disc,
                        number,
                        tags,
                    );
                    if tags.contains('e') {
                        row["album_id"] = json!(blue_album);
                    }
                    rows.push(row);
                }
            }
            page(cmd, "titles_loop", rows)
        }
        "genres" if cmd[1] == 200 => json!({}), // Missing mandatory count, not an empty catalog.
        "genres" => page(cmd, "genres_loop", vec![json!({"id":3,"genre":"Jazz"})]),
        "search" if tag("term") == Some("Blue") => {
            let offset = cmd[1].as_u64().unwrap();
            let take = cmd[2].as_u64().unwrap().min(17); // backend page ceiling
            let tracks: Vec<_> = (offset..514.min(offset + take))
                .map(|n| {
                    json!({
                        "track_id":(1000 + n).to_string(),
                        "track":if n == 513 && mock.rescanned.load(Ordering::Relaxed) {
                            "Blue (renamed)"
                        } else {
                            "Blue"
                        },
                        "artist":format!("Performer {n}")
                    })
                })
                .collect();
            let mut result = json!({
                "count":517,"tracks_count":"514","tracks_loop":tracks,"albums_count":2
            });
            if offset < 2 {
                result["albums_loop"] = json!([{"album_id":42+offset,"album":"Blue"}]);
            }
            if offset == 0 {
                result["contributors_count"] = json!(1);
                result["contributors_loop"] = json!([{"contributor_id":7,"contributor":"Blue"}]);
            }
            result
        }
        "search" => json!({"tracks_count":1,"tracks_loop":[{"track_id":501,"track":"So What"}]}),
        "playlist" | "playlistcontrol" => json!({"count":1}),
        _ => panic!("Unexpected Lyrion request: {request}"),
    };
    Json(json!({"result":data}))
}

struct Harness {
    state: AppState,
    replay: Replay,
    server: JoinHandle<()>,
    aggregator: JoinHandle<()>,
}

impl Harness {
    async fn new() -> Self {
        scratch_config();
        let replay = Replay::default();
        let app = Router::new()
            .route("/jsonrpc.js", post(reply))
            .with_state(replay.clone());
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });

        let bus = create_bus();
        let lms = Arc::new(LmsAdapter::new(bus.clone()));
        lms.configure(addr.ip().to_string(), Some(addr.port()), None, None)
            .await;
        let hqp = Arc::new(HqpInstanceManager::new(bus.clone()));
        let aggregate = Arc::new(ZoneAggregator::new(bus.clone()));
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
            aggregate.clone(),
            Arc::new(AdapterCoordinator::new(bus.clone())),
            vec![],
            Instant::now(),
            CancellationToken::new(),
        );
        state.adapter_registry.register_library("lms", lms).await;
        let (ready, subscribed) = oneshot::channel();
        let aggregator = tokio::spawn(async move { aggregate.run_with_ready(ready).await });
        subscribed.await.unwrap();
        bus.publish(BusEvent::ZoneDiscovered {
            zone: Zone {
                zone_id: ZONE.into(),
                zone_name: "Study".into(),
                source: "lms".into(),
                state: PlaybackState::Stopped,
                volume_control: None,
                now_playing: None,
                is_controllable: true,
                is_seekable: true,
                last_updated: 0,
                is_play_allowed: true,
                is_pause_allowed: true,
                is_next_allowed: true,
                is_previous_allowed: true,
            },
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            while state.aggregator.get_zone(ZONE).await.is_none() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        Self {
            state,
            replay,
            server,
            aggregator,
        }
    }

    async fn library(&self, action: &str, mut args: Value) -> Value {
        args["action"] = json!(action);
        args["zone_id"] = json!(ZONE);
        browse::library_handler(
            State(self.state.clone()),
            Json(serde_json::from_value(args).unwrap()),
        )
        .await
        .1
         .0
    }

    async fn album(&self, action: &str, mut args: Value) -> Value {
        args["action"] = json!(action);
        args["zone_id"] = json!(ZONE);
        browse::album_handler(
            State(self.state.clone()),
            Json(serde_json::from_value(args).unwrap()),
        )
        .await
        .1
         .0
    }

    async fn artist(&self, action: &str, reference: &Value) -> Value {
        let args = serde_json::from_value(json!({"action":action,"zone_id":ZONE,"ref":reference}))
            .unwrap();
        browse::artist_handler(State(self.state.clone()), Json(args))
            .await
            .1
             .0
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.server.abort();
        self.aggregator.abort();
    }
}

fn data(reply: &Value) -> &Value {
    assert_eq!(reply["outcome"], "ok", "{reply}");
    &reply["data"]
}

#[tokio::test]
async fn library_filters_before_paging_and_mints_a_ref_that_can_queue_the_track() {
    let h = Harness::new().await;
    let page = h
        .library(
            "albums",
            json!({"terms":"Kind of Blue","offset":1,"limit":1}),
        )
        .await;
    assert_eq!(data(&page)["total"], 3);
    assert_eq!(data(&page)["offset"], 1);
    assert_eq!(data(&page)["items"][0]["Title"], "Kind of Blue");
    assert!(data(&page)["items"][0]["image"]
        .as_str()
        .unwrap()
        .starts_with("/api/collections/image?ref="));
    assert!(!page.to_string().contains("db:album"));
    assert!(!page.to_string().contains("art-42"));
    assert!(h
        .replay
        .calls
        .lock()
        .unwrap()
        .iter()
        .any(|c| c[1][0] == "albums" && c[1][1] == 1 && c[1][2] == 1));

    let args = serde_json::from_value(json!({"zone_id":ZONE,"action":"tracks","title":"So What","album":"Kind of Blue","album_artist":"Miles Davis","offset":0,"limit":1})).unwrap();
    let reply = handle_library(&h.state, args)
        .await
        .unwrap()
        .structured_content
        .unwrap();
    assert_eq!(
        data(&reply)["total"],
        2,
        "the other artist's track must not enter the page or its total"
    );
    let track = &data(&reply)["items"][0];
    assert_eq!(track["Title"], "So What");
    assert!(!reply.to_string().contains("file:///"));
    let played = browse::play_ref_handler(
        State(h.state.clone()),
        Json(
            serde_json::from_value(
                json!({"zone_id":ZONE,"ref":track["item_ref"],"action":"queue"}),
            )
            .unwrap(),
        ),
    )
    .await
    .1
     .0;
    assert_eq!(played["outcome"], "accepted", "{played}");
    assert!(h
        .replay
        .calls
        .lock()
        .unwrap()
        .iter()
        .any(|c| c == &json!([PLAYER, ["playlistcontrol", "cmd:add", "track_id:501"]])));
}

#[tokio::test]
async fn exact_edition_keeps_disc_order_and_artist_credit_and_detects_rescan() {
    let h = Harness::new().await;
    let found = h
        .album(
            "find",
            json!({"title":"kind of blue","artist":"Miles Davis","service":"qobuz"}),
        )
        .await;
    assert_eq!(data(&found)["verdict"], "in-library");
    assert_eq!(data(&found)["selected"], 0);
    assert_eq!(data(&found)["items"].as_array().unwrap().len(), 1);
    let reference = &data(&found)["items"][0]["album"]["item_ref"];
    let status = h.library("status", json!({"ref":reference})).await;
    assert_eq!(data(&status)["in_library"], true);

    let detail = h.album("details", json!({"ref":reference})).await;
    assert_eq!(data(&detail)["dates"]["released"], "1959");
    assert_eq!(data(&detail)["tracks"][1]["disc"], 2);
    assert_eq!(data(&detail)["discs"]["2"], "Disc 2");
    let tunes = h.album("tracks", json!({"ref":reference})).await;
    assert_eq!(data(&tunes)[0]["Title"], "So What");
    assert!(data(&tunes)[0]["item_ref"].is_string());
    let wrong_kind = h
        .album("details", json!({"ref":data(&tunes)[0]["item_ref"]}))
        .await;
    assert_eq!(wrong_kind["outcome"], "invalid", "{wrong_kind}");
    let times = h.album("track_times", json!({"ref":reference})).await;
    assert_eq!(
        data(&times)[0],
        json!({"disc":1,"number":1,"title":"So What","seconds":546})
    );

    let artist = &data(&detail)["album"]["MainPerformers"][0]["item_ref"];
    assert_eq!(
        data(&h.artist("details", artist).await)["Name"],
        "Miles Davis"
    );
    let appearances = h.artist("appearances", artist).await;
    assert_eq!(
        data(&appearances)["items"][0]["roles"],
        json!(["Played", "Wrote"])
    );
    assert_eq!(data(&appearances)["truncated"], false);

    h.replay.rescanned.store(true, Ordering::Relaxed);
    assert_eq!(
        data(&h.library("status", json!({"ref":reference})).await)["in_library"],
        false
    );
    let stale = h.album("details", json!({"ref":reference})).await;
    assert_eq!(stale["outcome"], "invalid", "{stale}");
}

#[tokio::test]
async fn refusal_outcomes_distinguish_empty_library_invalid_input_and_backend_failure() {
    let h = Harness::new().await;
    assert_eq!(
        data(&h.library("genres", json!({})).await)["items"][0]["Name"],
        "Jazz"
    );
    let empty = h.library("genres", json!({"offset":1,"limit":1})).await;
    assert_eq!(data(&empty)["items"], json!([]));
    assert_eq!(data(&empty)["total"], 1);
    assert_eq!(
        h.library("genres", json!({"offset":200})).await["outcome"],
        "error"
    );
    let absent = h.album("find", json!({"title":"No Such Record"})).await;
    assert_eq!(data(&absent)["verdict"], "not-found");
    let no_streaming = h
        .album("find", json!({"title":"No Such Record","service":"tidal"}))
        .await;
    assert_eq!(no_streaming["outcome"], "unsupported");
    let capped = h.library("albums", json!({"limit":u32::MAX})).await;
    assert_eq!(data(&capped)["items"].as_array().unwrap().len(), 3);
    let count = h.replay.calls.lock().unwrap().len();
    assert_eq!(
        h.album("details", json!({"ref":"42"})).await["outcome"],
        "invalid"
    );
    assert_eq!(
        h.library("tracks", json!({"title":" sql=not-a-title "}))
            .await["outcome"],
        "invalid"
    );
    assert_eq!(h.library("tags", json!({})).await["outcome"], "unsupported");
    let args = serde_json::from_value(json!({"zone_id":"lms:missing","action":"albums"})).unwrap();
    assert_eq!(
        handle_library(&h.state, args)
            .await
            .unwrap()
            .structured_content
            .unwrap()["outcome"],
        "invalid"
    );
    assert_eq!(h.replay.calls.lock().unwrap().len(), count);
}

#[cfg(feature = "standalone")]
#[tokio::test]
async fn native_search_selects_exact_late_matches_across_lms_pages() {
    use unified_hifi_control::{
        phone::{dispatch, Request},
        standalone::{StandaloneConfig, StandaloneEngine},
    };

    let h = Harness::new().await;
    let port = h.state.lms.get_status().await.port;
    let engine = StandaloneEngine::start(StandaloneConfig {
        lms: true,
        lms_host: "127.0.0.1".into(),
        lms_port: port,
        ..Default::default()
    })
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while !engine.rooms().await.iter().any(|room| room.zone_id == ZONE) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();

    let search = |query: &str| Request::Search {
        room: ZONE.into(),
        query: query.into(),
    };
    let play = |row: &Value| {
        serde_json::from_value::<Request>(json!({
            "op":"play","room":ZONE,"id":row["id"],"enqueue":true,
        }))
        .unwrap()
    };

    let streaming = dispatch(&engine, search("Ocean")).await.unwrap();
    let streaming = streaming.as_array().unwrap();
    assert!(!streaming.iter().any(|hit| hit["artist"] == "Performer 4"));
    let hit = streaming
        .iter()
        .find(|hit| hit["artist"] == "Performer 60")
        .unwrap();
    dispatch(&engine, play(hit)).await.unwrap();

    let library = dispatch(&engine, search("Blue")).await.unwrap();
    let library = library.as_array().unwrap();
    assert_eq!(
        library.iter().filter(|hit| hit["kind"] == "album").count(),
        2
    );
    assert!(library.iter().any(|hit| hit["kind"] == "artist"));
    assert_eq!(
        library
            .iter()
            .filter(|hit| hit["artist"] == "Performer 16")
            .count(),
        1,
        "paging one typed loop must not duplicate another loop's overlapping rows"
    );
    let hit = library
        .iter()
        .find(|hit| hit["artist"] == "Performer 513")
        .unwrap();
    dispatch(&engine, play(hit)).await.unwrap();
    h.replay.rescanned.store(true, Ordering::Relaxed);
    assert!(dispatch(&engine, play(hit)).await.is_err());

    let failure = dispatch(&engine, search("Repeating")).await.unwrap_err();
    assert!(failure.to_string().contains("did not advance"), "{failure}");
    let writes: Vec<_> = h
        .replay
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|c| matches!(c[1][0].as_str(), Some("playlist" | "playlistcontrol")))
        .cloned()
        .collect();
    assert_eq!(
        writes,
        [
            json!([PLAYER, ["playlist", "add", "https://example.test/track/60"]]),
            json!([PLAYER, ["playlistcontrol", "cmd:add", "track_id:1513"]]),
        ],
    );
    engine.shutdown().await;
}
