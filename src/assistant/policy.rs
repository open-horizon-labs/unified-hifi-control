//! The canonical catalog describes tools, not authority. This boundary assigns
//! permissions to specific actions; unclassified actions cannot run.

use std::sync::LazyLock;

use regex::Regex;
use rust_mcp_sdk::schema::{CallToolRequestParams, Tool};
use serde_json::{json, Map, Value};

use crate::{api::AppState, app::assistant::Access, mcp::handler::HifiMcpHandler};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Effect {
    Read,
    Room,
    Configure,
    Installation,
}

pub(super) struct Grant {
    pub access: Access,
    pub zone: Option<String>,
}

pub(super) struct Call {
    pub name: String,
    pub args: Map<String, Value>,
    pub effect: Effect,
}

fn supported_family(name: &str) -> bool {
    matches!(
        name,
        "hifi_zones"
            | "hifi_now_playing"
            | "hifi_capabilities"
            | "hifi_status"
            | "hifi_listening_history"
            | "hifi_music_details"
            | "hifi_search"
            | "hifi_collections"
            | "hifi_play"
            | "hifi_play_ref"
            | "hifi_queue"
            | "hifi_control"
            | "hifi_devices"
            | "hifi_zone_group"
            | "hifi_spotify"
            | "hifi_apple_music"
            | "hifi_hqplayer_status"
            | "hifi_hqplayer_profiles"
            | "hifi_hqplayer_outputs"
            | "hifi_hqplayer_load_profile"
            | "hifi_hqplayer_set_pipeline"
            | "hifi_hqplayer_output_control"
    )
}

pub(super) fn catalog() -> Vec<Tool> {
    HifiMcpHandler::available_tools()
        .into_iter()
        .filter(|tool| supported_family(&tool.name))
        .collect()
}

pub(super) fn wire_tools(tools: &[Tool]) -> Value {
    let functions: Vec<_> = tools
        .iter()
        .map(|tool| {
            json!({"type": "function", "name": tool.name, "description": tool.description,
            "parameters": tool.input_schema, "strict": false})
        })
        .collect();
    json!([{"type":"namespace", "name":"uhc", "description":"Unified Hi-Fi Control installation tools", "tools":functions}])
}

fn classify(name: &str, action: &str) -> Option<Effect> {
    use Effect::*;
    Some(match (name, action) {
        (
            "hifi_zones"
            | "hifi_now_playing"
            | "hifi_capabilities"
            | "hifi_status"
            | "hifi_listening_history"
            | "hifi_music_details"
            | "hifi_search"
            | "hifi_hqplayer_status"
            | "hifi_hqplayer_profiles"
            | "hifi_hqplayer_outputs",
            _,
        ) => Read,
        ("hifi_collections", "browse" | "playlists" | "favorites")
        | ("hifi_queue", "read")
        | ("hifi_devices", "list" | "links")
        | ("hifi_zone_group", "status") => Read,
        (
            "hifi_spotify",
            "playlists"
            | "playlist_tracks"
            | "saved_tracks"
            | "saved_tracks_check"
            | "browse_categories"
            | "browse_category_playlists"
            | "browse_featured_playlists"
            | "browse_new_releases",
        ) => Read,
        (
            "hifi_apple_music",
            "catalog_search" | "library" | "playlists" | "playlist_tracks" | "recent"
            | "recommendations" | "favorites" | "context",
        ) => Read,
        ("hifi_play", "play" | "queue" | "radio" | "")
        | ("hifi_play_ref", "play" | "queue" | "radio" | "next" | "")
        | ("hifi_queue", "jump" | "reorder" | "remove" | "clear")
        | (
            "hifi_control",
            "play" | "pause" | "playpause" | "next" | "previous" | "seek" | "stop" | "mute"
            | "repeat_off" | "repeat_context" | "repeat_track" | "shuffle_on" | "shuffle_off"
            | "volume_set" | "volume_up" | "volume_down",
        )
        | ("hifi_devices", "control")
        | ("hifi_apple_music", "play_next" | "queue_append" | "queue_plan") => Room,
        ("hifi_devices", "link" | "unlink")
        | ("hifi_hqplayer_load_profile" | "hifi_hqplayer_set_pipeline", _)
        | ("hifi_hqplayer_output_control", "select" | "stop" | "route_remove") => Configure,
        ("hifi_queue", "transfer")
        | ("hifi_zone_group", "join" | "leave")
        | ("hifi_devices", "set_ceiling")
        | (
            "hifi_spotify",
            "saved_tracks_add"
            | "saved_tracks_remove"
            | "create_playlist"
            | "update_playlist"
            | "playlist_add"
            | "playlist_replace"
            | "playlist_remove",
        )
        | (
            "hifi_apple_music",
            "playlist_create" | "playlist_update" | "playlist_add" | "playlist_remove"
            | "favorite_add" | "favorite_remove" | "feedback" | "clear_feedback",
        ) => Installation,
        // Settings and providers with no canonical tool stay in Settings. Do not
        // let output-route import/relay control provide a generic networking primitive
        // or forward raw device diagnostic reports to a model.
        _ => return None,
    })
}

pub(super) fn prepare(
    tools: &[Tool],
    grant: &Grant,
    name: String,
    mut args: Map<String, Value>,
) -> Result<Call, &'static str> {
    let tool = tools
        .iter()
        .find(|tool| tool.name == name)
        .ok_or("This tool is not available on this installation.")?;
    let schema =
        serde_json::to_value(&tool.input_schema).map_err(|_| "Tool schema is unavailable.")?;
    // A confirm boolean or idempotency key written by the model never grants authority.
    args.remove("confirm");
    args.remove("idempotency_key");
    if args
        .keys()
        .any(|key| schema["properties"].get(key).is_none())
    {
        return Err("The request included an argument outside the canonical tool schema.");
    }
    let action = args.get("action").and_then(Value::as_str).unwrap_or("");
    let effect = classify(&name, action)
        .ok_or("That operation is not available in chat. Use UHC's local controls or Settings.")?;
    match (effect, grant.access) {
        (Effect::Read, _) | (Effect::Installation, Access::Manage) => {}
        (Effect::Room, Access::Control | Access::Configure) | (Effect::Configure, Access::Configure) => {
            let zone = grant.zone.as_deref().ok_or("Select a room before requesting a change.")?;
            if args.get("zone_id").and_then(Value::as_str) != Some(zone)
                || (name == "hifi_devices" && action == "control" && args.get("device_id").is_some_and(|id| !id.is_null())) {
                return Err("This change must address exactly the selected room, not another room or device.");
            }
        }
        _ => return Err("This turn does not grant permission for that change. Choose the appropriate access before asking again."),
    }
    if args.values().any(contains_secret) {
        return Err("The request contains credential-like text. Remove it before continuing.");
    }
    Ok(Call { name, args, effect })
}

pub(super) async fn execute(state: &AppState, mut call: Call, confirmation: Option<&str>) -> Value {
    if let Some(zone) = call.args.get("zone_id").and_then(Value::as_str) {
        if !crate::zone_list::visible_zones(state)
            .await
            .iter()
            .any(|known| known.zone_id == zone)
        {
            return refusal("That room is unavailable to the assistant.");
        }
    }
    if call.effect != Effect::Read {
        let Some(id) = confirmation else {
            return refusal("A local confirmation is required.");
        };
        if call.name == "hifi_apple_music" || call.name == "hifi_zone_group" {
            call.args.insert("confirm".into(), Value::Bool(true));
        }
        if call.name == "hifi_apple_music" {
            call.args.insert("idempotency_key".into(), json!(id));
        }
    }
    let params = CallToolRequestParams {
        name: call.name,
        arguments: Some(call.args),
        meta: Default::default(),
        input_responses: None,
        request_state: None,
    };
    let Ok(result) = HifiMcpHandler::new(state.clone()).call_tool(params).await else {
        return refusal("The canonical tool did not return an outcome.");
    };
    let Some(mut envelope) = result.structured_content else {
        return refusal("The canonical tool did not return an outcome.");
    };
    scrub(&mut envelope);
    envelope
}

pub(super) fn refusal(message: &'static str) -> Value {
    json!({"source":"assistant_policy", "outcome":"denied", "detail":message})
}

static SECRET: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(concat!(
    r"(?i)\bbearer\s+\S+|\b(?:password|secret|api[_ -]?key|access[_ -]?token|refresh[_ -]?token|client[_ -]?secret|authorization|cookie)\s*[:=]\s*\S+",
    r"|\bsk-[A-Za-z0-9_-]{12,}|\beyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+",
    r"|\bhttps?://[^\s/@]+:[^\s/@]+@[^\s]+|-----BEGIN [^-]*PRIVATE KEY-----"
)).ok()
});

pub(super) fn sensitive(text: &str) -> bool {
    SECRET.as_ref().is_none_or(|pattern| pattern.is_match(text))
}

pub(super) fn safe_text(text: &str) -> String {
    SECRET.as_ref().map_or_else(
        || "[redacted]".into(),
        |pattern| pattern.replace_all(text, "[redacted]").into_owned(),
    )
}

fn contains_secret(value: &Value) -> bool {
    match value {
        Value::String(value) => sensitive(value),
        Value::Array(values) => values.iter().any(contains_secret),
        Value::Object(values) => values
            .iter()
            .any(|(key, value)| private_field(key) || contains_secret(value)),
        _ => false,
    }
}

fn private_field(key: &str) -> bool {
    let normalized = key.to_ascii_lowercase().replace(['-', '_'], "");
    [
        "password",
        "secret",
        "token",
        "apikey",
        "credential",
        "authorization",
        "cookie",
        "header",
        "privatekey",
    ]
    .iter()
    .any(|part| normalized.contains(part))
        || matches!(
            normalized.as_str(),
            "host"
                | "hostname"
                | "bind"
                | "address"
                | "ip"
                | "mac"
                | "email"
                | "url"
                | "artworkurl"
                | "imageurl"
                | "hqpallow"
                | "detail"
                | "excerpts"
                | "raw"
        )
}

fn scrub(value: &mut Value) {
    match value {
        Value::Object(values) => values.retain(|key, value| {
            if private_field(key) || sensitive(key) {
                return false;
            }
            scrub(value);
            true
        }),
        Value::Array(values) => {
            values.truncate(100);
            for value in values {
                scrub(value);
            }
        }
        Value::String(text) => {
            // External URLs are unnecessary to act on music; canonical opaque
            // refs and provider URIs (e.g. spotify:track:...) remain usable.
            if sensitive(text) || text.contains("://") {
                *text = "[redacted]".into();
            } else if text.chars().count() > 1500 {
                *text = text.chars().take(1500).collect();
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prepare_call(access: Access, name: &str, args: Value) -> Result<Call, &'static str> {
        prepare(
            &crate::mcp::tools::list_tools(true),
            &Grant {
                access,
                zone: Some("roon:a".into()),
            },
            name.into(),
            args.as_object().unwrap().clone(),
        )
    }

    #[test]
    fn room_grant_checks_exact_target_and_does_not_grant_config() {
        let control = |zone| json!({"zone_id":zone,"action":"pause"});
        let link = json!({"zone_id":"roon:a","action":"link","device_id":"denon:test"});
        assert!(prepare_call(Access::Control, "hifi_control", control("roon:a")).is_ok());
        assert!(prepare_call(Access::Control, "hifi_control", control("roon:b")).is_err());
        assert!(prepare_call(Access::Read, "hifi_devices", link.clone()).is_err());
        assert!(prepare_call(Access::Control, "hifi_devices", link.clone()).is_err());
        assert_eq!(
            prepare_call(Access::Configure, "hifi_devices", link)
                .unwrap()
                .effect,
            Effect::Configure
        );
    }

    #[test]
    fn model_cannot_confirm_or_gain_new_powers() {
        let args = json!({"action":"join","zone_id":"roon:a","confirm":true});
        assert!(prepare_call(Access::Control, "hifi_zone_group", args.clone()).is_err());
        let call = prepare_call(Access::Manage, "hifi_zone_group", args).unwrap();
        assert!(!call.args.contains_key("confirm"));
        assert!(prepare_call(Access::Manage, "shell", json!({})).is_err());
        assert!(prepare_call(
            Access::Configure,
            "hifi_hqplayer_output_control",
            json!({"action":"route_add","zone_id":"roon:a","host":"127.0.0.1"})
        )
        .is_err());
        assert!(prepare_call(
            Access::Read,
            "hifi_devices",
            json!({"action":"future_write"})
        )
        .is_err());
    }

    #[test]
    fn apple_queue_plan_is_a_write_even_without_a_confirm_parameter() {
        let plan = json!({"action":"queue_plan", "zone_id":"roon:a", "items":["ref1"]});
        assert!(prepare_call(Access::Read, "hifi_apple_music", plan.clone()).is_err());
        assert_eq!(
            prepare_call(Access::Control, "hifi_apple_music", plan)
                .unwrap()
                .effect,
            Effect::Room
        );
    }

    #[test]
    fn canonical_history_is_read_only_when_present() {
        assert_eq!(classify("hifi_listening_history", ""), Some(Effect::Read));
        let tools = crate::mcp::tools::list_tools(true);
        let registered = tools
            .iter()
            .any(|tool| tool.name == "hifi_listening_history");
        assert_eq!(
            prepare_call(Access::Read, "hifi_listening_history", json!({})).is_ok(),
            registered
        );
    }

    #[test]
    fn cloud_payload_preserves_outcome_but_not_credentials_or_addresses() {
        let mut value = json!({"outcome":"accepted","params":{"zone_id":"roon:a"},"data":{"refresh_token":"opaque","host":"test.lan","title":"https://u:p@test.lan/path"},"refusal":{"reason":"backend_error","detail":"unsanitized response"}});
        scrub(&mut value);
        assert_eq!(
            value,
            json!({"outcome":"accepted","params":{"zone_id":"roon:a"},"data":{"title":"[redacted]"},"refusal":{"reason":"backend_error"}})
        );
    }
}
