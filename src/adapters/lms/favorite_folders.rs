use super::{
    favorites::{playable_favorite_url, safe_url_text, stream_url},
    lms_flag, lms_player_id, LmsAdapter, RADIO_ROOT_PATH,
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde_json::{json, Value};

const PAGE_SIZE: usize = 50;
const REWALK_PAGE_BUDGET: usize = 24;

impl LmsAdapter {
    pub(super) async fn favorite_folders_content(
        &self,
        operation: &str,
        params: &Value,
    ) -> Result<Value> {
        ensure!(
            operation == "collections_favorite_folders",
            "Unknown LMS folder operation"
        );
        let offset = page_number(params, "offset", 0)?;
        let limit = page_number(params, "limit", 20)?.clamp(1, PAGE_SIZE);
        let path = params["path"].as_str().unwrap_or_else(|| {
            if params["media_type"] == "radio" {
                RADIO_ROOT_PATH
            } else {
                "favorites"
            }
        });
        let zone_id = params["zone_id"].as_str();
        let player = zone_id
            .map(|zone| lms_player_id(zone, "zone_id"))
            .transpose()?;

        let trail = match params.get("trail") {
            None => &[][..],
            Some(value) => value
                .as_array()
                .context("Invalid LMS folder trail")?
                .as_slice(),
        };
        self.favorite_browse_page(path, player.as_deref(), trail, offset, limit)
            .await
    }

    pub(super) async fn favorite_browse_page(
        &self,
        path: &str,
        player: Option<&str>,
        trail: &[Value],
        offset: usize,
        limit: usize,
    ) -> Result<Value> {
        if path == RADIO_ROOT_PATH {
            let player = player.context("LMS radio browsing requires a zone")?;
            return self.favorite_radio_menus(player, offset, limit).await;
        }

        let (menu, player, is_child) = match path {
            "favorites" => ("favorites", None, false),
            "favorites:folder" => ("favorites", None, true),
            _ => {
                let radio = path
                    .strip_prefix("radio:")
                    .context("Not an LMS favorite or radio location")?;
                let (menu, is_child) = match radio.split_once(':') {
                    // A legacy radio path ends in an XMLBrowser session ID.
                    // Only its menu survives; re-walk titles just like new paths.
                    Some((menu, _)) => (menu, true),
                    None => (radio, false),
                };
                ensure!(valid_radio_menu(menu), "Invalid LMS radio menu");
                let player = player.context("LMS radio browsing requires a zone")?;
                (menu, Some(player), is_child)
            }
        };
        let mut breadcrumb_id = None;
        let mut remaining_pages = REWALK_PAGE_BUDGET;
        if is_child {
            ensure!(
                !trail.is_empty(),
                "LMS folder location is missing its trail"
            );
            for step in trail {
                let title = step.as_str().context("Invalid LMS folder trail step")?;
                breadcrumb_id = Some(
                    self.find_favorite_folder(
                        menu,
                        player,
                        breadcrumb_id.as_deref(),
                        title,
                        &mut remaining_pages,
                    )
                    .await?,
                );
            }
        }

        let page = self
            .favorite_xml_page(menu, player, breadcrumb_id.as_deref(), offset, limit)
            .await?;
        let favorite = player.is_none();
        let items = page
            .rows()
            .iter()
            .filter_map(|row| {
                let title = row_title(row);
                let path = (title.is_some() && folder_id(row).is_some()).then(|| {
                    if favorite {
                        "favorites:folder".to_owned()
                    } else {
                        format!("radio:{menu}:folder")
                    }
                });
                let url = playback_url(row, favorite);
                if path.is_none() && url.is_none() {
                    return None;
                }

                let mut item = json!({
                    "title": title.unwrap_or(if favorite { "Favorite" } else { "Station" }),
                });
                if let Some(path) = path {
                    item["path"] = json!(path);
                }
                if let Some(url) = url {
                    if favorite {
                        item["kind"] = json!("favorite");
                    }
                    item["url"] = json!(url);
                }
                if let Some(image) = favorite_image_key(row) {
                    item["image_key"] = json!(image);
                }
                Some(item)
            })
            .collect::<Vec<_>>();
        Ok(json!({"items": items, "next_offset": page.next_offset}))
    }

    async fn favorite_radio_menus(
        &self,
        player: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Value> {
        let raw = self
            .rpc
            .execute(
                Some(player),
                vec![json!("radios"), json!(offset), json!(limit)],
            )
            .await
            .context("Could not list LMS radio menus")?;
        let page = NativePage::new(raw, "radioss_loop", offset, limit)?;
        let items = page
            .rows()
            .iter()
            .filter_map(|row| {
                let menu = row["cmd"].as_str().filter(|menu| valid_radio_menu(menu))?;
                Some(json!({
                    "title": row_title(row)?,
                    "path": format!("radio:{menu}"),
                }))
            })
            .collect::<Vec<_>>();
        Ok(json!({"items": items, "next_offset": page.next_offset}))
    }

    pub(super) async fn favorite_xml_page(
        &self,
        menu: &str,
        player: Option<&str>,
        item_id: Option<&str>,
        offset: usize,
        limit: usize,
    ) -> Result<NativePage> {
        let mut command = vec![
            json!(menu),
            json!("items"),
            json!(offset),
            json!(limit),
            json!("want_url:1"),
        ];
        if let Some(id) = item_id {
            command.push(json!(format!("item_id:{id}")));
        }
        let raw = self
            .rpc
            .execute(player, command)
            .await
            .context("Could not read LMS favorite or radio folder")?;
        NativePage::new(raw, "loop_loop", offset, limit)
    }

    /// Favorites rebuilds the OPML tree on each request; XMLBrowser skips
    /// the session component and uses the remaining indexes into that tree.
    /// Remote radio feeds can instead reuse the cached session. Neither can
    /// use a stored positional ID as a durable identity. Resolve each *unique*
    /// folder title in the current parent and send only IDs just read from LMS.
    async fn find_favorite_folder(
        &self,
        menu: &str,
        player: Option<&str>,
        parent_id: Option<&str>,
        title: &str,
        remaining_pages: &mut usize,
    ) -> Result<String> {
        let mut offset = 0;
        let mut found = None;
        loop {
            ensure!(
                *remaining_pages > 0,
                "LMS folder lookup exceeded its page budget; browse again from the root"
            );
            *remaining_pages -= 1;
            let page = self
                .favorite_xml_page(menu, player, parent_id, offset, PAGE_SIZE)
                .await?;
            for row in page
                .rows()
                .iter()
                .filter(|row| row_title(row) == Some(title))
            {
                if let Some(id) = folder_id(row) {
                    ensure!(
                        found.is_none(),
                        "LMS folder title is ambiguous in its parent"
                    );
                    found = Some(id.to_owned());
                }
            }
            match page.next_offset {
                Some(next) => offset = next,
                None => {
                    return found.context("LMS folder is no longer available");
                }
            }
        }
    }
}

fn page_number(params: &Value, key: &str, default: usize) -> Result<usize> {
    match params.get(key).filter(|v| !v.is_null()) {
        None => Ok(default),
        Some(value) => count_value(value).ok_or_else(|| anyhow!("Invalid LMS collection {key}")),
    }
}

fn valid_radio_menu(menu: &str) -> bool {
    !menu.is_empty()
        && menu
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

fn row_title(row: &Value) -> Option<&str> {
    ["name", "title"].into_iter().find_map(|key| {
        row[key].as_str().filter(|title| {
            !title.trim().is_empty()
                && !title.contains("://")
                && !row["url"]
                    .as_str()
                    .is_some_and(|url| !url.is_empty() && title.contains(url))
        })
    })
}

pub(super) fn playback_url(row: &Value, favorite: bool) -> Option<&str> {
    let kind = row["type"].as_str();
    // XMLBrowser's want_url copies the browse URL, not a separate play URL or
    // enclosure. An audio flag on a link does not make that link playable.
    let audio = lms_flag(row.get("isaudio"));
    let untyped_leaf = kind.is_none() && !lms_flag(row.get("hasitems"));
    if !(audio && (untyped_leaf || matches!(kind, Some("audio" | "playlist")))
        || favorite && untyped_leaf && row["isaudio"].is_null())
    {
        return None;
    }
    row["url"].as_str().filter(|url| {
        if favorite {
            playable_favorite_url(url)
        } else {
            safe_url_text(url)
        }
    })
}

pub(super) fn folder_id(row: &Value) -> Option<&str> {
    // XMLBrowser opens `audio` as leaf metadata even if it reports `hasitems`.
    if !lms_flag(row.get("hasitems"))
        || matches!(
            row["type"].as_str(),
            Some("audio" | "search" | "text" | "textarea")
        )
    {
        return None;
    }
    row["id"].as_str().filter(|id| {
        let Some((session, indices)) = id.split_once('.') else {
            return false;
        };
        session.len() == 8
            && session.bytes().all(|b| b.is_ascii_hexdigit())
            && indices.len() <= 80
            && indices
                .split('.')
                .all(|i| !i.is_empty() && i.bytes().all(|b| b.is_ascii_digit()))
    })
}

fn favorite_image_key(row: &Value) -> Option<std::borrow::Cow<'_, str>> {
    use std::borrow::Cow;
    ["icon", "image"].into_iter().find_map(|key| {
        let image = row[key].as_str()?;
        if stream_url(image) {
            return Some(Cow::Borrowed(image));
        }
        let path = image.strip_prefix('/').unwrap_or(image);
        if !safe_url_text(path)
            || path.contains(['\\', '?', '#'])
            || path
                .split('/')
                .any(|part| part.is_empty() || matches!(part, "." | ".."))
        {
            return None;
        }
        if image.starts_with('/') || path.starts_with("html/") || path.starts_with("plugins/") {
            return if image.starts_with('/') {
                Some(Cow::Borrowed(image))
            } else {
                Some(Cow::Owned(format!("/{path}")))
            };
        }
        None
    })
}

fn count_value(value: &Value) -> Option<usize> {
    value
        .as_u64()
        .and_then(|n| n.try_into().ok())
        .or_else(|| value.as_str()?.parse().ok())
}

pub(super) struct NativePage {
    raw: Value,
    rows_key: &'static str,
    count: usize,
    next_offset: Option<usize>,
}

impl NativePage {
    fn new(raw: Value, rows_key: &'static str, offset: usize, limit: usize) -> Result<Self> {
        if raw
            .get("networkerror")
            .is_some_and(|error| !error.is_null())
        {
            bail!("LMS could not retrieve the requested folder feed");
        }
        let count = count_value(&raw["count"]).context("LMS did not return a collection count")?;
        match raw.get(rows_key) {
            // XMLBrowser can omit the loop even before the end if every row
            // in the slice is marked `ignore`. Its count still drives paging.
            None => (),
            Some(Value::Array(rows)) if rows.len() <= limit => (),
            _ => bail!("LMS did not return the requested collection page"),
        }
        // Offsets are in the provider's space, not the number of clickable
        // rows after filtering labels, links without handles, or search-only menus.
        let next_offset = offset.checked_add(limit).filter(|next| *next < count);
        Ok(Self {
            raw,
            rows_key,
            count,
            next_offset,
        })
    }

    pub(super) fn complete_rows(&self, offset: usize, limit: usize) -> Result<(&[Value], usize)> {
        let rows = self.rows();
        ensure!(
            rows.len() == self.count.saturating_sub(offset).min(limit),
            "LMS returned an incomplete collection page"
        );
        Ok((rows, self.count))
    }

    fn rows(&self) -> &[Value] {
        self.raw[self.rows_key]
            .as_array()
            .map_or(&[], Vec::as_slice)
    }
}
