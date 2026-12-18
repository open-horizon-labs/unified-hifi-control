//! Saved server playlists. Never use the player queue as a staging area.
use super::{lms_flag, lms_i64, lms_player_id, loop_entity_id, LmsAdapter};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};
use tokio::sync::Semaphore;
use url::Url;

const PAGE: usize = 100;
const CATALOGUE_SCAN: usize = 500;
const MAX_EDITS: usize = 20;
const MAX_PLAYERS: usize = 32;
// The server owns the playlist, regardless of which room requested the edit.
// LMS has no compare-and-write or atomic multi-edit command. Serialize bridge
// writes, then check native state before and after each positional write.
static WRITER: Semaphore = Semaphore::const_new(1);

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
enum Kind {
    Plain,
    External,
    Smart,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Plain => "Plain",
            Self::External => "External",
            Self::Smart => "Smart",
        }
    }
}

#[derive(Deserialize, Serialize)]
struct PlaylistHandle {
    kind: String,
    server: String,
    id: i64,
    identity: String,
    name: String,
}

struct Playlist {
    id: i64,
    name: String,
    identity: String,
    local_path: Option<PathBuf>,
}

impl Playlist {
    fn parse(raw: &Value) -> Result<Self> {
        let id = loop_entity_id(raw, "playlist").context("LMS omitted playlist identity")?;
        let name = text(raw, "playlist")?;
        ensure!(
            name.len() <= 240 && !name.chars().any(char::is_control),
            "LMS playlist name cannot be safely referenced"
        );
        let url = text(raw, "url")?;
        let local_path = local_path(url).filter(|_| matches!(lms_i64(raw.get("remote")), Some(0)));
        Ok(Self {
            id,
            name: name.into(),
            identity: digest(&(id, name, url))?,
            local_path,
        })
    }

    fn kind(&self) -> Kind {
        if self.local_path.is_some() {
            Kind::Plain
        } else {
            Kind::External
        }
    }

    fn summary(&self, server: &str, tracks: Option<usize>, snapshot: Option<&str>) -> Value {
        json!({
            "target": {
                "profile":"server",
                "handle":PlaylistHandle {
                    kind:"lms_saved_playlist".into(), server:server.into(), id:self.id,
                    identity:self.identity.clone(), name:self.name.clone(),
                },
                "revision":snapshot.unwrap_or(&self.identity),
            },
            "id":self.identity,
            "name":self.name,
            "kind":self.kind().name(),
            "type":null,
            "tracks":tracks,
            "albums":null,
            "items":tracks,
            "read_only":(self.kind() == Kind::External).then_some(true),
            "playable":tracks.map(|n| n != 0),
            "folder_id":null,
            "images":[],
        })
    }

    fn check_managed(&self, dir: &std::path::Path) -> Result<()> {
        ensure!(
            self.local_path.as_deref().is_some_and(|path| {
                path.parent() == Some(dir) && path.extension().is_some_and(|ext| ext == "m3u")
            }),
            "only local .m3u playlists in the configured LMS playlist directory can be changed"
        );
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
struct RowHandle<'a> {
    kind: &'a str,
    playlist: &'a str,
    revision: Option<&'a str>,
    offset: usize,
    track: &'a str,
}

struct Track {
    id: i64,
    identity: String,
    title: String,
    artist: Option<String>,
    album: Option<String>,
    local: bool,
}

impl Track {
    fn parse(raw: &Value) -> Result<Self> {
        let id = loop_entity_id(raw, "track").context("LMS omitted playlist track identity")?;
        let title = text(raw, "title")?;
        let url = text(raw, "url")?;
        Ok(Self {
            id,
            identity: digest(&(id, title, url))?,
            title: title.into(),
            artist: raw["artist"].as_str().map(ToOwned::to_owned),
            album: raw["album"].as_str().map(ToOwned::to_owned),
            local: local_path(url).is_some(),
        })
    }
}

struct TrackPage {
    rows: Vec<Track>,
    total: usize,
}

impl TrackPage {
    fn revision(&self) -> Result<String> {
        ensure!(
            self.rows.len() == self.total,
            "incomplete saved playlist snapshot"
        );
        let mut hash = Sha256::new();
        // Each digest has the same width, so concatenation is unambiguous.
        for row in &self.rows {
            hash.update(row.identity.as_bytes());
        }
        Ok(hex::encode(hash.finalize()))
    }
}

impl LmsAdapter {
    pub(super) async fn saved_content(&self, operation: &str, params: &Value) -> Result<Value> {
        lms_player_id(text(params, "zone_id")?, "zone_id")?;
        ensure!(
            params["profile_id"].is_null() || params["profile_id"] == "server",
            "LMS saved playlists use the shared server profile"
        );
        if operation == "saved_writes_available" {
            return Ok(json!({"writes_enabled": self.saved_directory().await.is_ok()}));
        }
        let server = self.saved_server_key().await?;
        let (offset, limit) = page_params(params)?;
        let _permit = if matches!(
            operation,
            "create_playlist" | "move_playlist_items" | "remove_playlist_items" | "delete_playlist"
        ) {
            Some(
                WRITER
                    .acquire()
                    .await
                    .context("saved playlist writer unavailable")?,
            )
        } else {
            None
        };
        let answer = match operation {
            "list_playlists" => {
                let kind = params
                    .get("kind")
                    .filter(|v| !v.is_null())
                    .map(Kind::deserialize)
                    .transpose()?;
                self.saved_list(&server, kind, offset, limit).await?
            }
            "list_playlist_genres" => self.saved_genres(&server, offset, limit).await?,
            "create_playlist" => self.saved_create(&server, text(params, "name")?).await?,
            "get_playlist"
            | "list_playlist_items"
            | "get_playlist_artists"
            | "move_playlist_items"
            | "remove_playlist_items"
            | "delete_playlist" => {
                let target = &params["playlist_ref"];
                let handle = PlaylistHandle::deserialize(&target["handle"])
                    .context("expected an LMS playlist reference")?;
                ensure!(
                    handle.kind == "lms_saved_playlist" && handle.server == server,
                    "playlist reference belongs to another server; refresh the selection"
                );
                let playlist = self.saved_resolve(&handle).await?;
                match operation {
                    "get_playlist" => {
                        let page = self.saved_tracks(&playlist, 0, PAGE).await?;
                        let revision = (page.total <= PAGE).then(|| page.revision()).transpose()?;
                        let mut result =
                            playlist.summary(&server, Some(page.total), revision.as_deref());
                        result["description"] = Value::Null;
                        result
                    }
                    "list_playlist_items" => self.saved_items(&playlist, offset, limit).await?,
                    "get_playlist_artists" => self.saved_artists(&playlist, params).await?,
                    "delete_playlist" => self.saved_delete(&server, &playlist, params).await?,
                    _ => {
                        self.saved_edit(
                            &server,
                            &playlist,
                            params,
                            operation == "move_playlist_items",
                        )
                        .await?
                    }
                }
            }
            _ => bail!("unknown LMS saved playlist operation {operation}"),
        };
        self.check_saved_server(&server).await?;
        Ok(answer)
    }

    async fn saved_server_key(&self) -> Result<String> {
        digest(&self.rpc.base_url().await?)
    }

    async fn check_saved_server(&self, server: &str) -> Result<()> {
        ensure!(
            self.saved_server_key().await? == server,
            "LMS was reconfigured; refresh the selection"
        );
        Ok(())
    }

    async fn saved_directory(&self) -> Result<PathBuf> {
        let raw = self
            .rpc
            .execute(None, vec![json!("pref"), json!("playlistdir"), json!("?")])
            .await
            .map_err(|_| anyhow::anyhow!("could not verify the LMS playlist directory"))?;
        let dir = raw["_p2"]
            .as_str()
            .map(PathBuf::from)
            .filter(|p| p.is_absolute() && p.parent().is_some())
            .context("configure the saved playlist directory in Lyrion before editing")?;
        Ok(dir)
    }

    async fn saved_catalogue(
        &self,
        offset: usize,
        limit: usize,
        name: Option<&str>,
    ) -> Result<(usize, Vec<Playlist>)> {
        let mut args = vec![
            json!("playlists"),
            json!(offset),
            json!(limit),
            json!("tags:ux"),
        ];
        if let Some(name) = name {
            args.push(json!(format!("search:{name}")));
        }
        let raw = self
            .rpc
            .execute(None, args)
            .await
            .map_err(|_| anyhow::anyhow!("LMS saved playlist catalogue query failed"))?;
        ensure!(
            raw.is_object() && !lms_flag(raw.get("rescan")),
            "LMS playlist catalogue unavailable during scan"
        );
        // Unlike genres/tracks, playlistsQuery omits count on an empty window.
        let total = if raw.get("count").is_none() && raw.get("playlists_loop").is_none() {
            0
        } else {
            integer(&raw, "count")?
        };
        let playlists = rows(
            &raw,
            "playlists_loop",
            total.saturating_sub(offset).min(limit),
        )?
        .iter()
        .map(Playlist::parse)
        .collect::<Result<Vec<_>>>()?;
        Ok((total, playlists))
    }

    async fn saved_list(
        &self,
        server: &str,
        kind: Option<Kind>,
        offset: usize,
        limit: usize,
    ) -> Result<Value> {
        let mut playlists = Vec::new();
        let total = if let Some(kind) = kind {
            // LMS's tagged list has no filter by native/external kind. Keep the
            // neutral filtered total exact, or refuse if it cannot be bounded.
            let mut filtered_total = 0;
            if kind == Kind::Smart {
                self.saved_catalogue(0, 1, None).await?;
            } else {
                let mut at = 0;
                let mut expected = None;
                loop {
                    let (total, rows) = self.saved_catalogue(at, PAGE, None).await?;
                    ensure!(
                        total <= CATALOGUE_SCAN,
                        "playlist catalogue exceeds the kind-filter limit; list without kind"
                    );
                    ensure!(
                        *expected.get_or_insert(total) == total,
                        "playlist catalogue changed while paging"
                    );
                    for (i, row) in rows.into_iter().enumerate() {
                        if row.kind() == kind {
                            if filtered_total >= offset && playlists.len() < limit {
                                let mut summary = row.summary(server, None, None);
                                summary["index"] = json!(at + i);
                                playlists.push(summary);
                            }
                            filtered_total += 1;
                        }
                    }
                    at += PAGE;
                    if at >= total {
                        break;
                    }
                }
            }
            filtered_total
        } else {
            let (mut total, rows) = self.saved_catalogue(offset, limit, None).await?;
            if total == 0 && offset != 0 {
                total = self.saved_catalogue(0, 1, None).await?.0;
                ensure!(total <= offset, "playlist catalogue changed while paging");
            }
            for (i, row) in rows.into_iter().enumerate() {
                let mut summary = row.summary(server, None, None);
                summary["index"] = json!(offset + i);
                playlists.push(summary);
            }
            total
        };
        Ok(json!({"total":total,"offset":offset,"playlists":playlists}))
    }

    async fn saved_resolve(&self, handle: &PlaylistHandle) -> Result<Playlist> {
        let (_, candidates) = self.saved_catalogue(0, PAGE, Some(&handle.name)).await?;
        candidates
            .into_iter()
            .find(|p| p.id == handle.id && p.identity == handle.identity)
            .context("saved playlist no longer matches its reference; refresh the selection")
    }

    async fn saved_genres(&self, server: &str, offset: usize, limit: usize) -> Result<Value> {
        let raw = self
            .rpc
            .execute(None, vec![json!("genres"), json!(offset), json!(limit)])
            .await
            .map_err(|_| anyhow::anyhow!("LMS genre query failed"))?;
        let total = integer(&raw, "count")?;
        let entries = rows(&raw, "genres_loop", total.saturating_sub(offset).min(limit))?;
        let items = entries.iter().map(|row| {
            let id = loop_entity_id(row, "genre").context("missing LMS genre identity")?;
            Ok(json!({"name":text(row, "genre")?,"handle":{"kind":"lms_saved_genre","server":server,"id":id},"parent":null}))
        }).collect::<Result<Vec<_>>>()?;
        Ok(json!({"total":total,"offset":offset,"items":items}))
    }

    async fn saved_tracks_raw(&self, id: i64, offset: usize, limit: usize) -> Result<Value> {
        let raw = self
            .rpc
            .execute(
                None,
                vec![
                    json!("playlists"),
                    json!("tracks"),
                    json!(offset),
                    json!(limit),
                    json!(format!("playlist_id:{id}")),
                    json!("tags:alu"),
                ],
            )
            .await
            .map_err(|_| anyhow::anyhow!("LMS saved playlist track query failed"))?;
        ensure!(
            !lms_flag(raw.get("rescan")),
            "LMS playlist rows unavailable during scan"
        );
        Ok(raw)
    }

    async fn saved_tracks(
        &self,
        playlist: &Playlist,
        offset: usize,
        limit: usize,
    ) -> Result<TrackPage> {
        let raw = self.saved_tracks_raw(playlist.id, offset, limit).await?;
        ensure!(
            raw["__playlistTitle"] == playlist.name,
            "saved playlist no longer matches its reference; refresh the selection"
        );
        let total = integer(&raw, "count")?;
        // playlistsTracksQuery may return position 0 when normalize says the
        // requested start is out of range. An out-of-range page is empty.
        let mut tracks = Vec::new();
        if total == 0 {
            rows(&raw, "playlisttracks_loop", 0)?;
        } else if offset < total {
            for (i, row) in rows(&raw, "playlisttracks_loop", (total - offset).min(limit))?
                .iter()
                .enumerate()
            {
                ensure!(
                    integer(row, "playlist index")? == offset + i,
                    "unexpected LMS playlist row position"
                );
                tracks.push(Track::parse(row)?);
            }
        }
        Ok(TrackPage {
            rows: tracks,
            total,
        })
    }

    async fn saved_items(&self, playlist: &Playlist, offset: usize, limit: usize) -> Result<Value> {
        let mut page = self.saved_tracks(playlist, offset, limit).await?;
        let total = page.total;
        let revision = if offset == 0 && page.rows.len() == total {
            Some(page.revision()?)
        } else if total <= PAGE && !page.rows.is_empty() {
            let full = self.saved_tracks(playlist, 0, PAGE).await?;
            ensure!(
                full.total == total
                    && page
                        .rows
                        .iter()
                        .zip(&full.rows[offset..])
                        .all(|(a, b)| a.identity == b.identity),
                "playlist changed while reading; refresh the selection"
            );
            Some(full.revision()?)
        } else {
            None
        };
        let items = page.rows.drain(..).enumerate().map(|(i, row)| {
            let offset = offset + i;
            json!({
                "offset":offset,
                "handle":RowHandle {
                    kind:"lms_saved_row", playlist:&playlist.identity, revision:revision.as_deref(), offset, track:&row.identity,
                },
                "row":{
                    "title":row.title,"artist":row.artist,"album":row.album,"subtitle":row.artist,"image":null,
                    "media_track":row.local.then_some(row.id),
                },
            })
        }).collect::<Vec<_>>();
        Ok(json!({"total":total,"offset":offset,"items":items}))
    }

    async fn saved_artists(&self, playlist: &Playlist, params: &Value) -> Result<Value> {
        let max = params["max_tracks"].as_u64().unwrap_or(PAGE as u64);
        ensure!(
            (1..=CATALOGUE_SCAN as u64).contains(&max),
            "invalid artist sample size"
        );
        let titles = params["titles"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        ensure!(
            titles.len() <= CATALOGUE_SCAN
                && titles
                    .iter()
                    .all(|t| t.as_str().is_some_and(|s| s.len() <= 4096)),
            "invalid artist titles"
        );
        let mut tracks = Vec::new();
        let mut expected = None;
        loop {
            let page = self
                .saved_tracks(
                    playlist,
                    tracks.len(),
                    PAGE.min(max as usize - tracks.len()),
                )
                .await?;
            ensure!(
                *expected.get_or_insert(page.total) == page.total,
                "playlist length changed while sampling artists"
            );
            tracks.extend(page.rows);
            if tracks.len() >= page.total.min(max as usize) {
                let whole = tracks.len() == page.total;
                if titles.is_empty() {
                    let rows: Vec<_> = tracks
                        .into_iter()
                        .map(|t| json!({"title":t.title,"artist":t.artist,"album":t.album}))
                        .collect();
                    return Ok(json!({"total":page.total,"whole":whole,"tracks":rows}));
                }
                let artists = align_artists(titles, &tracks, whole);
                return Ok(json!({"total":page.total,"whole":whole,"artists":artists}));
            }
        }
    }

    async fn saved_write(&self, server: &str, args: Vec<Value>) -> Result<Value> {
        self.check_saved_server(server).await?;
        let raw = self.rpc.execute(None, args).await.map_err(|_| {
            anyhow::anyhow!(
                "LMS did not acknowledge the saved playlist change; refresh before retrying"
            )
        })?;
        ensure!(
            raw.is_object()
                && raw.get("writeError").is_none()
                && raw.get("overwritten_playlist_id").is_none(),
            "LMS rejected the write or reported an existing name; refresh before retrying"
        );
        Ok(raw)
    }

    async fn saved_create(&self, server: &str, name: &str) -> Result<Value> {
        let dir = self.saved_directory().await?;
        ensure!(
            name.len() <= 100
                && name.trim() == name
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b" -_".contains(&b))
                && name.bytes().any(|b| b.is_ascii_alphanumeric()),
            "use a playlist name with letters, numbers, spaces, hyphens or underscores"
        );
        let (count, candidates) = self.saved_catalogue(0, PAGE, Some(name)).await?;
        ensure!(
            count <= PAGE && !candidates.iter().any(|p| p.name.eq_ignore_ascii_case(name)),
            "playlist name already in use or search is ambiguous"
        );
        let ack = self
            .saved_write(
                server,
                vec![
                    json!("playlists"),
                    json!("new"),
                    json!(format!("name:{name}")),
                ],
            )
            .await?;
        let id = lms_i64(ack.get("playlist_id"))
            .filter(|&id| id > 0)
            .context("new playlist identity was not confirmed; refresh before retrying")?;
        let (_, candidates) = self.saved_catalogue(0, PAGE, Some(name)).await?;
        let playlist = candidates
            .into_iter()
            .find(|p| p.id == id && p.name == name && p.check_managed(&dir).is_ok())
            .context("LMS did not list the created playlist; refresh before retrying")?;
        let tracks = self.saved_tracks(&playlist, 0, 1).await?;
        ensure!(
            tracks.total == 0,
            "LMS did not confirm an empty playlist; refresh before retrying"
        );
        Ok(
            json!({"status":"confirmed","playlist":playlist.summary(server,Some(0),Some(&tracks.revision()?))}),
        )
    }

    async fn saved_delete(
        &self,
        server: &str,
        playlist: &Playlist,
        params: &Value,
    ) -> Result<Value> {
        ensure!(
            params["kind"] == "Plain",
            "deletion requires explicit kind=Plain"
        );
        let dir = self.saved_directory().await?;
        playlist.check_managed(&dir)?;
        self.ensure_saved_not_in_use(playlist.id).await?;
        let live = self
            .saved_resolve(&PlaylistHandle::deserialize(
                &params["playlist_ref"]["handle"],
            )?)
            .await?;
        live.check_managed(&dir)?;
        let page = self.saved_tracks(playlist, 0, PAGE).await?;
        ensure!(
            params["playlist_ref"]["revision"] == page.revision()?,
            "playlist contents changed or were not observed; refresh with get before deleting"
        );
        self.saved_write(
            server,
            vec![
                json!("playlists"),
                json!("delete"),
                json!(format!("playlist_id:{}", playlist.id)),
            ],
        )
        .await?;
        let raw = self.saved_tracks_raw(playlist.id, 0, 1).await?;
        let (_, candidates) = self.saved_catalogue(0, PAGE, Some(&playlist.name)).await?;
        ensure!(
            raw.get("__playlistTitle").is_none()
                && integer(&raw, "count")? == 0
                && !candidates.iter().any(|p| p.id == playlist.id),
            "LMS still lists the deleted playlist; refresh before retrying"
        );
        Ok(json!({"status":"confirmed","id":playlist.identity}))
    }

    async fn ensure_saved_not_in_use(&self, id: i64) -> Result<()> {
        let raw = self
            .rpc
            .execute(None, vec![json!("players"), json!(0), json!(MAX_PLAYERS)])
            .await
            .map_err(|_| anyhow::anyhow!("could not inventory LMS players before deletion"))?;
        let total = integer(&raw, "count")?;
        ensure!(
            total <= MAX_PLAYERS,
            "too many LMS players to verify saved playlist is not in use"
        );
        let mut seen = HashSet::new();
        for row in rows(&raw, "players_loop", total)? {
            let player = text(row, "playerid")?;
            ensure!(seen.insert(player), "ambiguous LMS player inventory");
            let status = self
                .rpc
                .execute(Some(player), vec![json!("status"), json!(0), json!(0)])
                .await
                .map_err(|_| {
                    anyhow::anyhow!("could not verify whether a player is using the saved playlist")
                })?;
            integer(&status, "playlist_tracks")?;
            if let Some(loaded) = status.get("playlist_id").filter(|v| !v.is_null()) {
                ensure!(
                    lms_i64(Some(loaded)).context("invalid loaded LMS playlist identity")? != id,
                    "an LMS player has this saved playlist loaded; unload it first"
                );
            }
        }
        Ok(())
    }

    async fn saved_edit(
        &self,
        server: &str,
        playlist: &Playlist,
        params: &Value,
        moving: bool,
    ) -> Result<Value> {
        let count = integer(params, "count")?;
        ensure!(
            (1..=PAGE).contains(&count),
            "positional edits require a playlist of at most {PAGE} rows"
        );
        let entries = params["items"]
            .as_array()
            .context("missing playlist positions")?;
        ensure!(
            (1..=MAX_EDITS).contains(&entries.len()),
            "select 1..={MAX_EDITS} playlist positions per edit"
        );
        let dir = self.saved_directory().await?;
        playlist.check_managed(&dir)?;
        let before = self.saved_tracks(playlist, 0, PAGE).await?;
        ensure!(
            before.total == count,
            "playlist length changed; refresh the selection"
        );
        let revision = before.revision()?;
        let position = |item: &Value| -> Result<usize> {
            let offset = integer(item, "offset")?;
            let handle = RowHandle::deserialize(&item["item_ref"]["handle"])
                .context("expected an LMS playlist row reference")?;
            ensure!(
                handle.kind == "lms_saved_row"
                    && handle.playlist == playlist.identity
                    && handle.offset == offset
                    && handle.revision == Some(revision.as_str())
                    && before
                        .rows
                        .get(offset)
                        .is_some_and(|r| r.identity == handle.track),
                "stale or mismatched playlist position; refresh the selection"
            );
            Ok(offset)
        };
        let mut selected = entries.iter().map(position).collect::<Result<Vec<_>>>()?;
        ensure!(
            selected.windows(2).all(|w| w[0] < w[1]),
            "select positions once in ascending offset order"
        );
        let anchor = if moving {
            let relative = position(&params["relative"])?;
            ensure!(
                selected.binary_search(&relative).is_err(),
                "cannot move relative to a selected row"
            );
            let after = match params["placement"].as_str() {
                Some("before") => false,
                Some("after") => true,
                _ => bail!("placement must be before or after"),
            };
            if after {
                selected.reverse();
            }
            Some((relative, after))
        } else {
            selected.reverse();
            None
        };

        // Model positional changes against this exact snapshot, including
        // duplicate tracks, and only continue after each write is observed.
        let mut order: Vec<_> = (0..count).collect();
        let mut last = None;
        for original in selected {
            let from = order
                .iter()
                .position(|&i| i == original)
                .context("invalid position plan")?;
            let mut args = vec![
                json!("playlists"),
                json!("edit"),
                json!(format!("playlist_id:{}", playlist.id)),
                json!(format!("index:{from}")),
            ];
            if let Some((relative, after)) = anchor {
                let relative = order
                    .iter()
                    .position(|&i| i == relative)
                    .context("anchor no longer exists")?;
                let to = relative - usize::from(from < relative) + usize::from(after);
                if from == to {
                    continue;
                }
                order.remove(from);
                order.insert(to, original);
                args.extend([json!("cmd:move"), json!(format!("toindex:{to}"))]);
            } else {
                order.remove(from);
                args.push(json!("cmd:delete"));
            }
            self.saved_write(server, args).await?;
            let observed = self.saved_tracks(playlist, 0, PAGE).await?;
            ensure!(
                observed.total == order.len()
                    && observed
                        .rows
                        .iter()
                        .zip(&order)
                        .all(|(row, &original)| row.identity == before.rows[original].identity),
                "LMS did not confirm the exact saved playlist edit; refresh before retrying"
            );
            last = Some(observed);
        }
        let last = last.context("playlist items are already there")?;
        Ok(
            json!({"status":"confirmed","playlist":playlist.summary(server,Some(last.total),Some(&last.revision()?))}),
        )
    }
}

fn align_artists<'a>(titles: &[Value], tracks: &'a [Track], whole: bool) -> Vec<Option<&'a str>> {
    let normalized = |s: &str| {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    let keys: Vec<_> = tracks.iter().map(|t| normalized(&t.title)).collect();
    let artist_at = |i: usize| tracks[i].artist.as_deref().filter(|s| !s.is_empty());
    let mut unique = HashMap::new();
    if whole {
        for (i, key) in keys.iter().enumerate() {
            if let Some(artist) = artist_at(i) {
                unique
                    .entry(key.as_str())
                    .and_modify(|current| {
                        if *current != Some(artist) {
                            *current = None;
                        }
                    })
                    .or_insert(Some(artist));
            }
        }
    }
    titles
        .iter()
        .enumerate()
        .map(|(index, title)| {
            let key = normalized(title.as_str().unwrap_or_default());
            if key.is_empty() {
                return None;
            }
            keys.get(index)
                .filter(|candidate| *candidate == &key)
                .and_then(|_| artist_at(index))
                .or_else(|| unique.get(key.as_str()).copied().flatten())
        })
        .collect()
}

fn digest(v: &impl Serialize) -> Result<String> {
    Ok(hex::encode(Sha256::digest(serde_json::to_vec(v)?)))
}

fn local_path(raw: &str) -> Option<PathBuf> {
    let url = Url::parse(raw).ok()?;
    if url.scheme() == "file" && url.query().is_none() && url.fragment().is_none() {
        url.to_file_path()
            .ok()
            .filter(|p| p.to_str().is_some_and(|s| !s.chars().any(char::is_control)))
    } else {
        None
    }
}

fn text<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .with_context(|| format!("missing {key}"))
}

fn integer(v: &Value, key: &str) -> Result<usize> {
    lms_i64(v.get(key))
        .and_then(|n| usize::try_from(n).ok())
        .with_context(|| format!("invalid {key}"))
}

fn rows<'a>(raw: &'a Value, key: &str, expected: usize) -> Result<&'a [Value]> {
    let rows = match raw.get(key) {
        None => &[][..],
        Some(v) => v
            .as_array()
            .map(Vec::as_slice)
            .context("invalid LMS result rows")?,
    };
    ensure!(rows.len() == expected, "incomplete LMS result page");
    Ok(rows)
}

fn page_params(params: &Value) -> Result<(usize, usize)> {
    let field = |key, default| {
        if params[key].is_null() {
            Ok(default)
        } else {
            integer(params, key)
        }
    };
    let offset = field("offset", 0)?;
    let limit = field("limit", PAGE)?;
    ensure!(
        (1..=PAGE).contains(&limit) && offset <= i32::MAX as usize - limit,
        "invalid playlist page"
    );
    Ok((offset, limit))
}
