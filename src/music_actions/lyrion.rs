//! Route the existing DJ catalog actions to Lyrion. The adapter handles IDs;
//! clients receive only references minted by the same table as hifi_play_ref.
use crate::{
    adapters::lms::{LmsAdapter, LmsPlayTarget, LmsSearchResultType as Kind},
    api::AppState,
    library_playback::ItemUnavailable,
    mcp::{
        envelope::{Envelope, Provider, Refusal, Scope},
        refs::RefTarget,
        tools::collections::mint_image,
    },
};
use anyhow::{Context, Result};
use rust_mcp_sdk::schema::{schema_utils::CallToolError, CallToolResult};
use serde_json::Value;

pub(super) const READ: &[&str] = &[
    "library_albums",
    "library_tracks",
    "library_genres",
    "library_status",
    "find_album",
    "album_details",
    "album_tracks",
    "album_track_times",
    "artist_details",
    "artist_appearances",
];

pub(super) async fn handle(
    state: &AppState,
    tool: &'static str,
    action: &str,
    zone: &str,
    op: &str,
    mut value: Value,
) -> Result<CallToolResult, CallToolError> {
    let scope = Scope::for_zone(state, zone, Provider::Lms).await;
    let zone_known =
        scope.zone_name.is_some() && zone.strip_prefix("lms:").is_some_and(|id| !id.is_empty());
    let env = if op == "add_to_library" {
        Envelope::write(tool, action)
    } else {
        Envelope::read(tool, action)
    }
    .param("zone_id", zone)
    .param("action", action)
    .scope(scope);
    if !zone_known {
        let detail = "Unknown zone; call hifi_zones";
        return env.refused(
            detail,
            Refusal::UnknownTarget {
                parameter: "zone_id",
                discover_with: "hifi_zones",
                detail: detail.into(),
            },
        );
    }
    if op.is_empty() {
        let detail = "Unknown music action; discover the actions for this zone";
        return env.refused(detail, Refusal::invalid_parameter("action", &[], detail));
    }
    if !READ.contains(&op) {
        let detail = "This action is not wired to the Lyrion catalog";
        return env.refused(
            detail,
            Refusal::NotImplemented {
                operation: op.into(),
                tracked_by: "#959",
                alternatives: vec!["hifi_capabilities".into()],
                detail: detail.into(),
            },
        );
    }

    // LMS uses the indexed server library. Roon listener IDs do not select a
    // different LMS library or change the result of a status read.
    let text_keys: &[&str] = match op {
        "find_album" => &["title", "artist"],
        "library_albums" => &["terms"],
        "library_tracks" => &["title", "album", "album_artist"],
        _ => &[],
    };
    for &key in text_keys {
        if value[key].is_null() && !(op == "find_album" && key == "title") {
            continue;
        }
        let Some(text) = value[key]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 1024 && !s.chars().any(char::is_control))
        else {
            let detail = "Expected nonempty catalog text of at most 1024 bytes";
            return env.refused(detail, Refusal::invalid_parameter(key, &[], detail));
        };
        if op == "library_tracks" && key == "title" && text.starts_with("sql=") {
            let detail = "Expected a plain track title; Lyrion query expressions are not accepted";
            return env.refused(detail, Refusal::invalid_parameter(key, &[], detail));
        }
        if value[key].as_str() != Some(text) {
            value[key] = text.to_owned().into();
        }
    }
    if value["filters"]["genres"].as_array().is_some_and(|names| {
        names.iter().any(|name| {
            name.as_str()
                .is_some_and(|s| s.trim_start().starts_with("sql="))
        })
    }) {
        let detail = "Use plain genre names; Lyrion query expressions are not accepted";
        return env.refused(detail, Refusal::invalid_parameter("filters", &[], detail));
    }
    let service_requested = op == "find_album" && !value["service"].is_null();
    if service_requested && !matches!(value["service"].as_str(), Some("tidal" | "qobuz")) {
        let detail = "service must be tidal or qobuz";
        return env.refused(
            detail,
            Refusal::invalid_parameter("service", &["tidal", "qobuz"], detail),
        );
    }
    if matches!(op, "album_tracks" | "album_track_times") && value["include_hidden"] == true {
        let detail = "Lyrion's indexed catalog has no Roon-style hidden-track selection";
        return env.refused(
            detail,
            Refusal::ProviderLimitation {
                operation: op.into(),
                alternatives: vec![tool.into()],
                detail: detail.into(),
            },
        );
    }
    if value["limit"].as_u64() == Some(0) {
        let detail = "Page size must be positive";
        return env.refused(detail, Refusal::invalid_parameter("limit", &[], detail));
    }

    let expected = match op {
        "library_status" | "album_details" | "album_tracks" | "album_track_times" => {
            Some(Kind::Album)
        }
        "artist_details" | "artist_appearances" => Some(Kind::Artist),
        _ => None,
    };
    if let Some(expected) = expected {
        let Some(token) = value["item_ref"].as_str() else {
            let detail = "Select an item using its reference from a recent catalog result";
            return env.refused(detail, Refusal::invalid_parameter("ref", &[], detail));
        };
        let Some(resolved) = state.mcp_refs.resolve(token).await else {
            return stale_ref(
                env,
                "Unknown or expired catalog reference; refresh the selection",
            );
        };
        let RefTarget::Lms {
            target: LmsPlayTarget::Library { kind, id },
            title,
        } = resolved
        else {
            let detail = "Expected a typed Lyrion library reference";
            return env.refused(detail, Refusal::invalid_parameter("ref", &[], detail));
        };
        if kind != expected || id <= 0 {
            let detail = format!("Expected a Lyrion {expected} reference");
            return env.refused(&detail, Refusal::invalid_parameter("ref", &[], &detail));
        }
        value["target_id"] = id.into();
        value["target_title"] = title.into();
    }
    value["zone_id"] = zone.into();
    let mut data = match state
        .adapter_registry
        .library_content("lms", op, &value)
        .await
    {
        Ok(data) => data,
        Err(error) if error.is::<ItemUnavailable>() => return stale_ref(env, &error.to_string()),
        Err(error)
            if LmsAdapter::is_catalog_limitation(&error)
                && (!value["filters"].is_null() || !value["sort"].is_null()) =>
        {
            let detail = error.to_string();
            return env.refused(
                &detail,
                Refusal::ProviderLimitation {
                    operation: op.into(),
                    alternatives: vec![tool.into()],
                    detail: detail.clone(),
                },
            );
        }
        Err(error) => {
            tracing::debug!(operation = op, error = ?error, "Lyrion catalog request failed");
            return env.failed(error.to_string());
        }
    };
    if service_requested && data["verdict"] == "not-found" {
        let detail = "No matching edition in the indexed Lyrion library; this lookup does not query the requested streaming service";
        return env.refused(
            detail,
            Refusal::NotImplemented {
                operation: op.into(),
                tracked_by: "#402",
                alternatives: vec!["hifi_search".into()],
                detail: detail.into(),
            },
        );
    }
    match publish(state, zone, &mut data).await {
        Ok(()) => Ok(env.json_result(&data)),
        Err(error) => env.failed(error.to_string()),
    }
}

fn stale_ref(env: Envelope, detail: &str) -> Result<CallToolResult, CallToolError> {
    env.refused(
        detail,
        Refusal::UnknownTarget {
            parameter: "ref",
            discover_with: "hifi_search",
            detail: detail.into(),
        },
    )
}

async fn publish(state: &AppState, zone: &str, data: &mut Value) -> Result<()> {
    let mut pending = vec![data];
    while let Some(node) = pending.pop() {
        match node {
            Value::Object(fields) => {
                if let Some(target) = fields.remove("_lms_target") {
                    let kind = serde_json::from_value(target["kind"].clone())
                        .context("Invalid Lyrion catalog item type")?;
                    let id = target["id"]
                        .as_i64()
                        .filter(|&id| id > 0)
                        .context("Invalid Lyrion catalog item ID")?;
                    let title = target["title"]
                        .as_str()
                        .context("Missing Lyrion catalog item title")?;
                    let token = state
                        .mcp_refs
                        .mint(RefTarget::Lms {
                            target: LmsPlayTarget::Library { kind, id },
                            title: title.to_owned(),
                        })
                        .await;
                    fields.insert("item_ref".into(), token.into());
                }
                if let Some(key) = fields.remove("_lms_image") {
                    if let Some(image) = mint_image(state, zone, key.as_str()).await {
                        fields.insert("image".into(), image.into());
                    }
                }
                pending.extend(
                    fields
                        .values_mut()
                        .filter(|v| v.is_object() || v.is_array()),
                );
            }
            Value::Array(rows) => pending.extend(rows),
            _ => {}
        }
    }
    Ok(())
}
