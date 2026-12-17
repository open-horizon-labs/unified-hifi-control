use crate::{
    adapters::lms::{LmsPlayTarget, LmsSearchResultType},
    api::AppState,
    mcp::{
        envelope::{Envelope, Provider, Refusal, Scope},
        refs::RefTarget,
    },
};
use rust_mcp_sdk::schema::{schema_utils::CallToolError, CallToolResult};
use serde_json::{json, Value};

pub(super) async fn handle(
    state: &AppState,
    tool: &'static str,
    action: &str,
    zone: &str,
    op: &str,
    value: Value,
) -> Result<CallToolResult, CallToolError> {
    let scope = Scope::for_zone(state, zone, Provider::Lms).await;
    let valid_zone =
        scope.zone_name.is_some() && zone.strip_prefix("lms:").is_some_and(|raw| !raw.is_empty());
    let env = if op == "set_favorite" {
        Envelope::write(tool, action)
    } else {
        Envelope::read(tool, action)
    }
    .param("zone_id", zone)
    .param("action", action)
    .scope(scope);
    if !valid_zone {
        let detail = "Unknown LMS zone; call hifi_zones";
        return env.refused(
            detail,
            Refusal::UnknownTarget {
                parameter: "zone_id",
                discover_with: "hifi_zones",
                detail: detail.into(),
            },
        );
    }
    if !matches!(op, "favorite_albums" | "marks" | "set_favorite") {
        let detail = "Unknown Favorites action";
        return env.refused(
            detail,
            Refusal::invalid_parameter("action", &["albums", "status", "add", "remove"], detail),
        );
    }
    if value["profile_id"] != "server" {
        let detail = "LMS Favorites use the shared server library; pass profile_id=server";
        return env.refused(
            detail,
            Refusal::invalid_parameter("profile_id", &["server"], detail),
        );
    }
    let mut env = env.param("profile_id", "server");
    let mut params = json!({"zone_id":zone,"profile_id":"server"});
    let token = if op == "favorite_albums" {
        if !value["item_ref"].is_null() {
            let detail = "Leave ref unset when listing favorite albums";
            return env.refused(detail, Refusal::invalid_parameter("ref", &[], detail));
        }
        if value["limit"].as_u64() == Some(0) {
            let detail = "Page size must be positive";
            return env.refused(detail, Refusal::invalid_parameter("limit", &[], detail));
        }
        for key in ["offset", "limit"] {
            if let Some(n) = value[key].as_u64() {
                params[key] = json!(n);
                env = env.param(key, n);
            }
        }
        None
    } else {
        let Some(token) = value["item_ref"].as_str() else {
            let detail = "Pass a recent LMS library album or track ref";
            return env.refused(detail, Refusal::invalid_parameter("ref", &[], detail));
        };
        let Some(target) = state.mcp_refs.resolve(token).await else {
            let detail = "Unknown or expired ref; find the LMS album or track again";
            return env.refused(
                detail,
                Refusal::UnknownTarget {
                    parameter: "ref",
                    discover_with: "hifi_search",
                    detail: detail.into(),
                },
            );
        };
        let RefTarget::Lms {
            target: LmsPlayTarget::Library { kind, id },
            title,
        } = target
        else {
            let detail = "LMS Favorites require a local LMS library album or track ref";
            return env.refused(detail, Refusal::invalid_parameter("ref", &[], detail));
        };
        let kind = match kind {
            LmsSearchResultType::Album => "album",
            LmsSearchResultType::Track => "track",
            LmsSearchResultType::Artist => {
                let detail = "Only LMS library albums and tracks have a Favorites status here";
                return env.refused(detail, Refusal::invalid_parameter("ref", &[], detail));
            }
        };
        env = env.param("ref", token);
        params["kind"] = json!(kind);
        params["id"] = json!(id);
        params["title"] = json!(title);
        if op == "set_favorite" {
            params["enabled"] = value["enabled"].clone();
        }
        Some(token)
    };
    let mut result = match state
        .adapter_registry
        .library_content("lms", op, &params)
        .await
    {
        Ok(result) => result,
        Err(error) => return env.failed(error),
    };
    if let Some(token) = token {
        result["item_ref"] = json!(token);
    } else {
        let Some(rows) = result["items"].as_array_mut() else {
            return env.failed("LMS did not return a favorite album page");
        };
        for row in rows {
            let (Some(id), Some(title)) = (row["id"].as_i64(), row["title"].as_str()) else {
                return env.failed("LMS returned a favorite album without a library identity");
            };
            let token = state
                .mcp_refs
                .mint(RefTarget::Lms {
                    target: LmsPlayTarget::Library {
                        kind: LmsSearchResultType::Album,
                        id,
                    },
                    title: title.to_owned(),
                })
                .await;
            *row = json!({"kind":"Album","Title":title,"Artist":row["artist"],"item_ref":token});
        }
    }
    Ok(env.json_result(&result))
}
