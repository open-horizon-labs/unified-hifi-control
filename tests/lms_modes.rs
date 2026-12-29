//! Consumer contract over the real MCP handlers and a synthetic LMS JSON-RPC peer.
use std::{
    ffi::OsString,
    sync::{Arc, Mutex},
    time::Instant,
};

use axum::{extract::State, routing::post, Json, Router};
use rust_mcp_sdk::schema::CallToolResult;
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
    api::AppState,
    bus::{create_bus, BusEvent, PlaybackState, Zone},
    coordinator::AdapterCoordinator,
    knobs::KnobStore,
    mcp::tools::{
        library::{handle_play, handle_play_ref, handle_search},
        transport::handle_control,
    },
};

const MASTER: &str = "02:00:00:00:00:01";
const MEMBER: &str = "02:00:00:00:00:02";
const ZONE: &str = "lms:02:00:00:00:00:02";

struct PlayerSession {
    queue: Vec<u32>,
    index: usize,
    revision: u32,
    repeat: u32,
    shuffle: u32,
    position: f64,
    shuffle_inhibited: bool,
    seek_ignored: bool,
    insert_ignored: bool,
    track_available: bool,
    sleep_seconds: f64,
    member_model: &'static str,
    transition_type: u64,
    transition_duration: u64,
    settings_ignored: bool,
    swap_master_after_write: bool,
    writes: Vec<Value>,
}

async fn rpc(
    State(session): State<Arc<Mutex<PlayerSession>>>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let player = &body["params"][0];
    let command = &body["params"][1];
    let mut s = session.lock().unwrap();
    let result = match command[0].as_str().unwrap() {
        "status" if player == MEMBER || player == MASTER => {
            assert_eq!(&command[1], &json!(0));
            assert_eq!(
                &command[2],
                &json!(0),
                "transport reads do not enumerate the queue"
            );
            json!({
                "player_name": "Listening Room",
                "mode": "play", "can_seek": "1", "duration": "120", "time": s.position.to_string(),
                "playlist_tracks": s.queue.len(), "playlist_cur_index": s.index.to_string(),
                "playlist_timestamp": s.revision,
                "playlist repeat": s.repeat, "playlist shuffle": s.shuffle.to_string(),
                "sync_master": if s.swap_master_after_write && !s.writes.is_empty() { MEMBER } else { MASTER },
                "sync_slaves": if s.swap_master_after_write && !s.writes.is_empty() { MASTER } else { MEMBER },
                "randomplay": u32::from(s.shuffle_inhibited),
            })
        }
        "sleep" if player == MEMBER && command[1] == "?" => {
            json!({"_sleep": s.sleep_seconds.to_string()})
        }
        "sleep" if player == MEMBER => {
            s.writes.push(command.clone());
            if !s.settings_ignored {
                s.sleep_seconds = (command[1].as_u64().unwrap() as f64 - 0.25).max(0.0);
            }
            json!({})
        }
        "player" if player == "" && command[1] == "model" && command[3] == "?" => {
            match command[2].as_str().unwrap() {
                MASTER => json!({"_model":"squeezelite"}),
                MEMBER => json!({"_model":s.member_model}),
                other => panic!("unexpected player {other}"),
            }
        }
        "playerpref" if player == MASTER => {
            let ignored = s.settings_ignored;
            let query = command[2] == "?";
            if !query {
                s.writes.push(command.clone());
            }
            let pref = match command[1].as_str().unwrap() {
                "transitionType" => &mut s.transition_type,
                "transitionDuration" => &mut s.transition_duration,
                other => panic!("unexpected preference {other}"),
            };
            if query {
                json!({"_p2":pref.to_string()})
            } else {
                if !ignored {
                    *pref = command[2].as_u64().unwrap();
                }
                json!({})
            }
        }
        "time" if player == MEMBER => {
            s.writes.push(command.clone());
            if !s.seek_ignored {
                let position = command[1].as_f64().unwrap();
                if position.is_sign_negative() {
                    s.position += position;
                } else {
                    s.position = position;
                }
            }
            json!({})
        }
        "playlist" if player == MEMBER => {
            let mode = command[2].as_u64().expect("mode write must be explicit") as u32;
            s.writes.push(command.clone());
            match command[1].as_str().unwrap() {
                "repeat" => s.repeat = mode,
                "shuffle" if !s.shuffle_inhibited => {
                    s.shuffle = mode;
                    if mode != 0 {
                        let index = s.index;
                        s.queue.swap(0, index);
                        s.index = 0;
                        s.revision += 1;
                    }
                }
                "shuffle" => (),
                other => panic!("unexpected playlist command: {other}"),
            }
            json!({})
        }
        "globalsearch" if command[1] == "items" => json!({}),
        "search" if s.track_available => {
            json!({"tracks_loop":[{"track_id":"77","track":"The Record"}]})
        }
        "search" => json!({"tracks_loop":[]}),
        "playlistcontrol" if player == MEMBER => {
            assert_eq!(command[2], "track_id:77");
            s.writes.push(command.clone());
            match command[1].as_str().unwrap() {
                "cmd:insert" if !s.insert_ignored => {
                    let next = s.index + 1;
                    s.queue.insert(next, 77);
                    s.revision += 1;
                    json!({"count":1})
                }
                "cmd:insert" => json!({"count":0}),
                "cmd:add" => {
                    s.queue.push(77);
                    json!({"count":1})
                }
                "cmd:load" => {
                    s.queue = vec![77];
                    s.index = 0;
                    json!({"count":1})
                }
                other => panic!("unexpected playlistcontrol action: {other}"),
            }
        }
        _ => return Json(json!({"error":{"message":"unknown command or player"}})),
    };
    Json(json!({"result":result}))
}

struct Harness {
    state: AppState,
    session: Arc<Mutex<PlayerSession>>,
    tasks: [JoinHandle<()>; 2],
    old_config: Option<OsString>,
    _config: tempfile::TempDir,
}

impl Harness {
    async fn start() -> Self {
        let config = tempfile::tempdir().unwrap();
        let old_config = std::env::var_os("UHC_CONFIG_DIR");
        std::env::set_var("UHC_CONFIG_DIR", config.path());
        let session = Arc::new(Mutex::new(PlayerSession {
            queue: vec![11, 22, 33],
            index: 1,
            revision: 5,
            position: 12.0,
            repeat: 0,
            shuffle: 2,
            shuffle_inhibited: false,
            seek_ignored: false,
            insert_ignored: false,
            track_available: true,
            sleep_seconds: 0.0,
            member_model: "boom",
            transition_type: 0,
            transition_duration: 4,
            settings_ignored: false,
            swap_master_after_write: false,
            writes: Vec::new(),
        }));
        let app = Router::new()
            .route("/jsonrpc.js", post(rpc))
            .with_state(session.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let bus = create_bus();
        let lms = Arc::new(LmsAdapter::new(bus.clone()));
        lms.configure(addr.ip().to_string(), Some(addr.port()), None, None)
            .await;
        let hqp_instances = Arc::new(HqpInstanceManager::new(bus.clone()));
        let aggregator = Arc::new(ZoneAggregator::new(bus.clone()));
        let state = AppState::new(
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
            Vec::new(),
            Instant::now(),
            CancellationToken::new(),
        );
        state.adapter_registry.register_library("lms", lms).await;
        let (ready, started) = tokio::sync::oneshot::channel();
        let aggregate_task = tokio::spawn({
            let aggregator = aggregator.clone();
            async move { aggregator.run_with_ready(ready).await }
        });
        let harness = Self {
            state,
            session,
            tasks: [server_task, aggregate_task],
            old_config,
            _config: config,
        };
        started.await.unwrap();
        bus.publish(BusEvent::ZoneDiscovered {
            zone: Zone {
                zone_id: ZONE.into(),
                zone_name: "Listening Room".into(),
                state: PlaybackState::Playing,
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
            while aggregator.get_zone(ZONE).await.is_none() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        harness
    }

    async fn control(&self, action: &str, fields: Value) -> Value {
        let mut args = fields;
        if args["zone_id"].is_null() {
            args["zone_id"] = json!(ZONE);
        }
        args["action"] = json!(action);
        structured(
            handle_control(&self.state, serde_json::from_value(args).unwrap())
                .await
                .unwrap(),
        )
    }

    async fn play(&self, fields: Value) -> Value {
        let mut args = fields;
        args["zone_id"] = json!(ZONE);
        args["query"] = json!("The Record");
        structured(
            handle_play(&self.state, serde_json::from_value(args).unwrap())
                .await
                .unwrap(),
        )
    }

    async fn play_next_ref(&self, reference: &Value) -> Value {
        structured(
            handle_play_ref(
                &self.state,
                serde_json::from_value(json!({
                    "zone_id":ZONE, "ref":reference, "action":"next",
                }))
                .unwrap(),
            )
            .await
            .unwrap(),
        )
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

fn structured(result: CallToolResult) -> Value {
    result.structured_content.unwrap()
}

#[tokio::test]
#[serial_test::serial]
async fn sleep_timer_targets_the_member_and_confirms_remaining_time() {
    let h = Harness::start().await;
    let off = json!({"on":false,"minutes":0,"ends":null});
    let initial = h.control("sleep_timer", json!({})).await;
    assert_eq!(initial["outcome"], "ok", "{initial}");
    assert_eq!(initial["data"]["sleep"], off);
    let set = h.control("set_sleep_timer", json!({"minutes":720})).await;
    assert_eq!(set["data"]["status"], "confirmed", "{set}");
    assert_eq!(set["data"]["sleep"]["on"], true);
    assert_eq!(set["data"]["sleep"]["minutes"], 720);
    assert_eq!(
        set["data"]["affected_zone_ids"],
        json!([format!("lms:{MASTER}"), ZONE])
    );
    let end = chrono::DateTime::parse_from_rfc3339(set["data"]["sleep"]["ends"].as_str().unwrap())
        .unwrap();
    assert_eq!(end.offset().local_minus_utc(), 0);
    assert_eq!(h.session.lock().unwrap().writes, [json!(["sleep", 43200])]);

    h.session.lock().unwrap().sleep_seconds = 61.5;
    let read = h.control("sleep_timer", json!({})).await;
    assert_eq!(read["data"]["sleep"]["minutes"], 2);
    h.session.lock().unwrap().settings_ignored = true;
    let failed = h.control("set_sleep_timer", json!({"minutes":0})).await;
    assert_eq!(failed["outcome"], "error", "{failed}");
    h.session.lock().unwrap().settings_ignored = false;
    let cancel = h.control("set_sleep_timer", json!({"minutes":0})).await;
    assert_eq!(cancel["data"]["status"], "confirmed", "{cancel}");
    assert_eq!(cancel["data"]["sleep"], off);
}

#[tokio::test]
#[serial_test::serial]
async fn discovery_follows_the_current_sync_group_and_server_preferences() {
    use unified_hifi_control::mcp::tools::capabilities::{
        handle_capabilities, HifiCapabilitiesTool,
    };
    let h = Harness::start().await;
    for (model, max) in [("boom", 10), ("softsqueeze", 0)] {
        h.session.lock().unwrap().member_model = model;
        let result = structured(
            handle_capabilities(
                &h.state,
                HifiCapabilitiesTool {
                    zone_id: Some(ZONE.into()),
                },
            )
            .await
            .unwrap(),
        );
        let zone = &result["data"]["zones"][0];
        assert_eq!(
            zone["playback_settings"]["crossfade"],
            json!({"read":max>0,"write":max>0,"max_seconds":max}),
            "{result}"
        );
        assert_eq!(
            zone["music_actions"]["hifi_control"]
                .as_array()
                .unwrap()
                .contains(&json!("set_crossfade")),
            max > 0
        );
        assert!(!zone["library_sorts"]["albums"]
            .as_array()
            .unwrap()
            .contains(&json!("last_played")));
        assert!(!zone["library_filters"]["tracks"]
            .as_array()
            .unwrap()
            .contains(&json!("play_count_min")));
    }
}

#[tokio::test]
#[serial_test::serial]
async fn crossfade_uses_the_sync_master_and_the_limit_of_every_player() {
    let h = Harness::start().await;
    for model in ["softsqueeze", "unknown"] {
        h.session.lock().unwrap().member_model = model;
        let unsupported = h.control("set_crossfade", json!({"seconds":1})).await;
        assert_eq!(unsupported["outcome"], "unsupported", "{unsupported}");
    }
    h.session.lock().unwrap().member_model = "squeezebox3";
    let excessive = h.control("set_crossfade", json!({"seconds":11})).await;
    assert_eq!(excessive["outcome"], "invalid", "{excessive}");
    assert!(h.session.lock().unwrap().writes.is_empty());
    let set = h.control("set_crossfade", json!({"seconds":10})).await;
    assert_eq!(set["outcome"], "accepted", "{set}");
    assert_eq!(set["data"]["status"], "confirmed");
    assert_eq!(
        set["data"]["affected_zone_ids"],
        json!([format!("lms:{MASTER}"), ZONE])
    );
    let read = h.control("crossfade", json!({})).await;
    assert_eq!(read["outcome"], "ok", "{read}");
    assert_eq!(read["data"]["crossfade"], json!({"on":true,"seconds":10}));
    h.session.lock().unwrap().settings_ignored = true;
    let failed = h.control("set_crossfade", json!({"seconds":6})).await;
    assert_eq!(failed["outcome"], "error", "{failed}");
    h.session.lock().unwrap().settings_ignored = false;
    let off = h.control("set_crossfade", json!({"seconds":0})).await;
    assert_eq!(off["data"]["status"], "confirmed", "{off}");
    assert_eq!(off["data"]["crossfade"], json!({"on":false,"seconds":0}));
    assert_eq!(h.session.lock().unwrap().transition_type, 0);
}

#[tokio::test]
#[serial_test::serial]
async fn crossfade_does_not_confirm_after_master_change_with_same_members() {
    let h = Harness::start().await;
    h.session.lock().unwrap().swap_master_after_write = true;
    let result = h.control("set_crossfade", json!({"seconds":7})).await;
    assert_eq!(result["outcome"], "error", "{result}");
    assert_eq!(
        h.session.lock().unwrap().writes,
        [json!(["playerpref", "transitionDuration", 7])]
    );
}

#[tokio::test]
#[serial_test::serial]
async fn seek_validates_both_input_forms_and_reports_native_position() {
    let h = Harness::start().await;
    for fields in [
        json!({}),
        json!({"seconds":1,"value":1}),
        json!({"value":-1}),
        json!({"zone_id":"lms:"}),
    ] {
        let result = h.control("seek", fields).await;
        assert_eq!(result["outcome"], "invalid", "{result}");
    }
    let past_end = h.control("seek", json!({"seconds":121})).await;
    assert_eq!(past_end["outcome"], "error", "{past_end}");
    assert!(h.session.lock().unwrap().writes.is_empty());
    for fields in [
        json!({"seconds":41}),
        json!({"value":-0.0}),
        json!({"value":42.5}),
        json!({"seconds":0}),
    ] {
        let requested = fields["seconds"]
            .as_f64()
            .or_else(|| fields["value"].as_f64())
            .unwrap();
        let result = h.control("seek", fields).await;
        assert_eq!(result["data"]["status"], "confirmed", "{result}");
        assert_eq!(result["data"]["seek_position"].as_f64(), Some(requested));
        assert_eq!(h.session.lock().unwrap().position, requested);
    }
    h.session.lock().unwrap().seek_ignored = true;
    let result = h.control("seek", json!({"seconds":42})).await;
    assert_eq!(result["outcome"], "error", "{result}");
}

#[tokio::test]
#[serial_test::serial]
async fn synced_modes_report_the_group_and_shuffles_report_the_new_cursor() {
    let h = Harness::start().await;
    let status = h.control("status", json!({})).await;
    assert_eq!(status["outcome"], "ok", "{status}");
    assert_eq!(status["data"]["settings"]["shuffle"], true);
    assert_eq!(status["data"]["settings"]["shuffle_mode"], "album");
    assert_eq!(
        h.control("set_repeat", json!({"mode":"3"})).await["outcome"],
        "invalid"
    );
    assert_eq!(
        h.control("set_shuffle", json!({})).await["outcome"],
        "invalid"
    );
    assert!(h.session.lock().unwrap().writes.is_empty());

    let group = json!([format!("lms:{MASTER}"), ZONE]);
    for (action, fields, code, observed) in [
        ("set_repeat", json!({"mode":"all"}), 2, "loop"),
        ("repeat_track", json!({}), 1, "loop_one"),
        ("repeat_off", json!({}), 0, "disabled"),
        ("repeat_context", json!({}), 2, "loop"),
    ] {
        let result = h.control(action, fields).await;
        assert_eq!(result["data"]["status"], "confirmed", "{result}");
        assert_eq!(result["data"]["settings"]["loop"], observed);
        assert_eq!(result["data"]["affected_zone_ids"], group);
        assert_eq!(h.session.lock().unwrap().repeat, code);
    }

    let result = h.control("shuffle_on", json!({})).await;
    assert_eq!(
        result["data"]["settings"]["shuffle_mode"], "song",
        "{result}"
    );
    assert_eq!(result["data"]["playlist_cur_index"], 0);
    assert_eq!(result["data"]["affected_zone_ids"], group);
    let result = h.control("shuffle_off", json!({})).await;
    assert_eq!(result["data"]["settings"]["shuffle_mode"], "off");
    assert_eq!(result["data"]["status"], "confirmed");
    h.session.lock().unwrap().shuffle_inhibited = true;
    let inhibited = h.control("set_shuffle", json!({"enabled":true})).await;
    assert_eq!(inhibited["data"]["status"], "accepted", "{inhibited}");
    assert_eq!(inhibited["data"]["settings"]["shuffle_mode"], "off");
    assert_eq!(inhibited["data"]["affected_zone_ids"], group);
}

#[tokio::test]
#[serial_test::serial]
async fn query_and_opaque_ref_insert_without_replacing_or_appending() {
    let h = Harness::start().await;
    let bad_action = h.play(json!({"action":"nxt"})).await;
    assert_eq!(bad_action["outcome"], "invalid", "{bad_action}");
    assert!(h.session.lock().unwrap().writes.is_empty());
    let appended = h.play(json!({"action":"queue"})).await;
    assert_eq!(appended["outcome"], "accepted", "{appended}");
    assert_eq!(h.session.lock().unwrap().queue, vec![11, 22, 33, 77]);
    for action in ["next", "insert"] {
        h.session.lock().unwrap().queue = vec![11, 22, 33];
        let result = h.play(json!({"action":action})).await;
        assert_eq!(result["outcome"], "accepted", "{result}");
        assert_eq!(h.session.lock().unwrap().queue, vec![11, 22, 77, 33]);
    }
    let found = structured(
        handle_search(
            &h.state,
            serde_json::from_value(json!({
                "zone_id":ZONE, "query":"The Record",
            }))
            .unwrap(),
        )
        .await
        .unwrap(),
    );
    let token = &found["data"][0]["ref"];
    assert!(token.is_string(), "{found}");
    let result = h.play_next_ref(token).await;
    assert_eq!(result["outcome"], "accepted", "{result}");
    assert_eq!(result["operation"], "next");
    assert_eq!(h.session.lock().unwrap().queue, vec![11, 22, 77, 77, 33]);

    h.session.lock().unwrap().insert_ignored = true;
    assert_eq!(h.play_next_ref(token).await["outcome"], "error");
    h.session.lock().unwrap().insert_ignored = false;
    h.session.lock().unwrap().track_available = false;
    let writes = h.session.lock().unwrap().writes.len();
    assert_ne!(h.play_next_ref(token).await["outcome"], "accepted");
    assert_eq!(h.session.lock().unwrap().writes.len(), writes);
    assert_eq!(
        h.play_next_ref(&json!("invented-ref")).await["outcome"],
        "invalid"
    );
}
