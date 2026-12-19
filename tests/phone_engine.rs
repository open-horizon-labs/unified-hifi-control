//! The phone uses the production adapter loops, not an HTTP server or a shadow zone list.
#![cfg(feature = "standalone")]

#[allow(dead_code)]
#[path = "mock_servers/lms.rs"]
mod lms;
#[allow(dead_code)]
#[path = "mock_servers/roon_core.rs"]
mod roon_core;

use lms::MockLmsServer;
use roon_core::FakeRoonCore;
use serde_json::json;
use std::time::Duration;
use unified_hifi_control::adapters::roon::{PHONE_EXTENSION_ID, PHONE_EXTENSION_NAME};
use unified_hifi_control::phone::{companion_request, dispatch, Request};
use unified_hifi_control::standalone::{StandaloneConfig, StandaloneEngine};

// Both engines resolve their pairing file from the process environment.
fn isolate_config_dir() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    std::env::set_var("CONFIG_DIR", directory.path());
    std::env::set_var("UHC_CONFIG_DIR", directory.path());
    directory
}

#[tokio::test]
#[serial_test::serial]
async fn standalone_discovers_both_sources_and_queues_only_an_exact_ref_in_the_pinned_room() {
    let _directory = isolate_config_dir();
    let mut library = roon_core::FakeLibrary::standard();
    let mut movements: Vec<_> = (1..=512)
        .map(|n| {
            roon_core::FakeItem::action_list(&format!("Movement {n}"))
                .with_subtitle("Track by Trio")
                .with_children(roon_core::play_actions())
        })
        .collect();
    movements.push(
        roon_core::FakeItem::action_list("Movement 1")
            .with_subtitle("Track by Quartet")
            .with_children(roon_core::play_actions()),
    );
    // The fake includes rows whose title or subtitle contains the search term.
    // "Result" matches both the singular and plural bucket subtitles.
    library.search_results.get_mut("Library").unwrap().extend([
        roon_core::FakeItem::action_list("Results (Single)")
            .with_subtitle("Track by Soloist")
            .with_children(roon_core::play_actions()),
        roon_core::FakeItem::list("Artists")
            .with_subtitle("2 Results")
            .with_children(vec![
                roon_core::FakeItem::action_list("POLKADOT STINGRAY").with_subtitle("0 Albums"),
                roon_core::FakeItem::action_list("Sting").with_subtitle("23 Albums"),
            ]),
        roon_core::FakeItem::action_list("Sting Intl").with_subtitle("0 Albums"),
        roon_core::FakeItem::action_list("Christmas at Sea")
            .with_subtitle("Track by Sting")
            .with_children(roon_core::play_actions()),
        roon_core::FakeItem::list("Tracks")
            .with_subtitle("513 Results")
            .with_children(movements),
        roon_core::FakeItem::list("Albums")
            .with_subtitle("1 Result")
            .with_children(vec![roon_core::album_live(
                "Movement Collection",
                "Trio",
                &["Movement 1"],
            )]),
    ]);
    let tracks = roon_core::FakeItem::list("Tracks").with_children(vec![
        roon_core::FakeItem::action_list("Play All"),
        roon_core::FakeItem::action_list("Lonely Boy")
            .with_subtitle("[[1|Patrick Carney]], [[2|The Black Keys]]")
            .with_children(roon_core::play_actions()),
    ]);
    library
        .root_items
        .iter_mut()
        .find(|row| row.title == "Library")
        .unwrap()
        .children
        .push(tracks);
    let core = FakeRoonCore::start_with(library).await;
    core.set_item_key_scope(roon_core::ItemKeyScope::PerSessionSilentRootReset)
        .await;
    let approval = core.hold_registration().await;
    let mut playing = roon_core::default_zone("zone_fake_1", "Fake Living Room");
    playing["state"] = json!("playing");
    playing["now_playing"] = json!({
        "length": 231, "seek_position": 19, "image_key":"album-art",
        "one_line":{"line1":"Spring"}, "two_line":{"line1":"Spring","line2":"Trio"},
        "three_line":{"line1":"Spring","line2":"Trio","line3":"Seasons"}
    });
    core.set_zones(vec![playing]).await;
    core.set_queue(
        "zone_fake_1",
        vec![json!({
            "queue_item_id": 81, "length": 231,
            "one_line":{"line1":"Spring"}, "two_line":{"line1":"Spring","line2":"Trio"},
            "three_line":{"line1":"Spring","line2":"Trio","line3":"Seasons"}
        })],
    )
    .await;
    let lms = MockLmsServer::start().await;
    let player = "aa:bb:cc:dd:ee:ff";
    let zone = format!("lms:{player}");
    lms.add_player(player, "Study").await;
    lms.set_library_albums(vec![(101, "Kind of Blue", "Miles Davis")])
        .await;
    let settings: StandaloneConfig = serde_json::from_value(json!({
        "roon":true, "roonHost":"127.0.0.1", "roonPort":core.addr().port(),
        "journal":true,
        "roonCoreID":"c15245cb-7696-49de-be0a-af0a8f6c4f98",
        "lms":true, "lmsHost":"127.0.0.1", "lmsPort":lms.addr().port()
    }))
    .unwrap();
    let engine = StandaloneEngine::start(settings).await.unwrap();
    let registrations = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if core.registration_held().await {
                break core
                    .requests_named("com.roonlabs.registry:1/register")
                    .await;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("phone should request authorization before it has any rooms");
    let registration = &registrations[0].body;
    assert_eq!(registration["display_name"], PHONE_EXTENSION_NAME);
    assert_eq!(registration["extension_id"], PHONE_EXTENSION_ID);
    assert!(
        engine.changes().await.unwrap(),
        "approval must wake the host"
    );
    assert!(
        registration.get("token").is_none(),
        "must not reuse the server extension token"
    );
    let connection = || request(json!({"op":"roonConnection"}));
    let waiting = dispatch(&engine, connection()).await.unwrap();
    assert_eq!(waiting["state"], "authorizing");
    assert_eq!(waiting["server"], core.core_name().await);
    assert_eq!(waiting["extension"], registration["display_name"]);
    // This manual address advertises a different identity than the library pin.
    assert!(waiting.get("directID").is_none());
    assert!(waiting.get("direct").is_none());
    assert_eq!(
        dispatch(&engine, Request::RefreshRoon).await.unwrap(),
        "authorizing"
    );
    assert!(core
        .requests_named("com.roonlabs.transport:2/subscribe_zones")
        .await
        .is_empty());
    // A missing entry can be requested again, but only before approval.
    let retry = || request(json!({"op":"retryRoonRegistration"}));
    let second = core.hold_registration().await;
    dispatch(&engine, retry()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while core
            .requests_named("com.roonlabs.registry:1/register")
            .await
            .len()
            != 2
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("retry should reopen the phone registration");
    approval.notify_one();
    second.notify_one();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let rooms = dispatch(&engine, Request::Rooms).await.unwrap();
            let rooms = rooms.as_array().unwrap();
            if rooms
                .iter()
                .any(|r| r["id"] == zone && r["canQueue"] == true)
                && rooms
                    .iter()
                    .any(|r| r["id"] == "roon:zone_fake_1" && r["canSearch"] == true)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("both adapter projections must reach the phone");
    let listed = engine.call_tool("hifi_zones".into(), None).await.unwrap();
    let listed = listed["structuredContent"]["data"].as_array().unwrap();
    for id in [&zone[..], "roon:zone_fake_1"] {
        assert!(listed.iter().any(|row| row["zone_id"] == id));
    }
    assert!(!engine
        .tools()
        .iter()
        .any(|tool| tool.name.starts_with("hifi_hqplayer")));
    assert_eq!(
        dispatch(&engine, connection()).await.unwrap()["state"],
        "connected"
    );
    assert!(dispatch(&engine, retry()).await.is_err());
    assert_eq!(
        core.requests_named("com.roonlabs.registry:1/register")
            .await
            .len(),
        2
    );

    check_playback(&engine, &core, &lms, player, &zone).await;
    check_lms_browsing(&engine, &lms, player, &zone).await;
    check_roon_browsing(&engine, &core, &zone).await;
    Box::pin(check_guarded_play(&engine, &core)).await;
    check_refresh(&engine, &core, &zone).await;
    engine.shutdown().await;
    core.assert_no_unhandled_requests().await;
    check_reconnect(&core).await;
    core.stop().await;
    lms.stop().await;
}

fn request(value: serde_json::Value) -> Request {
    serde_json::from_value(value).unwrap()
}

async fn check_playback(
    engine: &StandaloneEngine,
    core: &FakeRoonCore,
    lms: &MockLmsServer,
    player: &str,
    zone: &str,
) {
    let rooms = dispatch(engine, Request::Rooms).await.unwrap();
    let den = rooms
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "roon:zone_fake_1")
        .unwrap();
    assert_eq!(den["volumeStep"], 1.0);
    assert_eq!(den["volumeMax"], 100.0);
    assert_eq!(den["volumeMin"], 0.0);
    assert_eq!(den["current"]["title"], "Spring");
    assert_eq!(den["state"], "playing");
    let vote = |title: &str| {
        json!({
            "op": "feedback", "room": "roon:zone_fake_1", "feedback": "like",
            "track": {"title":title, "artist":"Trio","album":"Seasons"}
        })
    };
    assert!(companion_request(engine, vote("Yesterday")).await.is_err());
    companion_request(engine, vote("Spring")).await.unwrap();
    assert_eq!(den["current"]["duration"], 231.0);
    let stale_seek = request(json!({"op":"control","room":"roon:zone_fake_1",
        "action":{"seek":{"seconds":60,"track":{"title":"Winter","artist":"Trio","album":"Seasons"}}}}));
    assert!(dispatch(engine, stale_seek)
        .await
        .unwrap_err()
        .to_string()
        .contains("changed"));
    let mut edition = den["current"].clone();
    edition["duration"] = json!(241);
    let different_duration = request(json!({"op":"control","room":"roon:zone_fake_1",
        "action":{"seek":{"seconds":60,"track":edition}}}));
    assert!(dispatch(engine, different_duration)
        .await
        .unwrap_err()
        .to_string()
        .contains("track changed"));
    let key = den["current"]["artworkKey"].as_str().unwrap();
    let image = dispatch(
        engine,
        request(json!({"op":"artwork","room":"roon:zone_fake_1","key":key})),
    )
    .await
    .unwrap();
    assert!(image.as_str().unwrap().starts_with("iVBORw0KGgo"));
    assert_eq!(den["canReadQueue"], true);
    assert_eq!(den["canSeek"], false);
    let info = dispatch(
        engine,
        request(json!({"op":"details","room":"roon:zone_fake_1"})),
    )
    .await
    .unwrap();
    assert_eq!(info["track"]["album"], "Seasons");
    assert!(info["lyrics"].is_null());
    assert!(dispatch(
        engine,
        request(json!({"op":"artwork","room":"roon:zone_fake_1","key":"wrong-record"}))
    )
    .await
    .unwrap()
    .is_null());
    assert!(dispatch(
        engine,
        request(json!({"op":"control","room":"roon:zone_fake_1","action":{"seek":{"seconds":60}}}))
    )
    .await
    .is_err());
    assert!(dispatch(
        engine,
        request(json!({"op":"volume","room":"roon:zone_fake_1","outputID":"old-output","steps":2}))
    )
    .await
    .is_err());
    let study = rooms
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == zone)
        .unwrap();
    lms.clear_commands().await;
    let stale_volume = request(
        json!({"op":"volume","room":zone,"outputID":study["outputID"],
        "steps":2,"expectedVolume":study["volume"].as_f64().unwrap() + 5.0}),
    );
    assert!(dispatch(engine, stale_volume).await.is_err());
    assert!(lms.write_commands(player).await.is_empty());
    dispatch(
        engine,
        request(
            json!({"op":"volume","room":zone,"outputID":study["outputID"],
            "expectedVolume":study["volume"],"steps":2}),
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        lms.write_commands(player).await,
        [vec!["mixer", "volume", "+5"]]
    );
    let queue = dispatch(
        engine,
        request(json!({"op":"queue","room":"roon:zone_fake_1","offset":0})),
    )
    .await
    .unwrap();
    assert_eq!(queue["items"][0]["title"], "Spring");
    assert!(queue["next"].is_null());
    core.set_queue(
        "zone_fake_1",
        (0..153)
            .map(|n| json!({
                "queue_item_id": n + 1, "length": 231,
                "one_line":{"line1":n.to_string()}, "two_line":{"line1":n.to_string(),"line2":"Trio"},
                "three_line":{"line1":n.to_string(),"line2":"Trio","line3":"Seasons"}
            }))
            .collect(),
    )
    .await;
    let mut offset = 0;
    loop {
        let page = dispatch(
            engine,
            request(json!({"op":"queue","room":"roon:zone_fake_1","offset":offset})),
        )
        .await
        .unwrap();
        assert_eq!(page["partial"], false);
        for row in page["items"].as_array().unwrap() {
            assert_eq!(row["title"], offset.to_string());
            offset += 1;
        }
        if page["next"].is_null() {
            break;
        }
        assert_eq!(page["next"], offset);
        assert!(!page["items"].as_array().unwrap().is_empty());
    }
    assert_eq!(offset, 153);
}

fn play(room: &str, id: &str) -> Request {
    request(json!({"op":"play","room":room,"id":id,"enqueue":true}))
}

async fn check_lms_browsing(
    engine: &StandaloneEngine,
    lms: &MockLmsServer,
    player: &str,
    zone: &str,
) {
    assert!(dispatch(engine,request(json!({"op":"mark","room":"roon:zone_fake_1","profile":"other","id":"guess","shelf":"listenLater","action":"add"}))).await.is_err());
    // An opt-in for a different core must not reveal profiles or disrupt ordinary playback.
    let track = json!({"title":"Spring","artist":"Trio","album":"Seasons","duration":231});
    let stale = companion_request(
        engine,
        json!({"op":"favoriteCurrent","room":"roon:zone_fake_1",
        "action":"add","profile":"aa","track":track}),
    )
    .await
    .unwrap_err();
    assert!(stale.to_string().contains("track changed"), "{stale}");
    assert!(dispatch(
        engine,
        request(json!({"op":"profiles", "room":"roon:zone_fake_1"}))
    )
    .await
    .is_err());
    assert!(dispatch(
        engine,
        request(json!({"op":"albums","room":zone,"profile":"a1","shelf":"favorites","offset":0}))
    )
    .await
    .is_err());
    let hits = dispatch(
        engine,
        request(json!({"op":"search", "room":zone, "query":"kind of blue"})),
    )
    .await
    .unwrap();
    let token = hits[0]["id"].as_str().unwrap();
    lms.clear_commands().await;
    let preview = companion_request(
        engine,
        json!({"op":"cue","action":"preview","room":zone,"query":"kind of blue"}),
    )
    .await
    .unwrap();
    assert_eq!(preview["tracks"][0]["title"], "Kind of Blue");
    // LMS scopes even a read-only global search to a player. The recorder
    // excludes polling, not explicit catalog reads. Reject any other command.
    let commands = lms.write_commands(player).await;
    assert!(
        commands.iter().all(|parts| matches!(parts.as_slice(),
            [verb, action, ..] if verb == "globalsearch" && action == "items")),
        "preview changed the player: {commands:?}"
    );
    lms.clear_commands().await;
    assert!(dispatch(engine, play("roon:zone_fake_1", token))
        .await
        .is_err());
    assert!(dispatch(engine, play(zone, "made-up")).await.is_err());
    assert!(lms.write_commands(player).await.is_empty());
    dispatch(engine, play(zone, token)).await.unwrap();
    assert_eq!(
        lms.write_commands(player).await,
        [vec!["playlistcontrol", "cmd:add", "album_id:101"]]
    );
}

async fn check_roon_browsing(engine: &StandaloneEngine, core: &FakeRoonCore, zone: &str) {
    // Discovery works on the extension alone, not just when a native listener was selected.
    let room = "roon:zone_fake_1";
    // Real Roon returns a direct hit alongside category buckets. The first
    // token must survive minting the full list; the last track has the same
    // title as the first, but must queue the selected recording.
    let hits = dispatch(
        engine,
        request(json!({"op":"search","room":room,"query":"Result"})),
    )
    .await
    .unwrap();
    let hits = hits.as_array().unwrap();
    assert!(!hits
        .iter()
        .any(|hit| hit["title"] == "Tracks" || hit["title"] == "Albums"));

    for (title, artist, selected) in [
        (
            "Results (Single)",
            "Soloist",
            "Results (Single)|Track by Soloist",
        ),
        ("Movement 1", "Trio", "Movement 1|Track by Trio"),
        ("Movement 1", "Quartet", "Movement 1|Track by Quartet"),
    ] {
        let hit = hits
            .iter()
            .find(|hit| hit["title"] == title && hit["artist"] == artist)
            .unwrap();
        dispatch(engine, play(room, hit["id"].as_str().unwrap()))
            .await
            .unwrap();
        assert!(core
            .browsed_identities()
            .await
            .ends_with(&[selected.into(), "Queue|".into()]));
    }

    let album = hits
        .iter()
        .find(|hit| hit["title"] == "Movement Collection")
        .unwrap();
    dispatch(engine, play(room, album["id"].as_str().unwrap()))
        .await
        .unwrap();
    assert!(core.browsed_titles().await.ends_with(&[
        "Movement Collection".into(),
        "Play Album".into(),
        "Queue".into()
    ]));
    // An artist row with just an action menu is still not a recording.
    assert!(hits
        .iter()
        .any(|hit| hit["title"] == "Sting" && hit["kind"] == "artist" && hit["artist"] == ""));
    assert!(!hits.iter().any(|hit| hit["title"] == "POLKADOT STINGRAY"));
    let mix = companion_request(engine, json!({"op":"mix","room":room,"query":"Sting"}))
        .await
        .unwrap();
    assert_eq!(mix.as_array().unwrap().len(), 1, "{mix}");
    assert_eq!(mix[0]["title"], "Christmas at Sea");
    let page = dispatch(
        engine,
        request(json!({"op":"discovery","room":room,"offset":0})),
    )
    .await
    .unwrap();
    assert_eq!(page["total"], 2);
    assert_eq!(page["consumed"], 2);
    let songs = page["tracks"].as_array().unwrap();
    assert_eq!(songs.len(), 1);
    let song = &songs[0];
    assert_eq!(song["kind"], "track");
    assert_eq!(song["title"], "Lonely Boy");
    assert_eq!(song["artist"], "Patrick Carney, The Black Keys");
    let id = song["id"].as_str().unwrap();
    assert!(dispatch(engine, play(zone, id)).await.is_err());
    dispatch(engine, play(room, id)).await.unwrap();
    assert!(core
        .browsed_titles()
        .await
        .ends_with(&["Lonely Boy".into(), "Queue".into()]));

    // An expired key can get a successful level-zero browse, not an error.
    // Never descend into the root's first child in search of a substitute.
    core.forget_minted_keys().await;
    let before = core.browse_requests().await.len();
    let expired = hits.iter().find(|hit| hit["artist"] == "Quartet").unwrap();
    assert!(
        dispatch(engine, play(room, expired["id"].as_str().unwrap()))
            .await
            .is_err()
    );
    assert_eq!(core.browse_requests().await.len(), before + 1);
}

async fn check_guarded_play(engine: &StandaloneEngine, core: &FakeRoonCore) {
    let room = "roon:zone_fake_1";
    // iOS has already read a lineup before crossing the serial native worker.
    // The same track may still be playing after somebody edits only the tail.
    let observed = dispatch(engine, Request::Rooms).await.unwrap();
    let den = observed
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == room)
        .unwrap();
    let current = json!({
        "queue_item_id":81, "length":231, "one_line":{"line1":"Spring"},
        "two_line":{"line1":"Spring","line2":"Trio"},
        "three_line":{"line1":"Spring","line2":"Trio","line3":"Seasons"}
    });
    core.set_queue("zone_fake_1", vec![current.clone()]).await;
    let hits = companion_request(engine, json!({"op":"search","room":room,"query":"Result"}))
        .await
        .unwrap();
    let guarded = json!({"op":"play","room":room,"id":hits[0]["id"],"enqueue":true,
        "expected":{"room":den,"upcoming":[]}});
    companion_request(engine, guarded.clone()).await.unwrap();
    assert!(core
        .browsed_titles()
        .await
        .ends_with(&["Results (Single)".into(), "Queue".into()]));
    let before = core.browse_requests().await.len();
    core.set_queue(
        "zone_fake_1",
        vec![
            current,
            json!({
                "queue_item_id":82, "length":240, "one_line":{"line1":"Summer"},
                "two_line":{"line1":"Summer","line2":"Trio"},
                "three_line":{"line1":"Summer","line2":"Trio","line3":"Seasons"}
            }),
        ],
    )
    .await;
    for op in ["play", "playCatalog"] {
        let mut request = guarded.clone();
        request["op"] = op.into();
        if op == "playCatalog" {
            request["profile"] = "listener".into();
        }
        assert!(companion_request(engine, request)
            .await
            .unwrap_err()
            .to_string()
            .contains("queue changed"));
    }
    assert_eq!(core.browse_requests().await.len(), before);
}

async fn check_refresh(engine: &StandaloneEngine, core: &FakeRoonCore, zone: &str) {
    // A resumed phone can miss a subscription update. The ordinary four-second
    // sample stays passive; an explicit refresh must recover the new snapshot.
    core.set_zones(vec![roon_core::default_zone("zone_returned", "Kitchen")])
        .await;
    let previous = dispatch(engine, Request::Rooms).await.unwrap();
    assert!(previous
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["id"] == "roon:zone_fake_1"));
    let refresh = request(json!({"op":"refreshRoon"}));
    assert_eq!(dispatch(engine, refresh).await.unwrap(), "updated");
    let current = dispatch(engine, Request::Rooms).await.unwrap();
    let current = current.as_array().unwrap();
    assert!(current
        .iter()
        .any(|r| r["id"] == "roon:zone_returned" && r["name"] == "Kitchen"));
    assert!(!current.iter().any(|r| r["id"] == "roon:zone_fake_1"));
    assert!(current.iter().any(|r| r["id"] == zone));
    core.set_zones(Vec::new()).await;
    dispatch(engine, Request::RefreshRoon).await.unwrap();
    let remaining = dispatch(engine, Request::Rooms).await.unwrap();
    assert!(remaining
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["id"] != "roon:zone_returned"));
    assert_eq!(
        core.requests_named("com.roonlabs.transport:2/subscribe_zones")
            .await
            .len(),
        1
    );
}

async fn check_reconnect(core: &FakeRoonCore) {
    let connection = || request(json!({"op":"roonConnection"}));
    let restored = StandaloneEngine::start(
        serde_json::from_value(json!({
            "roon": true, "roonHost": "127.0.0.1", "roonPort": core.addr().port(),
            "journal":true
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while dispatch(&restored, connection()).await.unwrap()["state"] != "connected" {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("authorized phone should reconnect even with zero rooms");
    let sent = core
        .requests_named("com.roonlabs.registry:1/register")
        .await;
    assert_eq!(sent[2].body["token"], core.token());
    let journal = json!({"op":"journal","room":"roon:zone_fake_1","artist":"Trio"});
    let rows = companion_request(&restored, journal.clone()).await.unwrap();
    assert_eq!(rows[0]["title"], "Spring");
    assert_eq!(rows[0]["feedback"], "like");
    companion_request(&restored, json!({"op":"clearJournal"}))
        .await
        .unwrap();
    assert_eq!(
        companion_request(&restored, journal).await.unwrap(),
        json!([])
    );
    core.set_zones(vec![roon_core::default_zone("zone_online", "Den")])
        .await;
    dispatch(&restored, Request::RefreshRoon).await.unwrap();
    assert_eq!(
        dispatch(&restored, Request::Rooms).await.unwrap()[0]["name"],
        "Den"
    );
    let _hold = core.hold_registration().await;
    core.disconnect().await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !dispatch(&restored, Request::Rooms)
            .await
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty()
        {
            restored.changes().await.unwrap();
        }
    })
    .await
    .expect("a dropped Core connection must retire the room");
    restored.shutdown().await;
}

#[tokio::test]
#[serial_test::serial]
async fn direct_choice_only_belongs_to_the_pending_server() {
    let _directory = isolate_config_dir();
    let core = FakeRoonCore::start().await;
    let _hold = core.hold_registration().await;
    let config: StandaloneConfig = serde_json::from_value(json!({
        "roon":true, "roonHost":"127.0.0.1", "roonPort":core.addr().port(),
        "roonCoreID":core.core_id().await, "roonBrokerID":"11111111111111111111111111111111"
    }))
    .unwrap();
    let engine = StandaloneEngine::start(config).await.unwrap();
    let waiting = async |previous: &str| {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let status = dispatch(&engine, Request::RoonConnection).await.unwrap();
                // Discovery can reach the phone before register reaches the Core.
                // Don't replace the first approval gate while it's still unclaimed.
                if status["state"] == "authorizing"
                    && status["directID"] != previous
                    && core.registration_held().await
                {
                    assert_eq!(status["direct"], "available");
                    break status["directID"].as_str().unwrap().to_owned();
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the Core should hold a new registration with a fresh direct choice")
    };
    let first = waiting("").await;
    let _new_hold = core.hold_registration().await;
    dispatch(&engine, Request::RetryRoonRegistration)
        .await
        .unwrap();
    let next = waiting(&first).await;
    assert_ne!(first, next);
    for stale in [
        json!({"op":"useDirectRoon","directID":first,"enabled":true}),
        json!({"op":"directRoonListener","directID":next,"listener":"01"}),
        json!({"op":"useDirectRoon","directID":next,"enabled":true,"host":"127.0.0.2"}),
    ] {
        assert!(companion_request(&engine, stale).await.is_err());
    }
    assert_eq!(
        dispatch(&engine, Request::RoonConnection).await.unwrap()["direct"],
        "available"
    );
    assert_eq!(engine.roon_library_status().await, "pairing");
    engine.shutdown().await;
}
