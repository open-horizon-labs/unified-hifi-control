//! Provider-neutral music actions backed by the existing MCP tools.

use super::HifiMusicTool;
use crate::{
    api::AppState,
    mcp::{
        capabilities::{support, Capability, Support},
        envelope::{Envelope, Refusal, Scope},
        routing::{unplaceable_zone_refusal, unplaceable_zone_text, ZoneTarget},
        tools::{
            collections::{handle_collections, HifiCollectionsTool},
            library::{
                handle_play, handle_play_ref, handle_search, HifiPlayRefTool, HifiPlayTool,
                HifiSearchTool,
            },
            listening_history::{handle_listening_history, HifiListeningHistoryTool},
            music_details::{handle_music_details, HifiMusicDetailsTool},
            queue::{handle_queue, HifiQueueTool},
            spotify::{handle_spotify, HifiSpotifyTool},
            transport::{handle_control, HifiControlTool},
            zones::{handle_now_playing, HifiNowPlayingTool},
        },
    },
};
use anyhow::{bail, ensure};
use rust_mcp_sdk::schema::{schema_utils::CallToolError, CallToolResult};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};

pub(super) const HELP: &str = "\
Pass args_json as a JSON object encoded as text; zone_id belongs only at the top level. \
Use the zone's native guide when it overrides a standard action. \
now_playing, queue_read, play, pause, previous, next, play_pause and queue_clear take no fields. \
seek takes seconds (non-negative, absolute; value is also accepted). \
queue_jump and queue_remove take item_id (string from the queue); queue_reorder also takes position (zero-based integer). \
search and play_query take query; Roon only: optional source=library|tidal|qobuz. \
play_ref takes ref verbatim from search or collections. For play_query or play_ref, optional action=play|queue \
(default play), also radio on Roon and next on LMS (and on Music Assistant for play_ref only). \
collections takes action=browse|playlists|favorites, optional path or location, media_type, limit and offset. \
Use favorites with media_type=radio for live stations where supported. Spotify supports playlists \
(optionally pass playlist_id for tracks) and favorites (saved tracks), with limit but no offset or continuations. \
Spotify collections and queue reads are account-wide. \
music_details takes language (e.g. en) and requires HiPhi Cloud pairing. \
listening_history accepts start_date, end_date (YYYY-MM-DD), start_time, end_time (HH:MM, both required together), \
weekdays (mon through sun), timezone (IANA, default UTC), genre, album, artist, recording, limit (1–100), \
and group_by=zone|provider|day|weekday|hour|genre|album|artist|recording; omit group_by for recent plays.";

#[derive(Clone, Copy)]
enum Action {
    NowPlaying,
    MusicDetails,
    ListeningHistory,
    Search,
    PlayQuery,
    PlayRef,
    Collections,
    Queue(&'static str, Capability),
    Control(&'static str, Capability),
}

const ACTIONS: &[(&str, Action)] = &[
    ("now_playing", Action::NowPlaying),
    ("queue_read", Action::Queue("read", Capability::QueueRead)),
    ("music_details", Action::MusicDetails),
    ("listening_history", Action::ListeningHistory),
    ("search", Action::Search),
    ("collections", Action::Collections),
    ("play_query", Action::PlayQuery),
    ("play_ref", Action::PlayRef),
    ("play", Action::Control("play", Capability::Transport)),
    ("pause", Action::Control("pause", Capability::Transport)),
    (
        "previous",
        Action::Control("previous", Capability::TransportSkip),
    ),
    ("next", Action::Control("next", Capability::TransportSkip)),
    (
        "play_pause",
        Action::Control("playpause", Capability::Transport),
    ),
    ("seek", Action::Control("seek", Capability::Seek)),
    ("queue_jump", Action::Queue("jump", Capability::QueueJump)),
    (
        "queue_remove",
        Action::Queue("remove", Capability::QueueRemove),
    ),
    (
        "queue_clear",
        Action::Queue("clear", Capability::QueueClear),
    ),
    (
        "queue_reorder",
        Action::Queue("reorder", Capability::QueueReorder),
    ),
];

const COLLECTION_CAPABILITIES: [Capability; 4] = [
    Capability::Browse,
    Capability::SavedPlaylists,
    Capability::Favorites,
    Capability::Radio,
];

impl Action {
    fn write(self) -> bool {
        match self {
            Self::Queue(_, capability) => capability != Capability::QueueRead,
            Self::Control(..) | Self::PlayQuery | Self::PlayRef => true,
            _ => false,
        }
    }

    fn unsupported(self, target: ZoneTarget) -> Option<(Capability, Support)> {
        let capability = match self {
            Self::Search => Capability::Search,
            Self::PlayQuery => Capability::PlayByQuery,
            // The #396 cells predate the exact-ref routes that hifi_play_ref
            // now has for Roon and LMS. That handler validates the minted ref.
            Self::PlayRef if matches!(target, ZoneTarget::Roon | ZoneTarget::Lms) => return None,
            Self::PlayRef => Capability::PlayByRef,
            Self::Queue(_, capability) | Self::Control(_, capability) => capability,
            Self::Collections => {
                if COLLECTION_CAPABILITIES
                    .iter()
                    .any(|&cap| support(target, cap) == Support::Supported)
                {
                    return None;
                }
                Capability::Browse
            }
            _ => return None,
        };
        let availability = support(target, capability);
        (availability != Support::Supported).then_some((capability, availability))
    }
}

pub(super) fn available(target: ZoneTarget) -> (Vec<&'static str>, Vec<&'static str>) {
    let mut read = Vec::new();
    let mut write = Vec::new();
    if target.prefix().is_some() {
        for &(name, action) in ACTIONS {
            if action.unsupported(target).is_none() {
                if action.write() {
                    write.push(name);
                } else {
                    read.push(name);
                }
            }
        }
    }
    (read, write)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    query: String,
    source: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlayQueryArgs {
    query: String,
    source: Option<String>,
    action: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlayRefArgs {
    r#ref: String,
    action: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DetailsArgs {
    language: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SeekArgs {
    #[serde(alias = "value")]
    seconds: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueItemArgs {
    item_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueReorderArgs {
    item_id: String,
    position: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CollectionArgs {
    action: String,
    path: Option<String>,
    location: Option<String>,
    media_type: Option<String>,
    limit: Option<u32>,
    offset: Option<u32>,
    playlist_id: Option<String>,
}

impl CollectionArgs {
    fn capability(&self) -> anyhow::Result<Capability> {
        Ok(match (self.action.as_str(), self.media_type.as_deref()) {
            ("browse", _) => Capability::Browse,
            ("playlists", _) => Capability::SavedPlaylists,
            ("favorites", Some("radio")) => Capability::Radio,
            ("favorites", _) => Capability::Favorites,
            _ => bail!("collections action must be browse, playlists, or favorites"),
        })
    }
}

enum Call {
    NowPlaying(HifiNowPlayingTool),
    MusicDetails(HifiMusicDetailsTool),
    ListeningHistory(HifiListeningHistoryTool),
    Search(HifiSearchTool),
    PlayQuery(HifiPlayTool),
    PlayRef(HifiPlayRefTool),
    Queue(HifiQueueTool),
    Control(HifiControlTool),
    Collections(HifiCollectionsTool, Capability),
    SpotifyCollections(HifiSpotifyTool, Capability),
}

fn parse(input: Option<&str>) -> anyhow::Result<Value> {
    let input = input.unwrap_or("{}");
    ensure!(input.len() <= 65_536, "arguments exceed 64 KiB");
    let value: Value = serde_json::from_str(input)?;
    let fields = value
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("expected a JSON object"))?;
    ensure!(
        !fields.contains_key("zone_id"),
        "zone_id belongs only at the top level"
    );
    Ok(value)
}

fn decode<T: DeserializeOwned>(value: &Value) -> anyhow::Result<T> {
    Ok(T::deserialize(value)?)
}

fn validate_source(target: ZoneTarget, source: Option<&str>) -> anyhow::Result<()> {
    if let Some(source) = source {
        ensure!(
            target == ZoneTarget::Roon,
            "source is only accepted for Roon"
        );
        ensure!(
            matches!(source, "library" | "tidal" | "qobuz"),
            "source must be library, tidal, or qobuz"
        );
    }
    Ok(())
}

fn validate_play_mode(target: ZoneTarget, mode: Option<&str>, exact: bool) -> anyhow::Result<()> {
    let allowed = match (target, exact) {
        (ZoneTarget::Roon, _) => &["play", "queue", "radio"][..],
        (ZoneTarget::Lms, _) | (ZoneTarget::MusicAssistant, true) => &["play", "queue", "next"],
        _ => &["play", "queue"],
    };
    ensure!(
        mode.is_none_or(|mode| allowed.contains(&mode)),
        "playback action must be {}",
        allowed.join(", ")
    );
    Ok(())
}

fn prepare(
    action: Action,
    target: ZoneTarget,
    zone_id: &str,
    value: &Value,
) -> anyhow::Result<Call> {
    Ok(match action {
        Action::NowPlaying => {
            decode::<NoArgs>(value)?;
            Call::NowPlaying(HifiNowPlayingTool {
                zone_id: zone_id.into(),
            })
        }
        Action::MusicDetails => {
            let DetailsArgs { language } = decode(value)?;
            Call::MusicDetails(HifiMusicDetailsTool {
                zone_id: zone_id.into(),
                language,
            })
        }
        Action::ListeningHistory => {
            let mut args: HifiListeningHistoryTool = decode(value)?;
            ensure!(args.provider.is_none(), "provider is selected by zone_id");
            args.zone_id = Some(zone_id.into());
            Call::ListeningHistory(args)
        }
        Action::Search => {
            let SearchArgs { query, source } = decode(value)?;
            ensure!(!query.trim().is_empty(), "query cannot be empty");
            validate_source(target, source.as_deref())?;
            Call::Search(HifiSearchTool {
                query,
                zone_id: Some(zone_id.into()),
                source,
            })
        }
        Action::PlayQuery => {
            let PlayQueryArgs {
                query,
                source,
                action,
            } = decode(value)?;
            ensure!(!query.trim().is_empty(), "query cannot be empty");
            validate_source(target, source.as_deref())?;
            validate_play_mode(target, action.as_deref(), false)?;
            Call::PlayQuery(HifiPlayTool {
                query,
                source,
                action,
                zone_id: zone_id.into(),
            })
        }
        Action::PlayRef => {
            let PlayRefArgs { r#ref, action } = decode(value)?;
            validate_play_mode(target, action.as_deref(), true)?;
            Call::PlayRef(HifiPlayRefTool {
                r#ref,
                action,
                zone_id: zone_id.into(),
            })
        }
        Action::Queue(verb, capability) => {
            let (item_id, position) = match capability {
                Capability::QueueJump | Capability::QueueRemove => {
                    let QueueItemArgs { item_id } = decode(value)?;
                    (Some(item_id), None)
                }
                Capability::QueueReorder => {
                    let QueueReorderArgs { item_id, position } = decode(value)?;
                    ensure!(
                        position >= 0,
                        "position must be zero-based and non-negative"
                    );
                    (Some(item_id), Some(position))
                }
                _ => {
                    decode::<NoArgs>(value)?;
                    (None, None)
                }
            };
            ensure!(
                item_id.as_deref().is_none_or(|id| !id.trim().is_empty()),
                "item_id cannot be empty"
            );
            Call::Queue(HifiQueueTool {
                zone_id: zone_id.into(),
                action: verb.into(),
                item_id,
                position,
                target_zone_id: None,
            })
        }
        Action::Control(verb, capability) => {
            let value = if capability == Capability::Seek {
                let SeekArgs { seconds } = decode(value)?;
                ensure!(
                    seconds.is_finite() && seconds >= 0.0,
                    "seek requires finite, non-negative seconds"
                );
                Some(seconds)
            } else {
                decode::<NoArgs>(value)?;
                None
            };
            Call::Control(HifiControlTool {
                zone_id: zone_id.into(),
                action: verb.into(),
                value,
            })
        }
        Action::Collections => {
            let args: CollectionArgs = decode(value)?;
            let capability = args.capability()?;
            let spotify_action = match (target, capability, args.playlist_id.is_some()) {
                (ZoneTarget::Spotify, Capability::SavedPlaylists, true) => Some("playlist_tracks"),
                (ZoneTarget::Spotify, Capability::SavedPlaylists, false) => Some("playlists"),
                (ZoneTarget::Spotify, Capability::Favorites, _) => Some("saved_tracks"),
                _ => None,
            };
            if let Some(action) = spotify_action {
                ensure!(args.path.is_none() && args.location.is_none() && args.offset.is_none(), "Spotify collections accept limit and playlist_id, not path, location, or offset");
                ensure!(
                    args.playlist_id.is_none() || args.action == "playlists",
                    "playlist_id requires action=playlists"
                );
                ensure!(
                    args.media_type
                        .as_deref()
                        .is_none_or(|media| matches!(media, "track" | "tracks")),
                    "Spotify collections only support tracks"
                );
                Call::SpotifyCollections(
                    HifiSpotifyTool {
                        action: action.into(),
                        playlist_id: args.playlist_id,
                        category_id: None,
                        name: None,
                        description: None,
                        uri: None,
                        track_id: None,
                        public: None,
                        limit: args.limit,
                    },
                    capability,
                )
            } else {
                ensure!(
                    args.playlist_id.is_none(),
                    "playlist_id is only accepted for Spotify; use path or location"
                );
                Call::Collections(
                    HifiCollectionsTool {
                        zone_id: zone_id.into(),
                        action: args.action,
                        path: args.path,
                        location: args.location,
                        media_type: args.media_type,
                        limit: args.limit,
                        offset: args.offset,
                    },
                    capability,
                )
            }
        }
    })
}

pub(super) async fn dispatch(
    state: &AppState,
    args: &HifiMusicTool,
) -> Result<CallToolResult, CallToolError> {
    let zone_id = args.zone_id.as_str();
    let name = args.action.as_str();
    let target = ZoneTarget::classify(zone_id);
    let action = ACTIONS
        .iter()
        .find_map(|&(candidate, action)| (name == candidate).then_some(action));
    let refusal_envelope = || async {
        let env = if action.is_some_and(Action::write) {
            Envelope::write("hifi_music", name)
        } else {
            Envelope::read("hifi_music", name)
        };
        env.param("action", name)
            .param("zone_id", zone_id)
            .scope(Scope::for_zone(state, zone_id, target.provider()).await)
    };
    if target.prefix().is_none() {
        return refusal_envelope().await.refused(
            unplaceable_zone_text(zone_id, target),
            unplaceable_zone_refusal(target),
        );
    }
    let Some(action) = action else {
        let (mut read, write) = available(target);
        read.extend(write);
        return refusal_envelope().await.refused(
            "Unknown music action",
            Refusal::invalid_parameter(
                "action",
                &read,
                "Discover actions with hifi_music action=capabilities",
            ),
        );
    };
    if let Some((capability, availability)) = action.unsupported(target) {
        return refuse_capability(refusal_envelope().await, target, capability, availability);
    }
    let (value, call) = match parse(args.args_json.as_deref()).and_then(|value| {
        let call = prepare(action, target, zone_id, &value)?;
        Ok((value, call))
    }) {
        Ok(prepared) => prepared,
        Err(error) => {
            return refusal_envelope().await.refused(
                &error,
                Refusal::invalid_parameter("args_json", &[HELP], error.to_string()),
            )
        }
    };
    if let Call::Collections(_, capability) | Call::SpotifyCollections(_, capability) = &call {
        let availability = support(target, *capability);
        if availability != Support::Supported {
            return refuse_capability(refusal_envelope().await, target, *capability, availability);
        }
    }
    let mut result = match call {
        Call::NowPlaying(args) => handle_now_playing(state, args).await,
        Call::MusicDetails(args) => handle_music_details(state, args).await,
        Call::ListeningHistory(args) => handle_listening_history(state, args).await,
        Call::Search(args) => handle_search(state, args).await,
        Call::PlayQuery(args) => handle_play(state, args).await,
        Call::PlayRef(args) => handle_play_ref(state, args).await,
        Call::Queue(args) => handle_queue(state, args).await,
        Call::Control(args) => handle_control(state, args).await,
        Call::Collections(args, _) => handle_collections(state, args).await,
        Call::SpotifyCollections(args, _) => handle_spotify(state, args).await,
    }?;
    remap(&mut result, target, name, zone_id, action, value);
    Ok(result)
}

fn refuse_capability(
    env: Envelope,
    target: ZoneTarget,
    capability: Capability,
    availability: Support,
) -> Result<CallToolResult, CallToolError> {
    let refusal = availability
        .refusal(capability, vec!["hifi_music action=capabilities".into()])
        .ok_or_else(|| {
            CallToolError::new(std::io::Error::other(
                "cannot refuse a supported capability",
            ))
        })?;
    env.refused(
        format!(
            "{} is not available for {} zones",
            capability.name(),
            target.label()
        ),
        refusal,
    )
}

fn remap(
    result: &mut CallToolResult,
    target: ZoneTarget,
    name: &str,
    zone_id: &str,
    action: Action,
    input: Value,
) {
    let Some(envelope) = result
        .structured_content
        .as_mut()
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    envelope.insert("tool".into(), json!("hifi_music"));
    envelope.insert("operation".into(), json!(name));
    if !action.write() && envelope.get("outcome").and_then(Value::as_str) == Some("accepted") {
        // hifi_spotify uses a write envelope even for its account reads.
        envelope.insert("outcome".into(), json!("ok"));
    }
    if matches!(action, Action::Collections) && target == ZoneTarget::Spotify {
        envelope.insert(
            "scope".into(),
            json!(Scope::provider_only(target.provider())),
        );
    }

    let Value::Object(mut fields) = input else {
        return;
    };
    fields.retain(|_, value| !value.is_null());
    // Retain validated inputs omitted by delegates (e.g. queue item_id and
    // history filters), but prefer the delegate's resolved values and defaults.
    if let Some(Value::Object(resolved)) = envelope.remove("params") {
        for (key, value) in resolved {
            match key.as_str() {
                "zone_id" => {}
                "action" if matches!(action, Action::Control(..) | Action::Queue(..)) => {}
                "action"
                    if matches!(action, Action::Collections) && target == ZoneTarget::Spotify => {}
                "value" if matches!(action, Action::Control(_, Capability::Seek)) => {
                    fields.remove("value");
                    fields.insert("seconds".into(), value);
                }
                _ => {
                    fields.insert(key, value);
                }
            }
        }
    }
    let mut params = json!({"action": name, "zone_id": zone_id});
    if !fields.is_empty() {
        params["args_json"] = json!(Value::Object(fields).to_string());
    }
    envelope.insert("params".into(), params);
    if let Some(refusal) = envelope.get_mut("refusal").and_then(Value::as_object_mut) {
        if let Some(field) = refusal.get_mut("parameter") {
            if field.as_str() != Some("zone_id") {
                *field = json!("args_json");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_exposes_actions_for_the_target_not_a_roon_default() {
        let (read, write) = available(ZoneTarget::MusicAssistant);
        for action in ["search", "collections", "queue_read"] {
            assert!(read.contains(&action));
        }
        for action in [
            "play_ref",
            "queue_jump",
            "queue_remove",
            "queue_clear",
            "queue_reorder",
        ] {
            assert!(write.contains(&action));
        }
        assert!(!write.contains(&"seek"));
        let (read, write) = available(ZoneTarget::Upnp);
        assert!(read.contains(&"now_playing"));
        assert!(write.contains(&"play_pause"));
        assert!(!read.contains(&"search") && !write.contains(&"next"));
        assert!(available(ZoneTarget::HqPlayer).1.contains(&"seek"));
        assert!(available(ZoneTarget::Spotify).0.contains(&"collections"));
        assert!(available(ZoneTarget::Lms).1.contains(&"play_ref"));
        assert!(!available(ZoneTarget::AppleMusic).1.contains(&"play"));
        for zone in ["living-room", "sonos:living-room"] {
            let (read, write) = available(ZoneTarget::classify(zone));
            assert!(read.is_empty() && write.is_empty(), "{zone}");
        }
    }

    #[test]
    fn arguments_cannot_redirect_playback_or_turn_a_typo_into_play() {
        for input in [
            "[]",
            "null",
            r#"{"zone_id":null}"#,
            r#"{"zone_id":"roon:other"}"#,
        ] {
            assert!(parse(Some(input)).is_err(), "{input}");
        }
        let action = Action::Queue("reorder", Capability::QueueReorder);
        for input in [
            json!({"item_id":"queue-item", "position":3, "target_zone_id":"musicassistant:other"}),
            json!({"item_id":"queue-item", "position":-1}),
            json!({"position":3}),
        ] {
            assert!(prepare(
                action,
                ZoneTarget::MusicAssistant,
                "musicassistant:room",
                &input
            )
            .is_err());
        }
        let Call::Queue(args) = prepare(
            action,
            ZoneTarget::MusicAssistant,
            "musicassistant:room",
            &json!({"item_id":"queue-item", "position":0}),
        )
        .unwrap() else {
            panic!("expected queue reorder");
        };
        assert_eq!(args.zone_id, "musicassistant:room");
        assert_eq!(args.item_id.as_deref(), Some("queue-item"));
        assert_eq!(args.position, Some(0));
        assert!(prepare(
            Action::PlayQuery,
            ZoneTarget::Lms,
            "lms:room",
            &json!({"query":"album", "action":"queu"})
        )
        .is_err());
    }

    #[test]
    fn seek_uses_seconds_and_cannot_default_to_zero_on_bad_input() {
        let action = Action::Control("seek", Capability::Seek);
        for input in [
            json!({}),
            json!({"seconds":-1}),
            json!({"value":2,"seconds":3}),
        ] {
            assert!(prepare(action, ZoneTarget::HqPlayer, "hqplayer:room", &input).is_err());
        }
        let input = json!({"value": 12.5});
        let Call::Control(args) =
            prepare(action, ZoneTarget::HqPlayer, "hqplayer:room", &input).unwrap()
        else {
            panic!("expected control seek");
        };
        let mut result = Envelope::write("hifi_control", "seek")
            .param("value", args.value.unwrap())
            .text_result("accepted".into());
        remap(
            &mut result,
            ZoneTarget::HqPlayer,
            "seek",
            "hqplayer:room",
            action,
            input,
        );
        let env = result.structured_content.unwrap();
        let nested: Value =
            serde_json::from_str(env["params"]["args_json"].as_str().unwrap()).unwrap();
        assert_eq!(nested, json!({"seconds":12.5}));
    }

    #[test]
    fn remapped_result_keeps_resolved_playback_mode_and_data() {
        let mut result = Envelope::write("hifi_play", "queue")
            .param("zone_id", "lms:room")
            .param("action", "queue")
            .json_result(&json!({"message":"queued"}));
        remap(
            &mut result,
            ZoneTarget::Lms,
            "play_query",
            "lms:room",
            Action::PlayQuery,
            json!({"query":"album", "action":"queue"}),
        );
        let env = result.structured_content.unwrap();
        assert_eq!(env["tool"], "hifi_music");
        assert_eq!(env["operation"], "play_query");
        assert_eq!(env["outcome"], "accepted");
        assert_eq!(env["data"]["message"], "queued");
        assert_eq!(env["params"]["action"], "play_query");
        assert_eq!(env["params"]["zone_id"], "lms:room");
        let nested: Value =
            serde_json::from_str(env["params"]["args_json"].as_str().unwrap()).unwrap();
        assert_eq!(nested, json!({"query":"album", "action":"queue"}));
    }

    #[test]
    fn spotify_collections_preserve_the_requested_read_not_the_provider_verb() {
        let input = json!({"action":"playlists", "playlist_id":"list"});
        let Call::SpotifyCollections(args, capability) = prepare(
            Action::Collections,
            ZoneTarget::Spotify,
            "spotify:room",
            &input,
        )
        .unwrap() else {
            panic!("expected Spotify playlist read");
        };
        assert_eq!(args.action, "playlist_tracks");
        assert_eq!(capability, Capability::SavedPlaylists);
        let mut result = Envelope::write("hifi_spotify", "spotify_content")
            .param("action", args.action)
            .json_result(&json!({"items":[]}));
        remap(
            &mut result,
            ZoneTarget::Spotify,
            "collections",
            "spotify:room",
            Action::Collections,
            input.clone(),
        );
        let env = result.structured_content.unwrap();
        assert_eq!(env["outcome"], "ok");
        assert_eq!(env["scope"], json!({"provider":"spotify"}));
        let nested: Value =
            serde_json::from_str(env["params"]["args_json"].as_str().unwrap()).unwrap();
        assert_eq!(nested, input);
    }
}
