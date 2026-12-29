//! Convert zone-scoped music actions into typed native playback requests.

use super::{flag, handle, number, text};
use crate::adapters::roon::native::{
    audio::{self, ZoneSetting},
    playback::{Action, Command, Media, Placement, PlayMode, QueueEdit, QueueGuard, Repeat},
    Request,
};
use anyhow::{bail, Context, Result};
use serde_json::Value;

pub(super) const READ: &[&str] = &[
    "zone_status",
    "now_playing",
    "queue_read",
    "sleep_timer",
    "crossfade",
];
pub(super) const WRITE: &[&str] = &[
    "play",
    "pause",
    "play_pause",
    "stop",
    "next",
    "previous",
    "seek",
    "set_repeat",
    "set_shuffle",
    "set_auto_radio",
    "set_sleep_timer",
    "set_crossfade",
    "play_media",
    "queue_jump",
    "queue_reorder",
    "queue_remove",
    "queue_clear",
];

pub(super) const HELP: &str = "\
All actions target the selected zone. \
zone_status reads state and settings; now_playing reads the current track. \
play, pause, play_pause (toggle), stop, next, previous take no fields. \
seek requires seconds (absolute integer from track start). \
set_repeat requires mode=off|all|one; set_shuffle and set_auto_radio require enabled (boolean). \
sleep_timer reads the timer; set_sleep_timer takes minutes (1–720, or 0 to cancel). \
crossfade reads the transition; set_crossfade takes seconds (0–30). \
play_media requires profile_id, kind=album|album_version|track|playlist|artist, item_ref, \
and mode=now|next|queue|shuffle|radio. album_version also requires album_ref \
(the parent album; item_ref is the selected version). Tracks support now/next/queue only; \
artists support shuffle/radio only. Use refs from results; do not invent them. \
queue_read accepts offset (default 0, the current item) and limit (default 50, range 1–100). \
Every queue edit requires queue_ref and queue_revision from the same fresh queue_read result. \
queue_jump requires queue_item_id (current or upcoming). queue_remove requires queue_item_ids \
(upcoming only). queue_reorder requires queue_item_ids (upcoming only) and \
placement=next|end|before|after; before/after also require anchor_item_id. \
queue_clear removes upcoming items only. Queue item IDs are integers or exact decimal strings.";

pub(super) fn build(action: &str, zone: &str, args: &Value) -> Result<Request> {
    let playback = match action {
        "sleep_timer" | "crossfade" => {
            return Ok(Request::Audio(audio::Action::ZoneSettings {
                zone_id: zone.into(),
            }))
        }
        "set_sleep_timer" | "set_crossfade" => {
            let setting = if action == "set_sleep_timer" {
                ZoneSetting::SleepMinutes(
                    args["minutes"]
                        .as_u64()
                        .and_then(|n| n.try_into().ok())
                        .context("expected whole minutes")?,
                )
            } else {
                ZoneSetting::CrossfadeSeconds(
                    args["seconds"]
                        .as_u64()
                        .and_then(|n| n.try_into().ok())
                        .context("expected whole seconds")?,
                )
            };
            return Ok(Request::Audio(audio::Action::SetZone {
                zone_id: zone.into(),
                setting,
            }));
        }
        "zone_status" => Action::Zone {
            zone_id: zone.into(),
        },
        "now_playing" => Action::NowPlaying {
            zone_id: zone.into(),
        },
        "queue_read" => Action::Queue {
            zone_id: zone.into(),
            offset: number(args, "offset", 0)?,
            limit: number(args, "limit", 50)?,
        },
        "play_media" => play_media(zone, args)?,
        "queue_jump" => edit_queue(
            zone,
            args,
            QueueEdit::Jump {
                item_id: queue_id(&args["queue_item_id"]).context("invalid queue_item_id")?,
            },
        )?,
        "queue_reorder" => edit_queue(
            zone,
            args,
            QueueEdit::Move {
                item_ids: queue_ids(args)?,
                placement: placement(args)?,
            },
        )?,
        "queue_remove" => edit_queue(
            zone,
            args,
            QueueEdit::Remove {
                item_ids: queue_ids(args)?,
            },
        )?,
        "queue_clear" => edit_queue(zone, args, QueueEdit::ClearUpcoming)?,
        action => Action::Control {
            command: control(action, args)?,
            zone_id: zone.into(),
        },
    };
    Ok(Request::Playback(playback))
}

fn control(action: &str, args: &Value) -> Result<Command> {
    Ok(match action {
        "play" => Command::Play,
        "pause" => Command::Pause,
        "play_pause" => Command::PlayPause,
        "stop" => Command::Stop,
        "next" => Command::Next,
        "previous" => Command::Previous,
        "seek" => Command::Seek {
            seconds: args["seconds"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .context("seconds must be an unsigned 32-bit integer")?,
        },
        "set_repeat" => Command::Repeat(match text(args, "mode")?.as_str() {
            "off" => Repeat::Disabled,
            "all" => Repeat::All,
            "one" => Repeat::One,
            _ => bail!("repeat mode must be off, all, or one"),
        }),
        "set_shuffle" => Command::Shuffle(flag(args, "enabled")?),
        "set_auto_radio" => Command::AutoRadio(flag(args, "enabled")?),
        _ => bail!("unknown transport action: {action}"),
    })
}

fn play_media(zone: &str, args: &Value) -> Result<Action> {
    let profile_id = text(args, "profile_id")?;
    let mode = match text(args, "mode")?.as_str() {
        "now" => PlayMode::Now,
        "next" => PlayMode::Next,
        "queue" => PlayMode::Queue,
        "shuffle" => PlayMode::Shuffle,
        "radio" => PlayMode::Radio,
        _ => bail!("playback mode must be now, next, queue, shuffle, or radio"),
    };
    let item = handle(args, "item_ref")?;
    let media = match text(args, "kind")?.as_str() {
        "album" => Media::Album(item),
        "album_version" => Media::Version {
            album: handle(args, "album_ref")?,
            version: item,
        },
        "track" if matches!(mode, PlayMode::Shuffle | PlayMode::Radio) => {
            bail!("track playback supports now, next, or queue")
        }
        "track" => Media::Track(item),
        "playlist" => Media::Playlist(item),
        "artist" if !matches!(mode, PlayMode::Shuffle | PlayMode::Radio) => {
            bail!("artist playback supports shuffle or radio")
        }
        "artist" => Media::Artist(item),
        _ => bail!("media kind must be album, album_version, track, playlist, or artist"),
    };
    Ok(Action::Play {
        zone_id: zone.into(),
        profile_id,
        media,
        mode,
    })
}

fn queue_id(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.parse::<u64>().ok())
}

fn queue_ids(args: &Value) -> Result<Vec<u64>> {
    args["queue_item_ids"]
        .as_array()
        .context("queue_item_ids must be an array")?
        .iter()
        .map(|value| queue_id(value).context("invalid ID in queue_item_ids"))
        .collect()
}

fn placement(args: &Value) -> Result<Placement> {
    let anchor = || queue_id(&args["anchor_item_id"]).context("invalid anchor_item_id");
    Ok(match text(args, "placement")?.as_str() {
        "next" => Placement::Next,
        "end" => Placement::End,
        "before" => Placement::Before(anchor()?),
        "after" => Placement::After(anchor()?),
        _ => bail!("placement must be next, end, before, or after"),
    })
}

fn edit_queue(zone: &str, args: &Value, edit: QueueEdit) -> Result<Action> {
    Ok(Action::EditQueue {
        zone_id: zone.into(),
        guard: QueueGuard {
            queue: handle(args, "queue_ref")?,
            revision: text(args, "queue_revision")?,
        },
        edit,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exact_album_version_keeps_both_handles_and_each_mode() {
        let mut args = json!({
            "profile_id": "0102",
            "kind": "album_version",
            "album_ref": {"handle": {"epoch": 3, "oid": 23}},
            "item_ref": {"handle": {"epoch": 3, "oid": 24}}
        });
        let media = Media::Version {
            album: handle(&args, "album_ref").unwrap(),
            version: handle(&args, "item_ref").unwrap(),
        };
        for (name, mode) in [
            ("now", PlayMode::Now),
            ("next", PlayMode::Next),
            ("queue", PlayMode::Queue),
            ("shuffle", PlayMode::Shuffle),
            ("radio", PlayMode::Radio),
        ] {
            args["mode"] = json!(name);
            assert_eq!(
                build("play_media", "zone-123", &args).unwrap(),
                Request::Playback(Action::Play {
                    zone_id: "zone-123".into(),
                    profile_id: "0102".into(),
                    media,
                    mode,
                })
            );
        }
    }

    #[test]
    fn playback_does_not_choose_a_profile_or_replace_the_queue_implicitly() {
        let mut args = json!({
            "kind": "track",
            "mode": "now",
            "item_ref": {"handle": {"epoch": 3, "oid": 24}}
        });
        assert!(build("play_media", "zone-123", &args).is_err());
        args["profile_id"] = json!("0102");
        for mode in [Value::Null, json!("radio"), json!("shuffle"), json!("play")] {
            args["mode"] = mode;
            assert!(build("play_media", "zone-123", &args).is_err());
        }
        args["kind"] = json!("artist");
        args["mode"] = json!("queue");
        assert!(build("play_media", "zone-123", &args).is_err());
    }

    #[test]
    fn queue_edits_preserve_snapshot_and_full_width_item_ids() {
        let id = u64::MAX - 1;
        let mut args = json!({
            "queue_ref": {"handle": {"epoch": 3, "oid": 53}},
            "queue_revision": "snapshot-a",
            "queue_item_id": id,
            "queue_item_ids": [id.to_string()],
            "placement": "before",
            "anchor_item_id": u64::MAX.to_string()
        });
        let expected = |edit| {
            Request::Playback(Action::EditQueue {
                zone_id: "zone-123".into(),
                guard: QueueGuard {
                    queue: handle(&args, "queue_ref").unwrap(),
                    revision: "snapshot-a".into(),
                },
                edit,
            })
        };
        for (action, edit) in [
            ("queue_jump", QueueEdit::Jump { item_id: id }),
            (
                "queue_reorder",
                QueueEdit::Move {
                    item_ids: vec![id],
                    placement: Placement::Before(u64::MAX),
                },
            ),
            ("queue_remove", QueueEdit::Remove { item_ids: vec![id] }),
            ("queue_clear", QueueEdit::ClearUpcoming),
        ] {
            assert_eq!(build(action, "zone-123", &args).unwrap(), expected(edit));
        }
        args["anchor_item_id"] = Value::Null;
        assert!(build("queue_reorder", "zone-123", &args).is_err());
        args["queue_revision"] = Value::Null;
        assert!(build("queue_jump", "zone-123", &args).is_err());
        assert!(build("queue_clear", "zone-123", &args).is_err());
    }

    #[test]
    fn controls_distinguish_explicit_zero_and_false_from_missing() {
        for (action, args, command) in [
            ("seek", json!({"seconds": 0}), Command::Seek { seconds: 0 }),
            (
                "set_repeat",
                json!({"mode": "one"}),
                Command::Repeat(Repeat::One),
            ),
            (
                "set_shuffle",
                json!({"enabled": false}),
                Command::Shuffle(false),
            ),
            (
                "set_auto_radio",
                json!({"enabled": false}),
                Command::AutoRadio(false),
            ),
        ] {
            assert_eq!(
                build(action, "zone-123", &args).unwrap(),
                Request::Playback(Action::Control {
                    zone_id: "zone-123".into(),
                    command,
                })
            );
            assert!(build(action, "zone-123", &json!({})).is_err());
        }
        assert!(build("pause_all", "zone-123", &json!({})).is_err());
    }
}
