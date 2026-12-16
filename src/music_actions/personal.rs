use super::{flag, handle, number, text};
use crate::adapters::roon::native::{
    personal::{Action, LaterFilter, LaterState, Mark},
    Request,
};
use anyhow::{bail, Result};
use serde_json::Value;

pub(super) const READ: &[&str] = &[
    "profiles",
    "marks",
    "library_status",
    "listen_later",
    "listen_later_state",
];
pub(super) const WRITE: &[&str] = &["set_favorite", "add_to_library", "set_listen_later"];
pub(super) const HELP:&str="profiles takes no arguments. Use the listener's explicit profile_id for all other personal actions. marks(item_ref) and set_favorite(item_ref,enabled:boolean) apply to an album or track. library_status(item_ref), add_to_library(item_ref), listen_later_state(item_ref) and set_listen_later(item_ref,state=pending|played|removed) require an album. listen_later accepts filter=all|pending|played, language, offset and limit.";

pub(super) fn build(action: &str, _zone: &str, a: &Value) -> Result<Request> {
    if action == "profiles" {
        return Ok(Request::Personal(Action::Profiles));
    }
    let profile_id = text(a, "profile_id")?;
    let item = || handle(a, "item_ref");
    Ok(Request::Personal(match action {
        "marks" => Action::Marks {
            profile_id,
            item: item()?,
        },
        "set_favorite" => Action::SetMark {
            profile_id,
            item: item()?,
            state: if flag(a, "enabled")? {
                Mark::Favorite
            } else {
                Mark::Clear
            },
        },
        "library_status" => Action::LibraryStatus {
            profile_id,
            album: item()?,
        },
        "add_to_library" => Action::AddToLibrary {
            profile_id,
            album: item()?,
        },
        "listen_later_state" => Action::ListenLaterState {
            profile_id,
            album: item()?,
        },
        "set_listen_later" => Action::SetListenLater {
            profile_id,
            album: item()?,
            state: match text(a, "state")?.as_str() {
                "pending" => LaterState::Pending,
                "played" => LaterState::Played,
                "removed" => LaterState::Removed,
                _ => bail!("invalid Listen Later state"),
            },
        },
        "listen_later" => Action::ListenLater {
            profile_id,
            languages: vec![a["language"].as_str().unwrap_or("en").into()],
            filter: match a["filter"].as_str().unwrap_or("all") {
                "all" => LaterFilter::All,
                "pending" => LaterFilter::Pending,
                "played" => LaterFilter::Played,
                _ => bail!("invalid Listen Later filter"),
            },
            offset: number(a, "offset", 0)?,
            limit: number(a, "limit", 25)?,
        },
        _ => bail!("unknown personal action"),
    }))
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn missing_preferences_never_clear_marks() {
        let mut a = json!({"item_ref":{"handle":{"epoch":1,"oid":2}}});
        assert!(build("marks", "room", &a).is_err());
        a["profile_id"] = json!("aa");
        assert!(build("set_favorite", "room", &a).is_err());
        a["enabled"] = json!(false);
        assert!(matches!(
            build("set_favorite", "room", &a),
            Ok(Request::Personal(Action::SetMark {
                state: Mark::Clear,
                ..
            }))
        ));
    }
}
