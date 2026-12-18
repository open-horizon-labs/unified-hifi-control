//! End-to-end cue behavior against a scripted room: what was written, in what order,
//! and what the host is told. The room applies writes the way a player would.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::lineup::Player;
use super::model::{DiscoveryPage, Event, QueuePage, Room, Track};
use super::{Performance, Timing};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Apply,
    /// Someone else appends a row just before ours lands.
    Foreign,
    /// The interfering row is removed after the first proof read.
    TransientForeign,
    /// Roon applied the action, but its browse reply opened another list.
    MenuAfterWrite,
    Fail,
}

struct World {
    room: Room,
    upcoming: Vec<Track>,
    /// The queue can disagree with the room projection during a transition.
    queue_current: Option<Track>,
    queue_reads: usize,
    pause_on_queue_read: Option<usize>,
    /// Every play target the room knows, by id.
    catalog: Vec<Track>,
    search: Vec<Track>,
    library: Vec<Track>,
    page: usize,
    mix: Vec<Track>,
    mix_queries: Vec<String>,
    events: Vec<Event>,
    writes: Vec<(String, bool)>,
    mode: Mode,
    /// Writes after this many are ignored.
    honored: usize,
    /// Play now replaces the queue (Roon) instead of inserting before it.
    replace: bool,
}

struct Fake {
    world: Mutex<World>,
    gate: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
}

fn track(room: &str, id: &str, title: &str, artist: &str) -> Track {
    Track {
        id: format!("{room}|{id}"),
        title: title.into(),
        artist: artist.into(),
        kind: Some("track".into()),
        ..Track::default()
    }
}

fn row(title: &str, artist: &str) -> Track {
    Track {
        title: title.into(),
        artist: artist.into(),
        ..Track::default()
    }
}

fn room(id: &str) -> Room {
    Room {
        id: id.into(),
        name: "Den".into(),
        playing: true,
        current: Some(row("Opening", "A")),
        output_id: Some("out".into()),
        can_read_queue: true,
        can_search: true,
        can_queue: true,
    }
}

impl Fake {
    fn new(room: Room) -> Self {
        Self {
            world: Mutex::new(World {
                room,
                upcoming: Vec::new(),
                queue_current: None,
                queue_reads: 0,
                pause_on_queue_read: None,
                catalog: Vec::new(),
                search: Vec::new(),
                library: Vec::new(),
                page: usize::MAX,
                mix: Vec::new(),
                mix_queries: Vec::new(),
                events: Vec::new(),
                writes: Vec::new(),
                mode: Mode::Apply,
                honored: usize::MAX,
                replace: true,
            }),
            gate: Mutex::new(None),
        }
    }

    fn with(&self, change: impl FnOnce(&mut World)) {
        change(&mut self.world.lock().unwrap());
    }

    fn writes(&self) -> Vec<(String, bool)> {
        self.world.lock().unwrap().writes.clone()
    }

    fn titles(&self) -> Vec<String> {
        self.world
            .lock()
            .unwrap()
            .upcoming
            .iter()
            .map(|t| t.title.clone())
            .collect()
    }

    /// The current recording ends and the next queued one starts.
    fn advance(&self) {
        self.with(|w| {
            let next = w.upcoming.remove(0);
            w.room.current = Some(next);
        });
    }

    /// Hold the next write until released. Returns (entered, release).
    fn hold(&self) -> (Arc<Notify>, Arc<Notify>) {
        let pair = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        *self.gate.lock().unwrap() = Some(pair.clone());
        pair
    }
}

impl Player for Fake {
    async fn rooms(&self) -> Result<Vec<Room>> {
        Ok(vec![self.world.lock().unwrap().room.clone()])
    }

    async fn queue(&self, _room: &str, offset: u64) -> Result<QueuePage> {
        let mut w = self.world.lock().unwrap();
        if !w.room.can_read_queue {
            bail!("No queue.");
        }
        let rows: Vec<Track> = w
            .queue_current
            .as_ref()
            .or(w.room.current.as_ref())
            .into_iter()
            .chain(&w.upcoming)
            .cloned()
            .collect();
        w.queue_reads += 1;
        if w.pause_on_queue_read == Some(w.queue_reads) {
            w.room.playing = false;
        }
        if offset == 0 && w.mode == Mode::TransientForeign && !w.writes.is_empty() {
            w.upcoming.retain(|row| row.title != "Intruder");
        }
        let start = offset as usize;
        let end = (start + 2).min(rows.len());
        Ok(QueuePage {
            items: rows[start.min(end)..end].to_vec(),
            next: (end < rows.len()).then_some(end as u64),
            partial: false,
        })
    }

    async fn search(&self, _room: &str, _query: &str) -> Result<Vec<Track>> {
        Ok(self.world.lock().unwrap().search.clone())
    }

    async fn discovery(&self, _room: &str, offset: Option<u64>) -> Result<DiscoveryPage> {
        let w = self.world.lock().unwrap();
        let start = offset.unwrap_or(0) as usize;
        let end = start.saturating_add(w.page).min(w.library.len());
        Ok(DiscoveryPage {
            offset: start as u64,
            total: w.library.len() as u64,
            consumed: (end - start) as u64,
            tracks: w.library[start..end].to_vec(),
        })
    }

    async fn mix(&self, _room: &str, query: &str) -> Result<Vec<Track>> {
        let mut w = self.world.lock().unwrap();
        w.mix_queries.push(query.into());
        Ok(w.mix.clone())
    }

    async fn events(&self, _room: &str) -> Result<Vec<Event>> {
        Ok(self.world.lock().unwrap().events.clone())
    }

    async fn play(&self, _room: &str, id: &str, enqueue: bool) -> Result<()> {
        let gate = self.gate.lock().unwrap().take();
        if let Some((entered, release)) = gate {
            entered.notify_one();
            release.notified().await;
        }
        let mut w = self.world.lock().unwrap();
        w.writes.push((id.into(), enqueue));
        if w.writes.len() > w.honored {
            // Accepted, but nothing ever changes in the room.
            return Ok(());
        }
        match w.mode {
            Mode::Fail => bail!("The player refused the request."),
            Mode::Foreign | Mode::TransientForeign => w.upcoming.push(row("Intruder", "Z")),
            Mode::Apply | Mode::MenuAfterWrite => {}
        }
        let target = w
            .catalog
            .iter()
            .chain(&w.search)
            .chain(&w.library)
            .chain(&w.mix)
            .find(|t| t.id == id)
            .cloned()
            .ok_or_else(|| anyhow!("Unknown reference."))?;
        let mut rows: Vec<Track> = if target.kind.as_deref() == Some("album") {
            ["One", "Two"]
                .iter()
                .map(|t| Track {
                    album: Some(target.title.clone()),
                    ..row(t, &target.artist)
                })
                .collect()
        } else {
            vec![Track {
                id: String::new(),
                kind: None,
                ..target
            }]
        };
        if enqueue {
            w.upcoming.extend(rows);
        } else {
            w.room.current = Some(rows.remove(0));
            w.room.playing = true;
            if !w.replace {
                rows.append(&mut w.upcoming);
            }
            w.upcoming = rows;
        }
        if w.mode == Mode::MenuAfterWrite {
            bail!("Roon returned another menu instead of invoking the action.");
        }
        Ok(())
    }
}

fn perf() -> Performance {
    Performance::with(
        Timing {
            confirm: Duration::from_millis(40),
            poll: Duration::from_millis(1),
        },
        7,
    )
}

async fn cue(perf: &Performance, fake: &Fake, request: Value) -> Value {
    perf.cue(fake, request).await.unwrap()
}

fn stages(reply: &Value) -> Vec<String> {
    reply["trace"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["stage"].as_str().unwrap().to_owned())
        .collect()
}

fn library_room() -> Fake {
    let fake = Fake::new(room("roon:z"));
    let r = "roon:z";
    fake.with(|w| {
        w.library = vec![
            track(r, "1", "Opening", "A"),
            track(r, "2", "Bad", "B"),
            track(r, "3", "Hurt", "Johnny Cash"),
            track(r, "4", "Fresh", "C"),
            track(r, "5", "Other", "D"),
        ];
        w.events = serde_json::from_value(json!([
            {"roomID":r,"title":"Bad","artist":"B","startedAt":10,"feedback":"dislike"},
            {"roomID":r,"title":"Opening","artist":"A","startedAt":20,"observedSeconds":200}
        ]))
        .unwrap();
        w.upcoming = vec![row("Displaced", "Q")];
    });
    fake
}

#[tokio::test]
async fn surprise_plays_one_library_pick_and_owns_exactly_one_refill() {
    let fake = library_room();
    let perf = perf();
    let reply = cue(
        &perf,
        &fake,
        json!({"op":"cue","room":"roon:z","action":"surprise",
               "profile":"- Avoid unless requested: Hurt by Johnny Cash","sequence":1}),
    )
    .await;
    let writes = fake.writes();
    assert_eq!(writes.len(), 2, "{reply}");
    assert!(!writes[0].1 && writes[1].1);
    let first = reply["tracks"][0]["title"].as_str().unwrap();
    let next = reply["next"]["title"].as_str().unwrap();
    let mut picks = vec![first, next];
    picks.sort_unstable();
    // Never the current recording, a disliked one, the listener's avoid list or the displaced queue.
    assert_eq!(picks, ["Fresh", "Other"]);
    assert_eq!(reply["active"], true);
    assert!(stages(&reply).contains(&"Playback confirmed".to_owned()));
    assert!(stages(&reply).contains(&"Queue confirmed".to_owned()));
    assert!(reply.get("confirmation").is_none());
}

#[tokio::test]
async fn library_discovery_prefers_the_local_profile_without_leaving_the_library() {
    let fake = library_room();
    fake.with(|w| w.library[3].genre = Some("Hard Bop, Jazz".into()));
    let perf = perf();
    let reply = cue(
        &perf,
        &fake,
        json!({"room":"roon:z","action":"surprise",
               "profile":"- Styles: Jazz\n- Avoid unless requested: Hurt by Johnny Cash"}),
    )
    .await;
    assert_eq!(reply["tracks"][0]["title"], "Fresh", "{reply}");
    assert_eq!(reply["next"]["title"], "Other", "{reply}");
    assert!(fake.world.lock().unwrap().mix_queries.is_empty());
}

#[tokio::test]
async fn clearing_taste_while_idle_changes_the_next_mix_refill() {
    let fake = Fake::new(room("lms:p"));
    fake.with(|w| {
        w.mix = vec![
            track("lms:p", "0", "Instrumental", "C"),
            track("lms:p", "1", "One", "B"),
            track("lms:p", "2", "Two", "B"),
        ];
    });
    let perf = perf();
    let first = cue(
        &perf,
        &fake,
        json!({"room":"lms:p","action":"surprise",
               "profile":"- Artists: B\n- Avoid unless requested: Instrumental"}),
    )
    .await;
    assert_eq!(first["tracks"][0]["title"], "One", "{first}");
    assert_eq!(first["next"]["title"], "Two", "{first}");
    cue(
        &perf,
        &fake,
        json!({"room":"lms:p","action":"observe","profile":""}),
    )
    .await;
    fake.advance();
    let next = cue(&perf, &fake, json!({"room":"lms:p","action":"observe"})).await;
    assert_eq!(next["next"]["title"], "Instrumental", "{next}");
    assert_eq!(fake.world.lock().unwrap().mix_queries, ["B", "B", ""]);
}

#[tokio::test]
async fn requested_artist_constrains_the_opener_and_each_refill() {
    let fake = Fake::new(room("lms:p"));
    fake.with(|w| {
        w.mix = vec![
            track("lms:p", "1", "Queen", "Unrelated"),
            track("lms:p", "2", "Somebody to Love", "Queen"),
            track("lms:p", "3", "Killer Queen", "Covers"),
            track("lms:p", "4", "Under Pressure", "Queen & David Bowie"),
            track("lms:p", "5", "Queen of Hearts", "Juice Newton"),
            track("lms:p", "6", "Bicycle Race", "Queen"),
        ];
    });
    let perf = perf();
    let first = cue(
        &perf,
        &fake,
        json!({
            "room":"lms:p", "action":"surprise", "query":"Queen", "requiredArtist":"Queen"
        }),
    )
    .await;
    assert_eq!(first["tracks"][0]["title"], "Somebody to Love", "{first}");
    assert_eq!(fake.titles(), ["Under Pressure"]);
    fake.advance();
    cue(&perf, &fake, json!({"room":"lms:p","action":"observe"})).await;
    assert_eq!(fake.titles(), ["Bicycle Race"]);
}

#[tokio::test]
async fn artist_and_theme_both_constrain_the_set_even_when_search_matches_loosely() {
    let fake = Fake::new(room("roon:z"));
    fake.with(|w| {
        w.mix = vec![
            track("roon:z", "1", "Christmas", "POLKADOT STINGRAY"),
            track("roon:z", "2", "Fields of Gold", "Sting"),
            track("roon:z", "3", "Christmas at Sea", "Sting, Mary Macmaster"),
            track("roon:z", "4", "Every Breath You Take", "Sting"),
            track(
                "roon:z",
                "5",
                "Silent Night (Christmas Is Coming)",
                "Sting, Shaggy",
            ),
        ];
        w.search = w.mix.clone();
    });
    let perf = perf();
    let preview = cue(
        &perf,
        &fake,
        json!({
            "room":"roon:z", "action":"preview", "query":"Sting Christmas", "requiredArtist":"Sting"
        }),
    )
    .await;
    assert!(fake.writes().is_empty());
    let first = cue(
        &perf,
        &fake,
        json!({
            "room":"roon:z", "action":"surprise", "query":"Sting Christmas", "requiredArtist":"Sting"
        }),
    )
    .await;
    assert_eq!(first["tracks"][0]["title"], "Christmas at Sea", "{first}");
    assert_eq!(fake.titles(), ["Silent Night (Christmas Is Coming)"]);
    assert_eq!(preview["tracks"].as_array().unwrap().len(), 2);
    assert_eq!(preview["tracks"][0]["title"], first["tracks"][0]["title"]);
    assert_eq!(preview["tracks"][1]["title"], first["next"]["title"]);
    fake.advance();
    cue(&perf, &fake, json!({"room":"roon:z","action":"observe"})).await;
    assert!(fake.titles().is_empty());
}

#[tokio::test]
async fn observe_refills_after_a_natural_advance_and_lets_go_after_a_foreign_change() {
    let fake = library_room();
    fake.with(|w| w.library.push(track("roon:z", "6", "Third", "E")));
    let perf = perf();
    cue(&perf, &fake, json!({"room":"roon:z","action":"surprise"})).await;
    assert_eq!(fake.writes().len(), 2);
    // Nothing moved: no write.
    let idle = cue(&perf, &fake, json!({"room":"roon:z","action":"observe"})).await;
    assert_eq!(fake.writes().len(), 2);
    assert_eq!(idle["active"], true);
    fake.advance();
    let refill = cue(&perf, &fake, json!({"room":"roon:z","action":"observe"})).await;
    assert_eq!(fake.writes().len(), 3, "{refill}");
    assert!(fake.writes()[2].1);
    assert_eq!(refill["active"], true);
    assert_eq!(refill["receipt"], "queued");
    fake.advance();
    // The listener started something else: the DJ stops without touching the queue.
    fake.with(|w| w.room.current = Some(row("Their pick", "Y")));
    let changed = cue(&perf, &fake, json!({"room":"roon:z","action":"observe"})).await;
    assert_eq!(fake.writes().len(), 3);
    assert_eq!(changed["active"], false);
    assert_eq!(
        changed["notice"],
        "Playback changed. I left the queue alone."
    );
    let after = cue(&perf, &fake, json!({"room":"roon:z","action":"observe"})).await;
    assert_eq!(after["notice"], "");
    assert_eq!(fake.writes().len(), 3);
}

#[tokio::test]
async fn a_pause_ends_the_set_and_an_exhausted_library_says_so() {
    let fake = library_room();
    let perf = perf();
    // With no profile exclusions, Hurt, Fresh and Other are all eligible.
    cue(&perf, &fake, json!({"room":"roon:z","action":"surprise"})).await;
    fake.advance();
    let refill = cue(&perf, &fake, json!({"room":"roon:z","action":"observe"})).await;
    assert_eq!(refill["active"], true);
    assert_eq!(fake.writes().len(), 3);
    fake.advance();
    let done = cue(&perf, &fake, json!({"room":"roon:z","action":"observe"})).await;
    assert_eq!(done["active"], false);
    assert_eq!(done["receipt"], "finished");
    assert!(
        done["notice"].as_str().unwrap().contains("No more matches"),
        "{done}"
    );
    assert_eq!(fake.writes().len(), 3);

    let fake = library_room();
    fake.with(|w| w.library.push(track("roon:z", "6", "Third", "E")));
    cue(&perf, &fake, json!({"room":"roon:z","action":"surprise"})).await;
    fake.with(|w| w.room.playing = false);
    let paused = cue(&perf, &fake, json!({"room":"roon:z","action":"observe"})).await;
    assert_eq!(paused["active"], false);
    assert_eq!(fake.writes().len(), 2);
}

#[tokio::test]
async fn library_browsing_wraps_from_a_random_row_through_the_whole_catalog() {
    let fake = library_room();
    fake.with(|w| {
        w.page = 2;
        // Only the last page has anything eligible.
        w.library.truncate(3);
        w.library.push(track("roon:z", "9", "Late", "L"));
    });
    let perf = perf();
    let reply = cue(
        &perf,
        &fake,
        json!({"room":"roon:z","action":"surprise",
        "profile":"- Avoid unless requested: Hurt by Johnny Cash"}),
    )
    .await;
    assert_eq!(reply["tracks"][0]["title"], "Late", "{reply}");
    assert_eq!(
        stages(&reply)
            .iter()
            .filter(|s| *s == "Roon library")
            .count(),
        4
    );
}

#[tokio::test]
async fn after_current_asks_first_and_accept_refuses_a_changed_queue() {
    let fake = Fake::new(room("lms:p"));
    let pick = track("lms:p", "t", "Wanted", "W");
    fake.with(|w| {
        w.upcoming = vec![row("Theirs", "T")];
        w.catalog = vec![pick.clone()];
    });
    let perf = perf();
    let request = json!({"room":"lms:p","action":"afterCurrent","tracks":[pick]});
    let asked = cue(&perf, &fake, request.clone()).await;
    assert_eq!(
        asked["confirmation"],
        "“Theirs” is next in Den. “Wanted” would go at the end."
    );
    assert!(fake.writes().is_empty());
    let preview = cue(
        &perf,
        &fake,
        json!({"room":"lms:p","action":"preview","query":"Wanted"}),
    )
    .await;
    assert_eq!(preview["confirmation"], asked["confirmation"]);
    assert!(fake.writes().is_empty());
    // A passive check never runs while the listener is deciding.
    cue(&perf, &fake, json!({"room":"lms:p","action":"observe"})).await;
    fake.with(|w| w.upcoming.push(row("Sneaked in", "S")));
    let refused = cue(&perf, &fake, json!({"room":"lms:p","action":"accept"})).await;
    assert!(
        refused["notice"].as_str().unwrap().contains("changed"),
        "{refused}"
    );
    assert!(fake.writes().is_empty());
    assert!(refused.get("confirmation").is_none());
    let nothing = cue(&perf, &fake, json!({"room":"lms:p","action":"accept"})).await;
    assert_eq!(nothing["notice"], "Nothing is waiting for confirmation.");

    cue(&perf, &fake, request).await;
    let accepted = cue(&perf, &fake, json!({"room":"lms:p","action":"accept"})).await;
    assert_eq!(fake.writes(), [("lms:p|t".to_owned(), true)]);
    assert_eq!(fake.titles(), ["Theirs", "Sneaked in", "Wanted"]);
    assert_eq!(
        accepted["notice"],
        "Added “Wanted” by W to the end of the queue."
    );
    assert_eq!(accepted["active"], false);
}

#[tokio::test]
async fn model_cues_cannot_adopt_a_queue_edited_while_thinking() {
    for action in ["play", "surprise"] {
        let fake = library_room();
        let perf = perf();
        let snapshot = json!({"room":"roon:z","action":"snapshot"});
        let guard = cue(&perf, &fake, snapshot.clone()).await["guard"].clone();
        let mut request = json!({
            "room":"roon:z", "action":action, "guard":guard,
            "tracks":[track("roon:z","4","Fresh","C")]
        });
        fake.with(|w| w.upcoming.push(row("My choice", "Me")));
        let refused = cue(&perf, &fake, request.clone()).await;
        assert!(
            refused["notice"].as_str().unwrap().contains("changed"),
            "{refused}"
        );
        assert_eq!(fake.titles(), ["Displaced", "My choice"]);
        assert!(fake.writes().is_empty());

        request["guard"] = cue(&perf, &fake, snapshot.clone()).await["guard"].clone();
        cue(&perf, &fake, json!({"action":"end"})).await;
        let cancelled = cue(&perf, &fake, request.clone()).await;
        assert_eq!(cancelled["stale"], true);
        assert!(fake.writes().is_empty());

        request["guard"] = cue(&perf, &fake, snapshot).await["guard"].clone();
        cue(&perf, &fake, request.clone()).await;
        assert!(!fake.writes()[0].1);
        let sent = fake.writes();
        let replay = cue(&perf, &fake, request).await;
        assert_eq!(replay["stale"], true);
        assert_eq!(fake.writes(), sent);
    }
}

#[tokio::test]
async fn after_current_with_an_empty_queue_sends_without_asking() {
    let fake = Fake::new(room("lms:p"));
    let pick = track("lms:p", "t", "Wanted", "W");
    fake.with(|w| w.catalog = vec![pick.clone()]);
    let perf = perf();
    let reply = cue(
        &perf,
        &fake,
        json!({"room":"lms:p","action":"afterCurrent","tracks":[pick]}),
    )
    .await;
    assert!(reply.get("confirmation").is_none());
    assert_eq!(fake.titles(), ["Wanted"]);
}

#[tokio::test]
async fn a_later_occurrence_of_the_current_song_does_not_prove_the_next_slot() {
    let fake = Fake::new(room("lms:p"));
    let pick = track("lms:p", "t", "Wanted", "W");
    fake.with(|w| {
        w.catalog = vec![pick.clone()];
        w.queue_current = Some(row("New current", "N"));
        w.upcoming = vec![row("Opening", "A")];
    });
    let reply = cue(
        &perf(),
        &fake,
        json!({"room":"lms:p","action":"afterCurrent","tracks":[pick]}),
    )
    .await;
    assert!(reply["notice"]
        .as_str()
        .unwrap()
        .starts_with("I can’t see the queue"));
    assert!(fake.writes().is_empty());
}

#[tokio::test]
async fn pausing_during_the_final_queue_read_prevents_the_write() {
    let fake = Fake::new(room("lms:p"));
    let pick = track("lms:p", "t", "Wanted", "W");
    fake.with(|w| {
        w.catalog = vec![pick.clone()];
        w.pause_on_queue_read = Some(2);
    });
    let reply = cue(
        &perf(),
        &fake,
        json!({"room":"lms:p","action":"afterCurrent","tracks":[pick]}),
    )
    .await;
    assert!(reply["notice"].as_str().unwrap().contains("didn’t send"));
    assert!(fake.writes().is_empty());
}

#[tokio::test]
async fn roon_verifies_play_and_append_after_an_ambiguous_reply_without_retrying() {
    let fake = library_room();
    fake.with(|w| w.mode = Mode::MenuAfterWrite);
    let reply = cue(&perf(), &fake, json!({"room":"roon:z","action":"surprise"})).await;
    assert_eq!(reply["active"], true, "{reply}");
    assert_eq!(fake.writes().len(), 2);
    assert_eq!(fake.titles(), [reply["next"]["title"].as_str().unwrap()]);
    assert!(stages(&reply).contains(&"Playback confirmed".to_owned()));
    assert!(stages(&reply).contains(&"Queue confirmed".to_owned()));
    assert!(!reply["notice"].as_str().unwrap().contains("menu"));
    assert_eq!(reply["receipt"], "playing");
}

#[tokio::test]
async fn roon_cannot_prove_a_failed_write_from_preexisting_playback_or_an_unreadable_queue() {
    for action in ["play", "append"] {
        let fake = Fake::new(room("roon:z"));
        fake.with(|w| {
            w.mode = Mode::Fail;
            w.room.can_read_queue = false;
        });
        let pick = track("roon:z", "t", "Opening", "A");
        let reply = cue(
            &perf(),
            &fake,
            json!({"room":"roon:z","action":action,"tracks":[pick]}),
        )
        .await;
        let notice = reply["notice"].as_str().unwrap();
        if action == "play" {
            assert!(notice.contains("Couldn’t confirm"), "{reply}");
        } else {
            assert!(notice.contains("Couldn’t read the queue"), "{reply}");
        }
        assert_eq!(fake.writes().len(), 1);
        assert!(reply.get("tracks").is_none());
    }
}

#[tokio::test]
async fn a_set_reports_its_confirmed_opener_if_the_first_refill_fails() {
    let fake = library_room();
    fake.with(|w| w.honored = 1);
    let perf = perf();
    let reply = cue(&perf, &fake, json!({"room":"roon:z","action":"surprise"})).await;
    let opener = reply["tracks"][0]["title"].as_str().unwrap();
    let notice = reply["notice"].as_str().unwrap();
    assert!(reply.get("receipt").is_none(), "{reply}");
    assert!(
        notice.starts_with(&format!("Playing “{opener}”")) && notice.contains("Couldn’t confirm"),
        "{reply}"
    );
    assert_eq!(reply["active"], false);
    cue(&perf, &fake, json!({"room":"roon:z","action":"observe"})).await;
    assert_eq!(fake.writes().len(), 2);
}

#[tokio::test]
async fn a_partial_play_reports_exactly_what_was_sent_and_never_retries() {
    let fake = Fake::new(room("lms:p"));
    let tracks: Vec<Track> = ["1", "2", "3"]
        .iter()
        .map(|id| track("lms:p", id, &format!("Song {id}"), "S"))
        .collect();
    fake.with(|w| {
        w.catalog = tracks.clone();
        w.honored = 1;
    });
    let perf = perf();
    let reply = cue(
        &perf,
        &fake,
        json!({"room":"lms:p","action":"play","tracks":tracks}),
    )
    .await;
    assert_eq!(fake.writes().len(), 2);
    assert!(
        reply["notice"]
            .as_str()
            .unwrap()
            .starts_with("Sent 1 of 3 to Den. Couldn’t confirm “Song 2” by S in Den."),
        "{reply}"
    );
    assert_eq!(reply["tracks"].as_array().unwrap().len(), 1);
    assert!(reply.get("receipt").is_none(), "{reply}");
    assert!(
        stages(&reply).contains(&"Stopped".to_owned())
            || stages(&reply).contains(&"Unconfirmed".to_owned())
    );
}

#[tokio::test]
async fn play_now_then_queue_the_rest_proving_each_position() {
    let fake = Fake::new(room("lms:p"));
    let tracks: Vec<Track> = ["1", "2"]
        .iter()
        .map(|id| track("lms:p", id, &format!("Song {id}"), "S"))
        .collect();
    fake.with(|w| {
        w.catalog = tracks.clone();
        w.replace = false;
        w.upcoming = vec![row("Later", "L")];
    });
    let perf = perf();
    let reply = cue(
        &perf,
        &fake,
        json!({"room":"lms:p","action":"play","tracks":tracks}),
    )
    .await;
    assert_eq!(
        reply["notice"], "Playing “Song 1” by S and queued 1 more.",
        "{reply}"
    );
    assert_eq!(reply["receipt"], "playing");
    assert_eq!(fake.titles(), ["Later", "Song 2"]);
    assert_eq!(
        fake.writes(),
        [("lms:p|1".to_owned(), false), ("lms:p|2".to_owned(), true)]
    );
}

#[tokio::test]
async fn a_foreign_tail_after_play_now_stops_the_rest_of_a_batch() {
    let fake = Fake::new(room("lms:p"));
    let picks = [
        track("lms:p", "t", "Wanted", "W"),
        track("lms:p", "u", "Another", "A"),
    ];
    fake.with(|w| {
        w.catalog = picks.to_vec();
        w.replace = false;
        w.upcoming = vec![row("Later", "L")];
        w.mode = Mode::Foreign;
    });
    let reply = cue(
        &perf(),
        &fake,
        json!({"room":"lms:p","action":"play","tracks":picks}),
    )
    .await;
    assert_eq!(fake.writes(), [("lms:p|t".to_owned(), false)]);
    assert_eq!(reply["tracks"][0]["title"], "Wanted");
    assert_eq!(
        reply["notice"],
        "Sent 1 of 2 to Den. The queue changed. I left the rest alone."
    );
}

#[tokio::test]
async fn albums_from_direct_search_are_appended_and_proven_once_settled() {
    let fake = Fake::new(room("lms:p"));
    let album = Track {
        kind: Some("album".into()),
        ..track("lms:p", "al", "Blue", "Joni")
    };
    fake.with(|w| w.catalog = vec![album.clone()]);
    let perf = perf();
    let reply = cue(
        &perf,
        &fake,
        json!({"room":"lms:p","action":"append","tracks":[album.clone()]}),
    )
    .await;
    assert_eq!(
        reply["notice"], "Added “Blue” by Joni to the end of the queue.",
        "{reply}"
    );
    assert_eq!(reply["receipt"], "queued");
    assert_eq!(fake.titles(), ["One", "Two"]);
    let played = cue(
        &perf,
        &fake,
        json!({"room":"lms:p","action":"play","tracks":[album]}),
    )
    .await;
    assert_eq!(played["notice"], "Playing “Blue” by Joni.", "{played}");
}

#[tokio::test]
async fn a_set_does_not_claim_a_foreign_tail_that_clears_after_the_opener() {
    let fake = library_room();
    fake.with(|w| {
        w.upcoming.clear();
        w.replace = false;
        w.mode = Mode::TransientForeign;
    });
    let reply = cue(&perf(), &fake, json!({"room":"roon:z","action":"surprise"})).await;
    assert_eq!(reply["active"], false, "{reply}");
    assert!(reply["notice"]
        .as_str()
        .unwrap()
        .contains("Other music is queued"));
    assert_eq!(fake.writes().len(), 1);
    assert!(fake.titles().is_empty());
}

#[tokio::test]
async fn an_opaque_collection_is_not_claimed_as_confirmed_by_a_queue_change() {
    let fake = Fake::new(room("lms:p"));
    let collection = Track {
        kind: Some("playlist".into()),
        ..track("lms:p", "p", "Friday", "")
    };
    fake.with(|w| w.catalog = vec![collection.clone()]);
    let reply = cue(
        &perf(),
        &fake,
        json!({"room":"lms:p","action":"append","tracks":[collection]}),
    )
    .await;
    assert_eq!(fake.writes(), [("lms:p|p".to_owned(), true)]);
    assert!(reply["notice"]
        .as_str()
        .unwrap()
        .contains("couldn’t confirm the collection"));
    assert!(!stages(&reply)
        .iter()
        .any(|stage| stage == "Queue confirmed"));
}

#[tokio::test]
async fn a_foreign_row_landing_with_ours_is_reported_not_retried() {
    let fake = Fake::new(room("lms:p"));
    let pick = track("lms:p", "t", "Wanted", "W");
    fake.with(|w| {
        w.catalog = vec![pick.clone()];
        w.mode = Mode::Foreign;
    });
    let perf = perf();
    let reply = cue(
        &perf,
        &fake,
        json!({"room":"lms:p","action":"append","tracks":[pick]}),
    )
    .await;
    assert_eq!(fake.writes().len(), 1);
    assert!(
        reply["notice"]
            .as_str()
            .unwrap()
            .contains("changed while sending"),
        "{reply}"
    );
}

#[tokio::test]
async fn a_batch_does_not_resume_after_an_interfering_row_disappears() {
    let fake = Fake::new(room("lms:p"));
    let picks = [
        track("lms:p", "t", "Wanted", "W"),
        track("lms:p", "u", "Another", "A"),
    ];
    fake.with(|w| {
        w.catalog = picks.to_vec();
        w.mode = Mode::TransientForeign;
    });
    let reply = cue(
        &perf(),
        &fake,
        json!({"room":"lms:p","action":"append","tracks":picks}),
    )
    .await;
    assert!(
        reply["notice"]
            .as_str()
            .unwrap()
            .contains("changed while sending"),
        "{reply}"
    );
    assert_eq!(fake.writes(), [("lms:p|t".to_owned(), true)]);
    assert_eq!(fake.titles(), ["Wanted"]);
}

#[tokio::test]
async fn refusals_happen_before_any_write() {
    let fake = Fake::new(room("lms:p"));
    let perf = perf();
    let foreign = track("lms:other", "t", "Elsewhere", "E");
    let reply = cue(
        &perf,
        &fake,
        json!({"room":"lms:p","action":"play","tracks":[foreign]}),
    )
    .await;
    assert!(reply["notice"]
        .as_str()
        .unwrap()
        .contains("came from another room"));
    let empty = cue(
        &perf,
        &fake,
        json!({"room":"lms:p","action":"append","tracks":[]}),
    )
    .await;
    assert_eq!(empty["notice"], "Choose at least one track.");
    let local = track("lms:p", "t", "Here", "H");
    fake.with(|w| w.room.can_queue = false);
    let many = cue(
        &perf,
        &fake,
        json!({"room":"lms:p","action":"play","tracks":[local.clone(), local]}),
    )
    .await;
    assert!(many["notice"]
        .as_str()
        .unwrap()
        .contains("can’t queue music"));
    fake.with(|w| {
        w.room.can_queue = true;
        w.room.playing = false;
    });
    let paused = cue(
        &perf,
        &fake,
        json!({"room":"lms:p","action":"afterCurrent","tracks":[track("lms:p","t","Here","H")]}),
    )
    .await;
    assert!(paused["notice"]
        .as_str()
        .unwrap()
        .starts_with("Resume playback"));
    fake.with(|w| w.mode = Mode::Fail);
    let refused = cue(
        &perf,
        &fake,
        json!({"room":"lms:p","action":"play","tracks":[track("lms:p","t","Here","H")]}),
    )
    .await;
    assert!(refused["notice"]
        .as_str()
        .unwrap()
        .starts_with("The player refused the request."));
    assert_eq!(fake.writes().len(), 1);
    assert!(perf
        .cue(&fake, json!({"room":"lms:p","action":"dance"}))
        .await
        .is_err());
    assert!(perf.cue(&fake, json!({"action":"play"})).await.is_err());
}

#[tokio::test]
async fn an_unreadable_queue_is_never_treated_as_empty() {
    let fake = Fake::new(room("lms:p"));
    let pick = track("lms:p", "t", "Wanted", "W");
    fake.with(|w| {
        w.room.can_read_queue = false;
        w.catalog = vec![pick.clone()];
        w.mix = vec![track("lms:p", "m", "Mixed", "M")];
    });
    let perf = perf();
    let appended = cue(
        &perf,
        &fake,
        json!({"room":"lms:p","action":"append","tracks":[pick.clone()]}),
    )
    .await;
    assert!(
        appended["notice"]
            .as_str()
            .unwrap()
            .contains("can’t show its queue"),
        "{appended}"
    );
    let next = cue(
        &perf,
        &fake,
        json!({"room":"lms:p","action":"afterCurrent","tracks":[pick]}),
    )
    .await;
    assert!(next["notice"]
        .as_str()
        .unwrap()
        .starts_with("I can’t see the queue"));
    let surprise = cue(
        &perf,
        &fake,
        json!({"room":"lms:p","action":"surprise","query":"M"}),
    )
    .await;
    assert!(appended.get("receipt").is_none(), "{appended}");
    assert!(surprise.get("receipt").is_none(), "{surprise}");
    assert_eq!(surprise["active"], false);
    assert!(
        surprise["notice"]
            .as_str()
            .unwrap()
            .contains("won’t add more"),
        "{surprise}"
    );
    assert_eq!(fake.writes().len(), 2);
}

#[tokio::test]
async fn similar_follows_the_current_artist_and_reject_drops_it_for_the_set() {
    let fake = Fake::new(room("lms:p"));
    fake.with(|w| {
        w.mix = vec![
            track("lms:p", "0", "Opening", "A"),
            // An incidental title match is ranked ahead by the memory mix.
            track("lms:p", "2", "Elsewhere", "B"),
            track("lms:p", "1", "Second", "A"),
        ];
    });
    let perf = perf();
    let similar = cue(&perf, &fake, json!({"room":"lms:p","action":"similar"})).await;
    // Playing, so the pick follows the current recording instead of interrupting it.
    assert_eq!(fake.writes(), [("lms:p|1".to_owned(), true)], "{similar}");
    assert_eq!(similar["active"], true);
    assert_eq!(similar["next"]["title"], "Second");
    let rejected = cue(&perf, &fake, json!({"room":"lms:p","action":"reject"})).await;
    assert_eq!(
        fake.writes()[1],
        ("lms:p|2".to_owned(), false),
        "{rejected}"
    );
    assert!(
        rejected["notice"]
            .as_str()
            .unwrap()
            .contains("No more matches"),
        "{rejected}"
    );
    assert_eq!(fake.world.lock().unwrap().mix_queries, ["A", "", ""]);
}

#[tokio::test]
async fn an_explicit_redirection_can_leave_the_current_artist_but_respects_feedback() {
    let fake = Fake::new(room("roon:z"));
    fake.with(|w| {
        w.mix = vec![
            track("roon:z", "1", "Skipped", "B, Writer X"),
            track("roon:z", "2", "Requested", "B"),
        ];
        w.events = serde_json::from_value(json!([
            {"roomID":"roon:z","title":"Skipped","artist":"B","startedAt":1,"feedback":"skip"},
            {"roomID":"roon:z","title":"Other","artist":"Y","startedAt":2,"observedSeconds":60}
        ]))
        .unwrap();
    });
    let reply = cue(
        &perf(),
        &fake,
        json!({"room":"roon:z","action":"similar","query":"B"}),
    )
    .await;
    assert_eq!(reply["next"]["title"], "Requested", "{reply}");
    assert_eq!(fake.writes(), [("roon:z|2".to_owned(), true)]);
}

#[tokio::test]
async fn preview_only_reads() {
    let fake = Fake::new(room("lms:p"));
    let song = track("lms:p", "t", "Song", "S");
    fake.with(|w| {
        w.search = vec![
            Track {
                kind: Some("album".into()),
                ..track("lms:p", "al", "Record", "S")
            },
            song.clone(),
            song,
            Track {
                id: String::new(),
                ..row("Path", "S")
            },
        ];
    });
    let perf = perf();
    let reply = cue(
        &perf,
        &fake,
        json!({"room":"lms:p","action":"preview","query":"s"}),
    )
    .await;
    assert_eq!(reply["tracks"].as_array().unwrap().len(), 2);
    assert!(fake.writes().is_empty());
    let blank = cue(
        &perf,
        &fake,
        json!({"room":"lms:p","action":"preview","query":" "}),
    )
    .await;
    assert_eq!(blank["notice"], "Enter an artist or a song title.");
}

#[tokio::test]
async fn end_waits_only_for_a_dispatched_write_and_nothing_follows_it() {
    let fake = library_room();
    fake.with(|w| w.library.push(track("roon:z", "6", "Third", "E")));
    let perf = perf();
    let (entered, release) = fake.hold();
    let surprise = cue(
        &perf,
        &fake,
        json!({"room":"roon:z","action":"surprise","sequence":1}),
    );
    let stop = async {
        entered.notified().await;
        let (ended, ()) = tokio::join!(
            async {
                let ended = cue(
                    &perf,
                    &fake,
                    json!({"room":"roon:z","action":"end","sequence":2}),
                )
                .await;
                // The opener was already with the player; end returned only after it did.
                assert_eq!(fake.writes().len(), 1);
                ended
            },
            async {
                tokio::task::yield_now().await;
                release.notify_one();
            }
        );
        ended
    };
    let (started, ended) = tokio::join!(surprise, stop);
    assert_eq!(started["interrupted"], true, "{started}");
    assert_eq!(started["active"], false);
    assert_eq!(ended["notice"], "Ended the set. The queue stays as it is.");
    assert_eq!(ended["active"], false);
    assert_eq!(fake.writes().len(), 1);
    let later = cue(
        &perf,
        &fake,
        json!({"room":"roon:z","action":"observe","sequence":3}),
    )
    .await;
    assert_eq!(later["active"], false);
    assert_eq!(fake.writes().len(), 1);
}

#[tokio::test]
async fn an_older_cue_never_overrides_a_newer_one() {
    let fake = library_room();
    let perf = perf();
    let ended = cue(
        &perf,
        &fake,
        json!({"room":"roon:z","action":"end","sequence":5}),
    )
    .await;
    assert_eq!(ended["notice"], "");
    let stale = cue(
        &perf,
        &fake,
        json!({"room":"roon:z","action":"surprise","sequence":4}),
    )
    .await;
    assert_eq!(stale["stale"], true);
    assert!(fake.writes().is_empty());
    let set = cue(
        &perf,
        &fake,
        json!({"room":"roon:z","action":"surprise","sequence":6}),
    )
    .await;
    assert_eq!(set["active"], true);
    // A late end issued before that surprise doesn't kill it, and neither does a late observe.
    let late = cue(
        &perf,
        &fake,
        json!({"room":"roon:z","action":"end","sequence":5}),
    )
    .await;
    assert_eq!(late["stale"], true);
    assert_eq!(late["active"], true);
    fake.advance();
    let old = cue(
        &perf,
        &fake,
        json!({"room":"roon:z","action":"observe","sequence":3}),
    )
    .await;
    assert_eq!(fake.writes().len(), 2);
    assert_eq!(old["active"], true);
    // Without a sequence a cue is the newest.
    let end = cue(&perf, &fake, json!({"room":"roon:z","action":"end"})).await;
    assert_eq!(end["active"], false);
}
