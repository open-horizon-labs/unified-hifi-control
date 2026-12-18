use super::{
    favorite_folders::{folder_id, playback_url},
    lms_player_id, LmsAdapter, LmsPlayAction,
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::{HashSet, VecDeque};
use tokio::sync::Semaphore;

const PAGE: usize = 50;
const MAX_SCAN: usize = 200;
const ALBUM_TITLE: &str = "db:album.title=";
const TRACK_TITLE_SEARCH: &str = "db:track.titlesearch=";
// The Favorites plugin shares one global list, even across players. `favorites
// add` itself does not deduplicate, so serialize UHC's check/write/readback.
static FAVORITES_WRITE: Semaphore = Semaphore::const_new(1);

#[derive(Clone, Copy)]
struct Album<'a> {
    id: u64,
    title: &'a str,
    artist: Option<&'a str>,
    url: &'a str,
}

impl<'a> Album<'a> {
    fn read(row: &'a Value) -> Option<Self> {
        Some(Self {
            id: positive(row.get("id"))?,
            title: row["album"].as_str().filter(|s| !s.trim().is_empty())?,
            artist: row["artist"].as_str(),
            url: row["favorites_url"].as_str()?,
        })
    }
}

impl LmsAdapter {
    /// The queue slot, library ID and file come from one player-scoped read.
    /// Never substitute a title search or the artwork track's ID.
    #[cfg(feature = "standalone")]
    pub(super) async fn current_favorite(&self, params: &Value) -> Result<Value> {
        use super::lms_i64;
        let player = lms_player_id(params["zone_id"].as_str().unwrap_or_default(), "zone_id")?;
        let status = self
            .favorite_rpc(
                Some(&player),
                vec![json!("status"), json!("-"), json!(1), json!("tags:aldu")],
                "read the current track",
            )
            .await?;
        let Some([row]) = status["playlist_loop"].as_array().map(Vec::as_slice) else {
            bail!("LMS didn’t report a current track.");
        };
        let index = lms_i64(status.get("playlist_cur_index")).filter(|n| *n >= 0);
        let track = &params["track"];
        ensure!(
            lms_i64(status.get("player_connected")) == Some(1)
                && matches!(status["mode"].as_str(), Some("play" | "pause"))
                && lms_i64(status.get("waitingToPlay")) != Some(1)
                && index.is_some()
                && index == lms_i64(row.get("playlist index"))
                && ["title", "artist", "album"].iter().all(|key| {
                    track[key].as_str() == Some(row[key].as_str().unwrap_or_default())
                })
                && track["duration"]
                    .as_f64()
                    .filter(|d| *d > 0.0)
                    .is_none_or(|duration| {
                        row["duration"]
                            .as_f64()
                            .is_some_and(|seconds| (duration - seconds).abs() < 1.0)
                    }),
            "The track changed. Check what’s playing and try again."
        );
        let url = row["url"]
            .as_str()
            .filter(|url| local_file(url))
            .context("LMS Favorites only supports local tracks.")?;
        let id = positive(row.get("id")).context("LMS didn’t identify the current track.")?;
        let op = if params["enabled"].is_null() {
            "marks"
        } else {
            "set_favorite"
        };
        self.favorites_content(
            op,
            &json!({
                "zone_id":params["zone_id"], "profile_id":"server", "kind":"track",
                "id":id, "title":row["title"], "current_url":url, "enabled":params["enabled"]
            }),
        )
        .await
    }

    pub(super) async fn favorites_content(&self, operation: &str, params: &Value) -> Result<Value> {
        lms_player_id(params["zone_id"].as_str().unwrap_or_default(), "zone_id")?;
        if operation == "favorites_probe" {
            let page = self
                .favorite_xml_page("favorites", None, None, 0, 1)
                .await?;
            page.complete_rows(0, 1)?;
            return Ok(json!({}));
        }
        ensure!(
            params["profile_id"] == "server",
            "LMS Favorites use the shared server profile"
        );
        if operation == "favorite_albums" {
            let offset = params["offset"].as_u64().unwrap_or(0).min(u32::MAX as u64) as usize;
            let limit = params["limit"].as_u64().unwrap_or(25).clamp(1, PAGE as u64) as usize;
            return self.favorite_albums(offset, limit).await;
        }
        let desired = match operation {
            "marks" => None,
            "set_favorite" => Some(
                params["enabled"]
                    .as_bool()
                    .context("expected favorite state")?,
            ),
            _ => bail!("unsupported LMS favorites operation"),
        };
        let id = positive(params.get("id")).context("expected an LMS library item")?;
        let title = params["title"]
            .as_str()
            .context("expected an LMS library title")?;
        let kind = params["kind"].as_str();
        let (url, alias) = match kind {
            Some("track") => {
                let row = self.favorite_track("track_id", &id.to_string()).await?;
                ensure!(
                    song_id(&row) == Some(id)
                        && song_field(&row, "title").and_then(Value::as_str) == Some(title),
                    "The LMS track changed or no longer exists; refresh the selection"
                );
                let url = song_url(&row)
                    .filter(|url| local_file(url))
                    .context("LMS can only verify Favorites for tracks in its local library")?;
                ensure!(
                    params["current_url"]
                        .as_str()
                        .is_none_or(|current| current == url),
                    "The LMS library changed. Check what’s playing and try again."
                );
                let alias = simple_title_search(title)
                    .then(|| format!("{TRACK_TITLE_SEARCH}{}", title.to_ascii_uppercase()));
                (url.to_owned(), alias)
            }
            Some("album") => {
                let raw = self
                    .favorite_album_query("album_id", &id.to_string(), 1)
                    .await?;
                let (rows, _) = complete_rows(&raw, "albums_loop", 0, 1)?;
                let row = rows.first().and_then(Album::read)
                    .filter(|row| row.id == id && row.title == title && album_title(row.url).is_some())
                    .context("The LMS album changed, no longer exists, or has no verifiable local Favorites identity")?;
                let verified = self
                    .resolve_favorite_album(row.url)
                    .await?
                    .filter(|album| album.id == id)
                    .context(
                        "LMS cannot distinguish this album from another edition in Favorites",
                    )?;
                (row.url.to_owned(), verified.alias)
            }
            _ => bail!("LMS Favorites require a local album or track"),
        };
        let _write = match desired {
            Some(_) => Some(FAVORITES_WRITE.acquire().await?),
            None => None,
        };
        let canonical = self.favorite_exists(&url).await?;
        let legacy = match &alias {
            Some(alias) if self.favorite_exists(alias).await? => {
                if kind == Some("track") {
                    let resolved = self.favorite_track("url", alias).await?;
                    ensure!(
                        song_id(&resolved) == Some(id) && song_url(&resolved) == Some(url.as_str()),
                        "LMS cannot unambiguously associate the legacy favorite with this track"
                    );
                    self.verify_legacy_track_title(&alias[TRACK_TITLE_SEARCH.len()..], id)
                        .await?;
                }
                true
            }
            _ => false,
        };
        let present = canonical || legacy;
        let (status, favorite) = match desired {
            None => ("observed", present),
            Some(true) if !present => {
                self.favorite_rpc(
                    None,
                    vec![
                        json!("favorites"),
                        json!("add"),
                        json!(format!("url:{url}")),
                        json!(format!("title:{title}")),
                    ],
                    "add the favorite",
                )
                .await?;
                ensure!(
                    self.favorite_exists(&url).await?,
                    "LMS did not confirm the requested favorite state"
                );
                ("confirmed", true)
            }
            Some(false) if present => {
                // Deleting by URL lets LMS resolve the current position inside the
                // same command, even if another client moved the favorite.
                for target in canonical
                    .then_some(url.as_str())
                    .into_iter()
                    .chain(alias.as_deref().filter(|_| legacy))
                {
                    self.favorite_rpc(
                        None,
                        vec![
                            json!("favorites"),
                            json!("delete"),
                            json!(format!("url:{target}")),
                        ],
                        "remove the favorite",
                    )
                    .await?;
                }
                ensure!(
                    !self.favorite_exists(&url).await?,
                    "LMS did not confirm the requested favorite state"
                );
                if let Some(alias) = &alias {
                    ensure!(
                        !self.favorite_exists(alias).await?,
                        "LMS did not confirm the requested favorite state"
                    );
                }
                ("confirmed", false)
            }
            Some(want) => ("confirmed", want),
        };
        Ok(json!({"status":status,"profile_id":"server","favorite":favorite,"banned":false}))
    }

    async fn favorite_rpc(
        &self,
        player: Option<&str>,
        command: Vec<Value>,
        purpose: &str,
    ) -> Result<Value> {
        // The generic RPC error includes the CLI arguments and response. Neither
        // belongs in an external Favorites error (URLs can contain credentials).
        self.rpc.execute(player, command).await.map_err(|_| anyhow::anyhow!("LMS could not {purpose}; server or Favorites plugin unavailable, or the request was rejected"))
    }

    async fn favorite_exists(&self, url: &str) -> Result<bool> {
        let result = self
            .favorite_rpc(
                None,
                vec![json!("favorites"), json!("exists"), json!(url)],
                "check the favorite",
            )
            .await?;
        match count_value(result.get("exists")) {
            Some(0) => Ok(false),
            Some(1) => Ok(true),
            _ => bail!("LMS did not report the favorite's state"),
        }
    }

    async fn favorite_track(&self, filter: &str, value: &str) -> Result<Value> {
        // songinfo_loop is a list of individual fields, not a list of tracks.
        self.favorite_rpc(
            None,
            vec![
                json!("songinfo"),
                json!(0),
                json!(8),
                json!(format!("{filter}:{value}")),
                json!("tags:u"),
            ],
            "verify the local track",
        )
        .await
    }

    async fn favorite_album_query(&self, filter: &str, value: &str, limit: usize) -> Result<Value> {
        self.favorite_rpc(
            None,
            vec![
                json!("albums"),
                json!(0),
                json!(limit),
                json!(format!("{filter}:{value}")),
                json!("tags:la"),
                json!("library_id:-1"),
            ],
            "verify the local album",
        )
        .await
    }

    async fn resolve_favorite_album(&self, url: &str) -> Result<Option<ResolvedAlbum>> {
        let Some((title, title_only)) = album_title(url) else {
            return Ok(None);
        };
        let raw = self.favorite_album_query("search", &title, PAGE).await?;
        let (rows, count) = complete_rows(&raw, "albums_loop", 0, PAGE)?;
        if count > PAGE {
            return Ok(None);
        }
        let mut same_title = rows
            .iter()
            .filter_map(Album::read)
            .filter(|row| row.title == title);
        let first = same_title.next();
        let unique_title = first.filter(|_| same_title.next().is_none());
        let album = if title_only {
            // Only resolve a legacy title-only key when we can verify its exact
            // spelling and there is just one edition of that title.
            unique_title.filter(|row| row.url.split_once('&').is_some_and(|(key, _)| key == url))
        } else {
            let mut matches = rows
                .iter()
                .filter_map(Album::read)
                .filter(|row| row.url == url);
            let hit = matches.next();
            hit.filter(|_| matches.next().is_none())
        };
        Ok(album.map(|row| ResolvedAlbum {
            id: row.id,
            title: row.title.to_owned(),
            artist: row.artist.map(str::to_owned),
            alias: unique_title
                .filter(|unique| unique.id == row.id)
                .and_then(|row| row.url.split_once('&'))
                .map(|(key, _)| key.to_owned()),
        }))
    }

    async fn favorite_albums(&self, offset: usize, limit: usize) -> Result<Value> {
        // The native page's total refers to verified albums, not to the mixed
        // Favorites feed. Refuse to claim a total if we cannot exhaust the feed
        // inside a bounded scan. Positions are used only to read child folders.
        let mut folders = VecDeque::from([None]);
        let mut scanned = 0;
        let mut ids = HashSet::new();
        let mut urls = HashSet::new();
        let mut total = 0;
        let mut items = Vec::new();
        while let Some(folder) = folders.pop_front() {
            let mut start = 0;
            loop {
                let page = self
                    .favorite_xml_page("favorites", None, folder.as_deref(), start, PAGE)
                    .await?;
                let (rows, count) = page.complete_rows(start, PAGE)?;
                scanned += rows.len();
                ensure!(scanned <= MAX_SCAN && count.saturating_sub(start + rows.len()) <= MAX_SCAN - scanned,
                    "LMS Favorites exceed the bounded album scan; browse Favorites with hifi_collections instead");
                for row in rows {
                    if let Some(folder) = folder_id(row) {
                        folders.push_back(Some(folder.to_owned()));
                    }
                    if let Some(url) = playback_url(row, true) {
                        if album_title(url).is_none() || !urls.insert(url.to_owned()) {
                            continue;
                        }
                        let Some(album) = self.resolve_favorite_album(url).await? else {
                            continue;
                        };
                        if !ids.insert(album.id) {
                            continue;
                        }
                        if total >= offset && items.len() < limit {
                            items.push(
                                json!({"id":album.id,"title":album.title,"artist":album.artist}),
                            );
                        }
                        total += 1;
                    }
                }
                start += rows.len();
                if start >= count {
                    break;
                }
            }
        }
        Ok(json!({"items":items,"offset":offset,"total":total}))
    }

    pub(super) async fn play_collection_favorite(
        &self,
        url: &str,
        player: &str,
        action: LmsPlayAction,
    ) -> Result<()> {
        ensure!(
            !player.is_empty() && playable_favorite_url(url),
            "LMS favorite cannot be played safely"
        );
        ensure!(
            self.favorite_exists(url).await?,
            "LMS favorite no longer exists; browse Favorites again"
        );
        let target = if album_title(url).is_some() {
            let album = self
                .resolve_favorite_album(url)
                .await?
                .context("LMS cannot verify this favorite album")?;
            let raw = self
                .favorite_rpc(
                    None,
                    vec![
                        json!("titles"),
                        json!(0),
                        json!(1),
                        json!(format!("album_id:{}", album.id)),
                        json!("library_id:-1"),
                    ],
                    "verify the favorite album has tracks",
                )
                .await?;
            let (rows, _) = complete_rows(&raw, "titles_loop", 0, 1)?;
            ensure!(
                rows.first()
                    .and_then(|row| positive(row.get("id")))
                    .is_some(),
                "The LMS favorite album has no playable tracks"
            );
            FavoritePlayback::Album(album.id)
        } else if local_file(url) || track_db_url(url) {
            let track = self.favorite_track("url", url).await?;
            let id =
                song_id(&track).context("The favorite track is no longer in the LMS library")?;
            let resolved = song_url(&track)
                .filter(|url| local_file(url))
                .context("LMS cannot verify this favorite track")?;
            if let Some(title) = url.strip_prefix(TRACK_TITLE_SEARCH) {
                self.verify_legacy_track_title(title, id).await?;
            } else if let Some(expected) = url.strip_prefix("db:track.id=") {
                ensure!(
                    expected.parse::<u64>().ok() == Some(id),
                    "LMS returned the wrong favorite track"
                );
            } else {
                ensure!(url == resolved, "LMS returned the wrong favorite track");
            }
            FavoritePlayback::Track(id)
        } else {
            FavoritePlayback::Stream(url)
        };
        let (before, position, previous_cursor) = match action {
            LmsPlayAction::Play => (0, None, None),
            action => {
                let raw = self
                    .favorite_rpc(
                        Some(player),
                        vec![json!("status"), json!(0), json!(0)],
                        "read the queue before adding a favorite",
                    )
                    .await?;
                let tracks = count_value(raw.get("playlist_tracks"))
                    .context("LMS did not report the queue size")?;
                let cursor = if action == LmsPlayAction::Insert && tracks > 0 {
                    Some(
                        count_value(raw.get("playlist_cur_index"))
                            .filter(|index| *index < tracks)
                            .context("LMS did not report the current queue position")?,
                    )
                } else {
                    None
                };
                (
                    tracks,
                    Some(cursor.map_or(tracks, |index| index + 1)),
                    cursor,
                )
            }
        };
        let command = match target {
            FavoritePlayback::Album(id) => vec![
                json!("playlistcontrol"),
                json!(format!("cmd:{}", action.to_lms_cmd())),
                json!(format!("album_id:{id}")),
            ],
            FavoritePlayback::Track(id) => vec![
                json!("playlistcontrol"),
                json!(format!("cmd:{}", action.to_lms_cmd())),
                json!(format!("track_id:{id}")),
            ],
            FavoritePlayback::Stream(url) => vec![
                json!("playlist"),
                json!(match action {
                    LmsPlayAction::Play => "play",
                    LmsPlayAction::Queue => "add",
                    LmsPlayAction::Insert => "insert",
                }),
                json!(url),
            ],
        };
        self.favorite_rpc(Some(player), command, "play or queue the favorite")
            .await?;
        let index = position.map_or_else(|| json!("-"), |index| json!(index));
        let raw = self
            .favorite_rpc(
                Some(player),
                vec![json!("status"), index, json!(1), json!("tags:u")],
                "read back favorite playback",
            )
            .await?;
        ensure!(
            count_value(raw.get("playlist_tracks")).is_some_and(|after| after > before)
                && (position.is_some() || raw["mode"] == "play")
                && previous_cursor.is_none_or(|cursor| {
                    count_value(raw.get("playlist_cur_index")) == Some(cursor)
                }),
            "LMS did not confirm favorite playback"
        );
        let queued = raw["playlist_loop"]
            .get(0)
            .context("LMS did not return the selected queue item")?;
        let matched = match target {
            FavoritePlayback::Stream(url) => queued["url"].as_str() == Some(url),
            FavoritePlayback::Track(id) => positive(queued.get("id")) == Some(id),
            FavoritePlayback::Album(id) => {
                let track = positive(queued.get("id"))
                    .context("LMS did not report the queued album track")?;
                let raw = self
                    .favorite_album_query("track_id", &track.to_string(), 1)
                    .await?;
                let (rows, _) = complete_rows(&raw, "albums_loop", 0, 1)?;
                rows.first().and_then(|row| positive(row.get("id"))) == Some(id)
            }
        };
        ensure!(
            matched,
            "LMS did not confirm the intended favorite in the queue"
        );
        Ok(())
    }

    async fn verify_legacy_track_title(&self, encoded: &str, id: u64) -> Result<()> {
        let title = urlencoding::decode(encoded)
            .ok()
            .filter(|title| simple_title_search(title))
            .context("LMS cannot verify this legacy favorite track by title")?;
        let raw = self
            .favorite_rpc(
                None,
                vec![
                    json!("titles"),
                    json!(0),
                    json!(PAGE),
                    json!(format!("search:{title}")),
                    json!("library_id:-1"),
                ],
                "verify the favorite's unique track title",
            )
            .await?;
        let (rows, total) = complete_rows(&raw, "titles_loop", 0, PAGE)?;
        let mut matching = rows.iter().filter(|row| {
            row["title"]
                .as_str()
                .is_some_and(|t| t.eq_ignore_ascii_case(&title))
        });
        ensure!(
            total <= PAGE
                && matching.next().and_then(|row| positive(row.get("id"))) == Some(id)
                && matching.next().is_none(),
            "LMS cannot verify this legacy favorite track by a unique title"
        );
        Ok(())
    }
}

struct ResolvedAlbum {
    id: u64,
    title: String,
    artist: Option<String>,
    alias: Option<String>,
}

#[derive(Clone, Copy)]
enum FavoritePlayback<'a> {
    Album(u64),
    Track(u64),
    Stream(&'a str),
}

fn count_value(value: Option<&Value>) -> Option<usize> {
    let value = value?;
    value
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .or_else(|| value.as_str()?.parse().ok())
}

fn positive(value: Option<&Value>) -> Option<u64> {
    let value = value?;
    value
        .as_u64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|id| *id > 0 && *id <= i64::MAX as u64)
}

fn complete_rows<'a>(
    raw: &'a Value,
    key: &str,
    offset: usize,
    limit: usize,
) -> Result<(&'a [Value], usize)> {
    let count = count_value(raw.get("count")).context("LMS did not report a collection size")?;
    let rows = match raw.get(key) {
        None => &[][..],
        Some(Value::Array(rows)) => rows.as_slice(),
        _ => bail!("LMS returned an invalid collection page"),
    };
    ensure!(
        rows.len() == count.saturating_sub(offset).min(limit),
        "LMS returned an incomplete collection page"
    );
    Ok((rows, count))
}

fn song_field<'a>(raw: &'a Value, key: &str) -> Option<&'a Value> {
    raw["songinfo_loop"]
        .as_array()?
        .iter()
        .find_map(|row| row.get(key))
}

fn song_id(raw: &Value) -> Option<u64> {
    positive(song_field(raw, "id"))
}
fn song_url(raw: &Value) -> Option<&str> {
    song_field(raw, "url")?.as_str()
}

pub(super) fn safe_url_text(url: &str) -> bool {
    !url.is_empty()
        && url.len() <= 4096
        && !url.chars().any(char::is_control)
        && url.trim() == url
        && !url.split('?').skip(1).any(|param| {
            param
                .get(..9)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("sessionid"))
        })
}

fn album_title(url: &str) -> Option<(std::borrow::Cow<'_, str>, bool)> {
    if !safe_url_text(url) {
        return None;
    }
    let rest = url.strip_prefix(ALBUM_TITLE)?;
    let (title, title_only) = match rest.split_once('&') {
        Some((title, contributor)) => {
            let artist = contributor.strip_prefix("contributor.name=")?;
            db_term(artist)?;
            (title, false)
        }
        None => (rest, true),
    };
    Some((db_term(title)?, title_only))
}

fn db_term(value: &str) -> Option<std::borrow::Cow<'_, str>> {
    if value.contains(['&', '=', '#', '?']) {
        return None;
    }
    urlencoding::decode(value)
        .ok()
        .filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
}

fn simple_title_search(title: &str) -> bool {
    !title.is_empty()
        && title
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b' ')
}

fn track_db_url(url: &str) -> bool {
    safe_url_text(url)
        && (url
            .strip_prefix("db:track.id=")
            .and_then(|id| id.parse::<u64>().ok())
            .is_some_and(|id| id > 0)
            || url
                .strip_prefix(TRACK_TITLE_SEARCH)
                .and_then(db_term)
                .is_some_and(|title| simple_title_search(&title)))
}

fn local_file(url: &str) -> bool {
    safe_url_text(url)
        && url.starts_with("file:///")
        && !url.contains([' ', '\\'])
        && url::Url::parse(url).is_ok_and(|u| u.to_file_path().is_ok())
}

pub(super) fn stream_url(url: &str) -> bool {
    safe_url_text(url)
        && !url.contains([' ', '\\'])
        && (url.starts_with("https://") || url.starts_with("http://"))
        && url::Url::parse(url).is_ok_and(|u| {
            u.host_str().is_some() && u.username().is_empty() && u.password().is_none()
        })
}

pub(super) fn playable_favorite_url(url: &str) -> bool {
    stream_url(url) || local_file(url) || album_title(url).is_some() || track_db_url(url)
}
