#![cfg(feature = "server")]

//! A stateful pair of independent Lyrion players behind real slim.request calls.

use axum::{extract::State, routing::post, Json, Router};
use serde_json::{json, Value};
use std::{
    ffi::OsString,
    sync::{Arc, Mutex},
};
use tokio::task::JoinHandle;
use unified_hifi_control::{
    adapters::{lms::LmsAdapter, LibraryAdapter},
    bus::create_bus,
};

const A: &str = "02:00:00:00:aa:01";
const B: &str = "02:00:00:00:bb:02";
const FROM: &str = "lms:02:00:00:00:aa:01";
const TO: &str = "lms:02:00:00:00:bb:02";
const PRIVATE: &str = "file:///private/music/";

struct Room {
    tracks: Vec<String>,
    cursor: usize,
    mode: &'static str,
    time: f64,
    generation: u32,
    extra: Value,
}

impl Room {
    fn new(tracks: &[u32], cursor: usize, mode: &'static str, time: f64) -> Self {
        let tracks = tracks
            .iter()
            .map(|id| format!("{PRIVATE}{id},part%202.flac"))
            .collect();
        Self {
            tracks,
            cursor,
            mode,
            time,
            generation: 17,
            extra: json!({}),
        }
    }

    fn status(&self, cmd: &Value) -> Value {
        let mut status = json!({
            "player_connected":"1", "power":1, "mode":self.mode, "playlist shuffle":"0",
            "playlist_tracks":self.tracks.len().to_string(), "randomplay":0,
        });
        if !self.tracks.is_empty() {
            status["playlist_cur_index"] = json!(self.cursor.to_string());
            status["playlist_timestamp"] = json!(f64::from(self.generation) + 0.5);
            status["time"] = json!(self.time.to_string());
            status["duration"] = json!(180);
            status["can_seek"] = json!(1);
            let start = cmd[1].as_u64().unwrap() as usize;
            let count = cmd[2].as_u64().unwrap() as usize;
            let rows: Vec<_> = self
                .tracks
                .iter()
                .enumerate()
                .skip(start)
                .take(count)
                .map(|(i, url)| {
                    let mut row =
                        json!({"playlist index":i.to_string(), "title":format!("Song {i}")});
                    if cmd[3].as_str().unwrap().contains('u') {
                        row["url"] = json!(url);
                    }
                    row
                })
                .collect();
            if !rows.is_empty() {
                status["playlist_loop"] = json!(rows);
            }
        }
        status
            .as_object_mut()
            .unwrap()
            .extend(self.extra.as_object().unwrap().clone());
        status
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fault {
    None,
    BadOrder,
    MissedSeek,
    IgnoreStop,
    StaleSource,
    LostTargetAck,
    LostSourceAck,
    GroupOnArrival,
    IgnoreClear,
}

struct Lab {
    rooms: [Room; 2],
    players: Value,
    max_tracks: u32,
    fault: Fault,
    writes: Vec<(usize, Value)>,
    started: Vec<usize>,
    destination_read: bool,
}

impl Lab {
    fn request(&mut self, id: &str, cmd: &Value) -> Value {
        let verb = cmd[0].as_str().unwrap();
        if verb == "players" {
            return self.players.clone();
        }
        if verb == "pref" {
            assert_eq!(cmd, &json!(["pref", "maxPlaylistLength", "?"]));
            return json!({"_p2": self.max_tracks.to_string()});
        }
        let which = match id {
            A => 0,
            B => 1,
            _ => panic!("an alias reached the player API"),
        };
        if verb == "status" {
            let status = self.rooms[which].status(cmd);
            if which == 1
                && self.writes.iter().any(|(_, c)| c[1] == "index")
                && status["playlist_loop"].is_array()
            {
                self.destination_read = true;
            }
            return status;
        }
        self.writes.push((which, cmd.clone()));
        if which == 0 {
            assert!(
                self.destination_read,
                "source write before destination readback"
            );
        }
        let r = &mut self.rooms[which];
        match (verb, cmd[1].as_str()) {
            ("stop", _) if self.fault == Fault::IgnoreStop => (),
            ("stop", _) => r.mode = "stop",
            ("playlist", Some("addtracks")) => {
                assert_eq!(cmd[2], "listRef");
                let list: Vec<String> = serde_json::from_value(cmd[3].clone()).unwrap();
                r.tracks.extend(list);
                r.generation += 1;
                if self.fault == Fault::BadOrder {
                    r.tracks.swap(0, 1);
                }
                if matches!(
                    (which, self.fault),
                    (1, Fault::LostTargetAck) | (0, Fault::LostSourceAck)
                ) {
                    return Value::Null;
                }
            }
            ("playlist", Some("index")) => {
                r.cursor = cmd[2].as_u64().unwrap() as usize;
                // In Lyrion, noplay only takes effect on a stopped player.
                if cmd[4] != 1 || r.mode != "stop" {
                    self.started.push(which);
                    r.mode = "play";
                    r.time = if self.fault == Fault::MissedSeek {
                        0.0
                    } else {
                        cmd[5]["timeOffset"].as_f64().unwrap_or(0.0)
                    };
                }
                if which == 1 && self.fault == Fault::StaleSource {
                    // A controller changed only history, keeping count/cursor/timestamp.
                    self.rooms[0].tracks[0] = "file:///other.flac".into();
                }
                if which == 1 && self.fault == Fault::GroupOnArrival {
                    self.rooms[1].extra["sync_slaves"] = json!(A);
                }
            }
            ("playlist", Some("deletetracks")) => {
                assert_eq!(cmd[2], "listRef");
                // This verb removes every occurrence, not just the first.
                let list: Vec<String> = serde_json::from_value(cmd[3].clone()).unwrap();
                r.cursor -= r.tracks[..r.cursor]
                    .iter()
                    .filter(|t| list.contains(*t))
                    .count();
                r.tracks.retain(|t| !list.contains(t));
                r.generation += 1;
            }
            ("playlist", Some("delete")) => {
                let slot = cmd[2].as_u64().unwrap() as usize;
                assert!(slot < r.cursor);
                r.tracks.remove(slot);
                r.cursor -= 1;
                r.generation += 1;
            }
            ("playlist", Some("clear")) => {
                if self.fault != Fault::IgnoreClear {
                    r.mode = "stop";
                    r.tracks.clear();
                    r.cursor = 0;
                }
            }
            _ => panic!("unexpected transport, power, sync or playlist command"),
        }
        json!({})
    }
}

async fn rpc(State(lab): State<Arc<Mutex<Lab>>>, Json(body): Json<Value>) -> Json<Value> {
    assert_eq!(body["method"], "slim.request");
    let params = &body["params"];
    let result = lab
        .lock()
        .unwrap()
        .request(params[0].as_str().unwrap(), &params[1]);
    if result.is_null() {
        return Json(json!({"error":"no acknowledgement"}));
    }
    Json(json!({"result":result, "params":params, "id":body["id"]}))
}

struct Fixture {
    lms: LmsAdapter,
    lab: Arc<Mutex<Lab>>,
    server: JoinHandle<()>,
    old_config: Option<OsString>,
    _config: tempfile::TempDir,
}

impl Fixture {
    async fn new(source: Room, target: Room) -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let config = tempfile::tempdir().unwrap();
        let old_config = std::env::var_os("UHC_CONFIG_DIR");
        std::env::set_var("UHC_CONFIG_DIR", config.path());
        let lab = Arc::new(Mutex::new(Lab {
            rooms: [source, target],
            players: json!({"count":2, "players_loop":[
                {"playerid":A, "connected":"1", "model":"squeezelite", "name":"Study"},
                {"playerid":B, "connected":1, "model":"squeezelite", "name":"Kitchen"}
            ]}),
            max_tracks: 500,
            fault: Fault::None,
            writes: Vec::new(),
            started: Vec::new(),
            destination_read: false,
        }));
        let app = Router::new()
            .route("/jsonrpc.js", post(rpc))
            .with_state(lab.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let lms = LmsAdapter::new(create_bus());
        lms.configure(address.ip().to_string(), Some(address.port()), None, None)
            .await;
        Self {
            lms,
            lab,
            server,
            old_config,
            _config: config,
        }
    }

    async fn guarded(&self, zone: &str) -> Value {
        let page = self
            .lms
            .content("queue_read", &json!({"zone_id":zone, "limit":1}))
            .await
            .unwrap();
        assert!(!page.to_string().contains(PRIVATE));
        json!({"zone_id":FROM, "target_zone_id":TO,
            "queue_ref":page["queue_ref"], "queue_revision":page["queue_revision"]})
    }

    async fn confirmed(&self, operation: &str, params: &Value) {
        let result = self.lms.content(operation, params).await.unwrap();
        assert_eq!(result["status"], "confirmed");
        assert!(!result.to_string().contains(PRIVATE));
    }

    async fn refused(&self, operation: &str, params: &Value) {
        let error = self.lms.content(operation, params).await.unwrap_err();
        assert!(!format!("{error:#}").contains(PRIVATE));
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
        if let Some(old) = &self.old_config {
            std::env::set_var("UHC_CONFIG_DIR", old);
        } else {
            std::env::remove_var("UHC_CONFIG_DIR");
        }
    }
}

fn active() -> Room {
    Room::new(&[11, 22, 11, 33], 1, "play", 61.25)
}

fn paused() -> Room {
    Room::new(&[44, 55, 66], 2, "pause", 11.5)
}

fn empty() -> Room {
    Room::new(&[], 0, "stop", 0.0)
}

fn pair() -> Value {
    json!({"zone_id":FROM, "target_zone_id":TO})
}

#[tokio::test]
#[serial_test::serial]
async fn move_to_empty_room_carries_history_duplicates_and_seek_before_clear() {
    let f = Fixture::new(active(), empty()).await;
    f.confirmed("queue_transfer", &pair()).await;
    let lab = f.lab.lock().unwrap();
    let [a, b] = &lab.rooms;
    assert!(a.tracks.is_empty());
    assert_eq!(a.mode, "stop");
    assert_eq!(b.tracks, active().tracks);
    assert_eq!((b.cursor, b.mode), (1, "play"));
    assert!((b.time - 61.25).abs() <= 1.0);
    assert_eq!(lab.started, [1]);
}

#[tokio::test]
#[serial_test::serial]
async fn copy_to_an_empty_room_keeps_the_source_inactive_and_unchanged() {
    let mut room = Room::new(&[10], 0, "pause", 5.0);
    let stream = "https://radio.invalid/a,b?token=private";
    room.tracks[0] = stream.to_owned();
    let f = Fixture::new(room, empty()).await;
    let result = f.lms.content("queue_copy", &pair()).await.unwrap();
    assert_eq!(result["status"], "confirmed");
    assert!(!result.to_string().contains("token"));
    let lab = f.lab.lock().unwrap();
    assert!(lab.writes.iter().all(|(room, _)| *room == 1));
    assert!(lab.started.is_empty());
    assert_eq!(lab.rooms[0].mode, "pause");
    assert_eq!(lab.rooms[1].tracks, [stream]);
    assert_eq!(lab.rooms[1].mode, "stop");
}

#[tokio::test]
#[serial_test::serial]
async fn confirmed_move_can_replace_a_paused_current_item_with_no_upcoming_tracks() {
    let f = Fixture::new(active(), Room::new(&[44], 0, "pause", 5.0)).await;
    f.refused("queue_transfer", &pair()).await;
    assert!(f.lab.lock().unwrap().writes.is_empty());
    f.confirmed("queue_transfer", &f.guarded(TO).await).await;
    let lab = f.lab.lock().unwrap();
    assert!(lab.rooms[0].tracks.is_empty());
    assert_eq!(lab.rooms[1].tracks, active().tracks);
    assert_eq!(lab.rooms[1].cursor, 1);
    assert_eq!(lab.rooms[1].mode, "play");
}

#[tokio::test]
#[serial_test::serial]
async fn copying_paused_music_over_a_playing_room_never_starts_a_song() {
    let f = Fixture::new(paused(), active()).await;
    f.confirmed("queue_copy", &f.guarded(TO).await).await;
    let lab = f.lab.lock().unwrap();
    assert!(lab.writes.iter().all(|(room, _)| *room == 1));
    assert!(lab.started.is_empty());
    assert_eq!(lab.rooms[0].mode, "pause");
    for room in &lab.rooms {
        assert_eq!(room.tracks, paused().tracks);
        assert_eq!(room.cursor, 2);
        assert_ne!(room.mode, "play");
    }
}

#[tokio::test]
#[serial_test::serial]
async fn swap_exchanges_cursors_and_inactivity_even_with_shared_tracks() {
    let other = || Room::new(&[33, 44, 11], 2, "pause", 1.0);
    let f = Fixture::new(active(), other()).await;
    f.confirmed("queue_swap", &f.guarded(TO).await).await;
    let lab = f.lab.lock().unwrap();
    let [a, b] = &lab.rooms;
    assert_eq!(a.tracks, other().tracks);
    assert_eq!(a.cursor, 2);
    assert_ne!(a.mode, "play");
    assert_eq!(b.tracks, active().tracks);
    assert_eq!((b.cursor, b.mode), (1, "play"));
    assert!((b.time - 61.25).abs() <= 1.0);
    assert_eq!(lab.started, [1]);
}

#[tokio::test]
#[serial_test::serial]
async fn swapping_two_playing_rooms_seeks_each_to_the_other_position() {
    let other = || Room::new(&[44, 55, 66], 2, "play", 15.5);
    let f = Fixture::new(active(), other()).await;
    f.confirmed("queue_swap", &f.guarded(TO).await).await;
    let lab = f.lab.lock().unwrap();
    for (room, expected) in lab.rooms.iter().zip([other(), active()]) {
        assert_eq!(room.tracks, expected.tracks);
        assert_eq!(room.cursor, expected.cursor);
        assert_eq!(room.mode, "play");
        assert!((room.time - expected.time).abs() <= 1.0);
    }
}

#[tokio::test]
#[serial_test::serial]
async fn an_ignored_stop_must_not_start_the_paused_queue() {
    let f = Fixture::new(paused(), active()).await;
    f.lab.lock().unwrap().fault = Fault::IgnoreStop;
    f.refused("queue_transfer", &f.guarded(TO).await).await;
    let lab = f.lab.lock().unwrap();
    assert!(lab.started.is_empty());
    assert_eq!(lab.rooms[0].tracks, paused().tracks);
    assert_eq!(lab.rooms[0].mode, "pause");
    assert!(lab.rooms[1].tracks.starts_with(&active().tracks));
}

#[tokio::test]
#[serial_test::serial]
async fn replacement_needs_both_fresh_destination_proofs_even_when_paused() {
    let f = Fixture::new(active(), paused()).await;
    let mut partial = f.guarded(TO).await;
    let mut forged = partial.clone();
    forged["queue_ref"] = json!("forged");
    partial["queue_revision"] = Value::Null;
    for params in [pair(), partial, forged, f.guarded(FROM).await] {
        for op in ["queue_transfer", "queue_copy", "queue_swap"] {
            f.refused(op, &params).await;
        }
    }
    let stale = f.guarded(TO).await;
    f.lab.lock().unwrap().rooms[1].generation += 1;
    f.refused("queue_transfer", &stale).await;
    f.lab.lock().unwrap().rooms[1] = empty();
    f.refused("queue_copy", &stale).await;
    f.refused("queue_swap", &f.guarded(TO).await).await;
    f.lab.lock().unwrap().rooms[0] = empty();
    f.refused("queue_transfer", &pair()).await;
    assert!(f.lab.lock().unwrap().writes.is_empty());
}

#[tokio::test]
#[serial_test::serial]
async fn aliases_disconnections_groups_and_unreliable_snapshots_never_write() {
    let f = Fixture::new(active(), empty()).await;
    for id in [FROM, "lms:02:00:00:00:AA:01", "lms:Study", "roon:other"] {
        f.refused(
            "queue_transfer",
            &json!({"zone_id":FROM,"target_zone_id":id}),
        )
        .await;
    }
    for (which, extra) in [
        (0, json!({"player_connected":0})),
        (1, json!({"sync_master":B})),
        (0, json!({"sync_slaves":B})),
        (0, json!({"playlist_loop":[]})),
        (0, json!({"time":null})),
        (0, json!({"can_seek":0})),
        (1, json!({"mode":"play"})),
        (1, json!({"playlist shuffle":1})),
    ] {
        f.lab.lock().unwrap().rooms[which].extra = extra;
        f.refused("queue_transfer", &pair()).await;
        f.lab.lock().unwrap().rooms[which].extra = json!({});
    }
    f.lab.lock().unwrap().players["players_loop"][1]["model"] = json!("group");
    f.refused("queue_copy", &pair()).await;
    f.lab.lock().unwrap().players["players_loop"][1]["model"] = json!("squeezelite");
    f.lab.lock().unwrap().players["players_loop"][0]["connected"] = json!(0);
    f.refused("queue_copy", &pair()).await;
    assert!(f.lab.lock().unwrap().writes.is_empty());
}

#[tokio::test]
#[serial_test::serial]
async fn an_unverified_destination_or_a_changed_source_never_clears_or_replays() {
    for fault in [
        Fault::BadOrder,
        Fault::MissedSeek,
        Fault::StaleSource,
        Fault::LostTargetAck,
        Fault::GroupOnArrival,
    ] {
        let f = Fixture::new(active(), empty()).await;
        f.lab.lock().unwrap().fault = fault;
        f.refused("queue_transfer", &pair()).await;
        let lab = f.lab.lock().unwrap();
        assert!(lab.writes.iter().all(|(room, _)| *room == 1));
        assert_eq!(
            lab.writes
                .iter()
                .filter(|(_, c)| c[1] == "addtracks")
                .count(),
            1
        );
        assert!(lab.started.len() <= 1);
    }
}

#[tokio::test]
#[serial_test::serial]
async fn an_unconfirmed_clear_is_an_error_not_a_second_clear() {
    let f = Fixture::new(active(), empty()).await;
    f.lab.lock().unwrap().fault = Fault::IgnoreClear;
    f.refused("queue_transfer", &pair()).await;
    let lab = f.lab.lock().unwrap();
    assert_eq!(
        lab.writes.iter().filter(|(_, c)| c[1] == "clear").count(),
        1
    );
    assert_eq!(lab.rooms[0].tracks, lab.rooms[1].tracks);
}

#[tokio::test]
#[serial_test::serial]
async fn swap_checks_staging_capacity_and_keeps_both_lists_on_second_leg_failure() {
    let f = Fixture::new(active(), paused()).await;
    let params = f.guarded(TO).await;
    f.lab.lock().unwrap().max_tracks = 5; // LMS would silently evict history to make space.
    f.refused("queue_swap", &params).await;
    assert!(f.lab.lock().unwrap().writes.is_empty());
    f.lab.lock().unwrap().max_tracks = 500;
    f.lab.lock().unwrap().fault = Fault::LostSourceAck;
    f.refused("queue_swap", &params).await;
    let lab = f.lab.lock().unwrap();
    assert_eq!(
        lab.rooms[1].tracks,
        [paused().tracks, active().tracks].concat()
    );
    assert_eq!(lab.writes.iter().filter(|(room, _)| *room == 0).count(), 1);
}
