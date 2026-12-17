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
use unified_hifi_control::phone::{dispatch, Request};
use unified_hifi_control::standalone::{StandaloneConfig, StandaloneEngine};

#[tokio::test]
async fn standalone_discovers_both_sources_and_queues_only_an_exact_ref_in_the_pinned_room() {
    let directory = tempfile::tempdir().unwrap();
    std::env::set_var("CONFIG_DIR", directory.path());
    let mut library = roon_core::FakeLibrary::standard();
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
        "roonCoreID":"c15245cb-7696-49de-be0a-af0a8f6c4f98",
        "lms":true, "lmsHost":"127.0.0.1", "lmsPort":lms.addr().port()
    }))
    .unwrap();
    let engine = StandaloneEngine::start(settings).await.unwrap();
    let request = |value| serde_json::from_value::<Request>(value).unwrap();
    let registrations = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let sent = core
                .requests_named("com.roonlabs.registry:1/register")
                .await;
            if !sent.is_empty() {
                break sent;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("phone should request authorization before it has any rooms");
    let registration = &registrations[0].body;
    assert_eq!(registration["display_name"], "Hi-Fi Control DJ (iOS)");
    assert_eq!(
        registration["extension_id"],
        "com.openhorizonlabs.uhc.companion"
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

    let rooms = dispatch(&engine, Request::Rooms).await.unwrap();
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
    assert_eq!(den["current"]["duration"], 231.0);
    let key = den["current"]["artworkKey"].as_str().unwrap();
    let image = dispatch(
        &engine,
        request(json!({"op":"artwork","room":"roon:zone_fake_1","key":key})),
    )
    .await
    .unwrap();
    assert!(image.as_str().unwrap().starts_with("iVBORw0KGgo"));
    assert_eq!(den["canReadQueue"], true);
    assert_eq!(den["canSeek"], false);
    let info = dispatch(
        &engine,
        request(json!({"op":"details","room":"roon:zone_fake_1"})),
    )
    .await
    .unwrap();
    assert_eq!(info["track"]["album"], "Seasons");
    assert!(info["lyrics"].is_null());
    assert!(dispatch(
        &engine,
        request(json!({"op":"artwork","room":"roon:zone_fake_1","key":"wrong-record"}))
    )
    .await
    .unwrap()
    .is_null());
    assert!(dispatch(
        &engine,
        request(json!({"op":"control","room":"roon:zone_fake_1","action":{"seek":{"seconds":60}}}))
    )
    .await
    .is_err());
    assert!(dispatch(
        &engine,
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
    dispatch(
        &engine,
        request(json!({"op":"volume","room":zone,"outputID":study["outputID"],"steps":2})),
    )
    .await
    .unwrap();
    assert_eq!(
        lms.write_commands(player).await,
        [vec!["mixer", "volume", "+5"]]
    );
    let queue = dispatch(
        &engine,
        request(json!({"op":"queue","room":"roon:zone_fake_1","offset":0})),
    )
    .await
    .unwrap();
    assert_eq!(queue["items"][0]["title"], "Spring");
    assert!(queue["next"].is_null());
    assert!(dispatch(&engine,request(json!({"op":"mark","room":"roon:zone_fake_1","profile":"other","id":"guess","shelf":"listenLater","action":"add"}))).await.is_err());
    // An opt-in for a different core must not reveal profiles or disrupt ordinary playback.
    assert!(dispatch(
        &engine,
        request(json!({"op":"profiles", "room":"roon:zone_fake_1"}))
    )
    .await
    .is_err());
    assert!(dispatch(
        &engine,
        request(json!({"op":"albums","room":zone,"profile":"a1","shelf":"favorites","offset":0}))
    )
    .await
    .is_err());
    let hits = dispatch(
        &engine,
        request(json!({"op":"search", "room":zone, "query":"kind of blue"})),
    )
    .await
    .unwrap();
    let token = hits[0]["id"].as_str().unwrap();
    lms.clear_commands().await;
    let play =
        |room: &str, id: &str| request(json!({"op":"play", "room":room, "id":id, "enqueue":true}));
    assert!(dispatch(&engine, play("roon:zone_fake_1", token))
        .await
        .is_err());
    assert!(dispatch(&engine, play(&zone, "made-up")).await.is_err());
    assert!(lms.write_commands(player).await.is_empty());
    dispatch(&engine, play(&zone, token)).await.unwrap();
    assert_eq!(
        lms.write_commands(player).await,
        [vec!["playlistcontrol", "cmd:add", "album_id:101"]]
    );
    // Discovery works on the extension alone, not just when a native listener was selected.
    let room = "roon:zone_fake_1";
    let page = dispatch(
        &engine,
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
    assert!(dispatch(&engine, play(&zone, id)).await.is_err());
    dispatch(&engine, play(room, id)).await.unwrap();
    assert!(core
        .browsed_titles()
        .await
        .ends_with(&["Lonely Boy".into(), "Queue".into()]));
    // A resumed phone can miss a subscription update. The ordinary four-second
    // sample stays passive; an explicit refresh must recover the new snapshot.
    core.set_zones(vec![roon_core::default_zone("zone_returned", "Kitchen")])
        .await;
    let previous = dispatch(&engine, Request::Rooms).await.unwrap();
    assert!(previous
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["id"] == "roon:zone_fake_1"));
    let refresh = request(json!({"op":"refreshRoon"}));
    assert_eq!(dispatch(&engine, refresh).await.unwrap(), "updated");
    let current = dispatch(&engine, Request::Rooms).await.unwrap();
    let current = current.as_array().unwrap();
    assert!(current
        .iter()
        .any(|r| r["id"] == "roon:zone_returned" && r["name"] == "Kitchen"));
    assert!(!current.iter().any(|r| r["id"] == "roon:zone_fake_1"));
    assert!(current.iter().any(|r| r["id"] == zone));
    core.set_zones(Vec::new()).await;
    dispatch(&engine, Request::RefreshRoon).await.unwrap();
    let remaining = dispatch(&engine, Request::Rooms).await.unwrap();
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
    engine.shutdown().await;
    core.assert_no_unhandled_requests().await;
    let restored = StandaloneEngine::start(
        serde_json::from_value(json!({
            "roon": true, "roonHost": "127.0.0.1", "roonPort": core.addr().port()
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
    restored.shutdown().await;
    core.stop().await;
    lms.stop().await;
}
