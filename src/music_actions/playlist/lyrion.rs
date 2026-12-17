use super::TOOL;
use crate::{
    adapters::lms::{LmsPlayTarget, LmsSearchResultType},
    api::AppState,
    mcp::{
        envelope::{Envelope, Provider, Refusal, Scope},
        refs::RefTarget,
    },
    music_actions::references,
};
use anyhow::{ensure, Context, Result};
use rust_mcp_sdk::schema::{schema_utils::CallToolError, CallToolResult};
use serde_json::{json, Value};

pub(crate) const READ: &[&str] = &[
    "list_playlists",
    "get_playlist",
    "list_playlist_items",
    "get_playlist_artists",
    "list_playlist_genres",
];
pub(crate) const WRITE: &[&str] = &[
    "create_playlist",
    "move_playlist_items",
    "remove_playlist_items",
    "delete_playlist",
];

pub(super) async fn handle(
    state: &AppState,
    action: &str,
    operation: &str,
    zone: &str,
    mut params: Value,
) -> Result<CallToolResult, CallToolError> {
    let scope = Scope::for_zone(state, zone, Provider::Lms).await;
    let known = scope.zone_name.is_some();
    let env = if WRITE.contains(&operation) {
        Envelope::write(TOOL, action)
    } else {
        Envelope::read(TOOL, action)
    }
    .param("zone_id", zone)
    .param("action", action)
    .scope(scope);
    if !known {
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
    if !READ.contains(&operation) && !WRITE.contains(&operation) {
        let alternatives = vec![
            "hifi_playlist action=list".into(),
            "hifi_capabilities".into(),
        ];
        let (detail, is_gap) = match action {
            "rename" => ("Lyrion rename can overwrite an existing saved playlist; this tool does not issue it", true),
            "append_tracks" | "append_albums" => ("Lyrion saved playlist append is not wired: the native add command suppresses duplicates and does not confirm ordered append", true),
            "folders" => ("Lyrion saved playlist folders are not wired to this tool", true),
            _ => ("Lyrion saved playlists do not expose Roon Smart playlist criteria", false),
        };
        return env.refused(
            detail,
            if is_gap {
                Refusal::NotImplemented {
                    operation: operation.into(),
                    alternatives,
                    tracked_by: "#959",
                    detail: detail.into(),
                }
            } else {
                Refusal::ProviderLimitation {
                    operation: operation.into(),
                    alternatives,
                    detail: detail.into(),
                }
            },
        );
    }
    if !params["profile_id"].is_null() && params["profile_id"] != "server" {
        let detail =
            "Lyrion saved playlists use the shared server profile, not individual listeners";
        return env.refused(
            detail,
            Refusal::invalid_parameter("profile_id", &["server"], detail),
        );
    }
    if let Err(e) =
        references::resolve(&mut params, zone).and_then(|()| validate_refs(operation, &params))
    {
        return env.refused(
            &e,
            Refusal::invalid_parameter(
                "action",
                &["Use playlist_ref and row item_ref from recent results for the same zone"],
                e.to_string(),
            ),
        );
    }
    params["zone_id"] = json!(zone);
    let mut data = match state
        .adapter_registry
        .library_content("lms", operation, &params)
        .await
    {
        Ok(data) => data,
        Err(e) => return env.refused(&e, Refusal::backend_error(e.to_string())),
    };
    if let Err(e) = references::publish(&mut data, zone) {
        return env.refused(&e, Refusal::backend_error(e.to_string()));
    }
    if operation == "list_playlist_items" {
        publish_tracks(state, &mut data).await;
    }
    Ok(env.json_result(&data))
}

fn validate_refs(operation: &str, params: &Value) -> Result<()> {
    if matches!(
        operation,
        "list_playlists" | "list_playlist_genres" | "create_playlist"
    ) {
        return Ok(());
    }
    let playlist = &params["playlist_ref"]["handle"];
    ensure!(
        playlist["kind"] == "lms_saved_playlist",
        "expected a saved playlist_ref from Lyrion"
    );
    if operation == "delete_playlist" {
        ensure!(
            params["kind"] == "Plain",
            "deletion requires explicit kind=Plain"
        );
    }
    if matches!(operation, "move_playlist_items" | "remove_playlist_items") {
        let check = |row: &Value| -> Result<()> {
            let h = &row["item_ref"]["handle"];
            ensure!(
                h["kind"] == "lms_saved_row"
                    && h["playlist"] == playlist["identity"]
                    && h["offset"] == row["offset"],
                "playlist row reference does not match its playlist and offset"
            );
            Ok(())
        };
        for row in params["items"]
            .as_array()
            .context("select playlist items to edit")?
        {
            check(row)?;
        }
        if operation == "move_playlist_items" {
            check(&params["relative"])?;
        }
    }
    Ok(())
}

// The row selection is distinct from its playable track. Publish the latter
// into the same resolver as LMS search/collections; never expose the raw id.
async fn publish_tracks(state: &AppState, data: &mut Value) {
    let Some(items) = data["items"].as_array_mut() else {
        return;
    };
    for item in items {
        let Some(row) = item["row"].as_object_mut() else {
            continue;
        };
        let track = match (
            row.remove("media_track").and_then(|v| v.as_i64()),
            row["title"].as_str(),
        ) {
            (Some(id), Some(title)) => Some(
                state
                    .mcp_refs
                    .mint(RefTarget::Lms {
                        target: LmsPlayTarget::Library {
                            kind: LmsSearchResultType::Track,
                            id,
                        },
                        title: title.into(),
                    })
                    .await,
            ),
            _ => None,
        };
        row.insert("track".into(), json!(track));
    }
}
