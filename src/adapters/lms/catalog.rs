//! Server-scoped tagged-list reads. Unlike Lyrion's OPML browse positions,
//! these rows carry database IDs usable by the existing typed playback path.
use super::{
    lms_flag, lms_i64, lms_player_id, loop_entity_id, row_image_key, LmsAdapter,
    LmsSearchResultType as Kind,
};
use crate::library_playback::ItemUnavailable;
use anyhow::{anyhow, ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

const PAGE_SIZE: u64 = 50;
const MAX_ROWS: u64 = 250;
const MAX_ARTIST_MATCHES: u64 = 5;
// albums uses j (not titles' J) for artwork_track_id. Keep both the
// server's display album name (l) and the unadorned catalog title (t).
const ALBUM_TAGS: &str = "tags:latSyjqwW";
const APPEARANCE_TAGS: &str = "tags:latSyjqwWR";
const APPEARANCE_ROLES: &str = "role_id:ARTIST,ALBUMARTIST,TRACKARTIST,BAND,CONDUCTOR,COMPOSER";
const TRACK_TAGS: &str = "tags:aselAdtiymcJoTIQ";
const TRACK_DETAIL_TAGS: &str = "tags:adeit";
const TRACK_TIME_TAGS: &str = "tags:deit";

#[derive(Clone, Copy)]
enum Entity {
    Albums,
    Artists,
    Genres,
    Tracks,
}

impl Entity {
    fn keys(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Albums => ("albums", "albums_loop", "album"),
            Self::Artists => ("artists", "artists_loop", "artist"),
            Self::Genres => ("genres", "genres_loop", "genre"),
            Self::Tracks => ("titles", "titles_loop", "track"),
        }
    }
}

struct Page {
    total: u64,
    rows: Vec<Value>,
}

impl Page {
    fn output(self, offset: u64, project: fn(&Value) -> Result<Value>) -> Result<Value> {
        let items = self.rows.iter().map(project).collect::<Result<Vec<_>>>()?;
        Ok(json!({"offset":offset,"total":self.total,"items":items}))
    }
}

impl LmsAdapter {
    pub(super) async fn catalog_content(&self, operation: &str, params: &Value) -> Result<Value> {
        lms_player_id(params["zone_id"].as_str().unwrap_or_default(), "zone_id")?;
        let offset = params["offset"].as_u64().unwrap_or(0);
        let limit = params["limit"].as_u64().unwrap_or(25).clamp(1, PAGE_SIZE);
        match operation {
            "library_albums" => {
                let terms = search(params["terms"].as_str());
                let mut options = vec![ALBUM_TAGS];
                options.extend(terms.as_deref());
                self.catalog_page(Entity::Albums, offset, limit, &options)
                    .await?
                    .output(offset, album)
            }
            "library_tracks" => self.catalog_library_tracks(params, offset, limit).await,
            "library_genres" => self
                .catalog_page(Entity::Genres, offset, limit, &[])
                .await?
                .output(offset, genre),
            "find_album" => {
                self.catalog_find_album(required(params, "title")?, params["artist"].as_str())
                    .await
            }
            "library_status" | "album_details" | "album_tracks" | "album_track_times" => {
                let id = target_id(params)?;
                let row = self
                    .catalog_lookup(Entity::Albums, id, required(params, "target_title")?)
                    .await?;
                if operation == "library_status" {
                    // This is server-wide library membership, not listener state.
                    return Ok(json!({"status":"observed","profile_id":null,"album_id":id,
                        "in_library":row.is_some(),"sent":false}));
                }
                let row = row.ok_or_else(stale_ref)?;
                self.catalog_album_tracks(operation, id, &row).await
            }
            "artist_details" | "artist_appearances" => {
                let id = target_id(params)?;
                let row = self
                    .catalog_lookup(Entity::Artists, id, required(params, "target_title")?)
                    .await?
                    .ok_or_else(stale_ref)?;
                if operation == "artist_details" {
                    return artist(&row);
                }
                let filter = format!("artist_id:{id}");
                let (rows, truncated) = self
                    .catalog_window(
                        Entity::Albums,
                        &[APPEARANCE_TAGS, &filter, APPEARANCE_ROLES],
                        MAX_ROWS,
                        true,
                    )
                    .await?;
                let items = rows.iter().map(appearance).collect::<Result<Vec<_>>>()?;
                Ok(json!({"items":items,"truncated":truncated}))
            }
            _ => Err(anyhow!("Unknown Lyrion catalog operation")),
        }
    }

    async fn catalog_page(
        &self,
        entity: Entity,
        offset: u64,
        limit: u64,
        options: &[&str],
    ) -> Result<Page> {
        let (verb, key, _) = entity.keys();
        let mut cmd = vec![json!(verb), json!(offset), json!(limit)];
        cmd.extend(options.iter().map(|&v| Value::from(v)));
        let mut raw = self
            .rpc
            .execute(None, cmd)
            .await
            .with_context(|| format!("Lyrion {verb} request failed"))?;
        ensure!(
            !lms_flag(raw.get("rescan")),
            "Lyrion is scanning; catalog results may be incomplete"
        );
        let total = lms_i64(raw.get("count"))
            .and_then(|n| u64::try_from(n).ok())
            .context("Lyrion catalog reply is missing a valid result count")?;
        let expected = total.saturating_sub(offset).min(limit);
        let rows = match raw.get_mut(key).map(Value::take) {
            Some(Value::Array(rows)) if rows.len() as u64 == expected => rows,
            None if expected == 0 => Vec::new(),
            _ => {
                return Err(anyhow!(
                    "Lyrion catalog reply has an incomplete or invalid page"
                ))
            }
        };
        Ok(Page { total, rows })
    }

    /// Full-list actions have no paging inputs. Cap their total work rather
    /// than silently returning an incomplete album or an incorrect lookup.
    async fn catalog_window(
        &self,
        entity: Entity,
        options: &[&str],
        cap: u64,
        allow_truncation: bool,
    ) -> Result<(Vec<Value>, bool)> {
        let Page { total, mut rows } = self
            .catalog_page(entity, 0, cap.min(PAGE_SIZE), options)
            .await?;
        ensure!(
            allow_truncation || total <= cap,
            "Lyrion catalog result exceeds the read limit; narrow the lookup or use a paged action"
        );
        let end = total.min(cap);
        while (rows.len() as u64) < end {
            let offset = rows.len() as u64;
            let page = self
                .catalog_page(entity, offset, (end - offset).min(PAGE_SIZE), options)
                .await?;
            ensure!(
                page.total == total,
                "Lyrion catalog changed while reading pages; retry the lookup"
            );
            rows.extend(page.rows);
        }
        Ok((rows, end < total))
    }

    async fn catalog_lookup(&self, entity: Entity, id: i64, title: &str) -> Result<Option<Value>> {
        let (_, _, kind) = entity.keys();
        let filter = format!("{kind}_id:{id}");
        let mut options = vec![filter.as_str()];
        if matches!(entity, Entity::Albums) {
            options.push(ALBUM_TAGS);
        }
        let Page { total, mut rows } = self.catalog_page(entity, 0, 1, &options).await?;
        if total == 0 {
            return Ok(None);
        }
        let row = rows
            .pop()
            .context("Lyrion catalog lookup returned no row")?;
        ensure!(
            total == 1 && row_id(&row, kind)? == id,
            "Lyrion catalog lookup did not honor its ID filter"
        );
        let name = required(&row, kind)?;
        // Search mints an unadorned title, while other consumers may display
        // the server's per-disc caption. Either must still name this row.
        let current = same_text(name, title)
            || (matches!(entity, Entity::Albums)
                && row["title"].as_str().is_some_and(|v| same_text(v, title)));
        Ok(current.then_some(row))
    }

    async fn catalog_find_album(&self, title: &str, artist_name: Option<&str>) -> Result<Value> {
        let filter = format!("search:{title}");
        let (rows, _) = self
            .catalog_window(Entity::Albums, &[ALBUM_TAGS, &filter], MAX_ROWS, false)
            .await?;
        let mut items = Vec::new();
        for row in &rows {
            let display = required(row, "album")?;
            let raw = row["title"].as_str().unwrap_or(display);
            if (same_text(raw, title) || same_text(display, title))
                && artist_name
                    .is_none_or(|name| row["artist"].as_str().is_some_and(|v| same_text(v, name)))
            {
                items.push(json!({"album":album(row)?,"inLibrary":true}));
            }
        }
        let found = !items.is_empty();
        Ok(json!({"verdict":if found {"in-library"} else {"not-found"},
            "selected":found.then_some(0),"items":items}))
    }

    async fn catalog_library_tracks(
        &self,
        params: &Value,
        offset: u64,
        limit: u64,
    ) -> Result<Value> {
        let title = params["title"].as_str();
        // `titles search:` reserves this prefix for a raw expression. A DJ
        // catalog request must only ever carry text, even through internal callers.
        ensure!(
            !title.is_some_and(|s| s.trim_start().starts_with("sql=")),
            "Use a plain track title"
        );
        let title = search(title);
        let album_name = params["album"].as_str();
        let artist_name = params["album_artist"].as_str();
        let mut options = vec![TRACK_TAGS];
        options.extend(title.as_deref());
        let album_filter;
        if album_name.is_some() || artist_name.is_some() {
            let albums = self
                .catalog_track_album_ids(album_name, artist_name)
                .await?;
            if albums.is_empty() {
                return Ok(json!({"offset":offset,"total":0,"items":[]}));
            }
            album_filter = format!(
                "album_id:{}",
                albums
                    .into_iter()
                    .map(|id| id.to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            );
            options.push(&album_filter);
        }
        self.catalog_page(Entity::Tracks, offset, limit, &options)
            .await?
            .output(offset, track)
    }

    /// Resolve text filters to a bounded set of real album IDs first. Applying
    /// them after paging titles would give the client false totals and gaps.
    async fn catalog_track_album_ids(
        &self,
        album_name: Option<&str>,
        artist_name: Option<&str>,
    ) -> Result<BTreeSet<i64>> {
        let mut albums = BTreeSet::new();
        let folded_artist = artist_name.map(str::to_lowercase);
        if let Some(name) = album_name {
            let filter = format!("search:{name}");
            let (rows, _) = self
                .catalog_window(Entity::Albums, &[ALBUM_TAGS, &filter], MAX_ROWS, false)
                .await?;
            for row in rows {
                if folded_artist
                    .as_deref()
                    .is_none_or(|name| album_artist_matches(&row, name))
                {
                    albums.insert(row_id(&row, "album")?);
                }
            }
        } else if let Some((name, folded)) = artist_name.zip(folded_artist.as_deref()) {
            let filter = format!("search:{name}");
            let (artists, _) = self
                .catalog_window(Entity::Artists, &[&filter], MAX_ARTIST_MATCHES, false)
                .await?;
            for row in artists {
                let filter = format!("artist_id:{}", row_id(&row, "artist")?);
                let (rows, _) = self
                    .catalog_window(
                        Entity::Albums,
                        &[ALBUM_TAGS, &filter, "role_id:ALBUMARTIST,ARTIST"],
                        MAX_ROWS,
                        false,
                    )
                    .await?;
                for row in rows {
                    if album_artist_matches(&row, folded) {
                        albums.insert(row_id(&row, "album")?);
                        ensure!(
                            albums.len() as u64 <= MAX_ROWS,
                            "Too many Lyrion album matches; supply an album title"
                        );
                    }
                }
            }
        }
        Ok(albums)
    }

    async fn catalog_album_tracks(
        &self,
        operation: &str,
        id: i64,
        album_row: &Value,
    ) -> Result<Value> {
        let tags = match operation {
            "album_details" => TRACK_DETAIL_TAGS,
            "album_track_times" => TRACK_TIME_TAGS,
            _ => TRACK_TAGS,
        };
        let filter = format!("album_id:{id}");
        let (tracks, _) = self
            .catalog_window(
                Entity::Tracks,
                &[&filter, "sort:tracknum", tags],
                MAX_ROWS,
                false,
            )
            .await?;
        ensure!(
            tracks
                .iter()
                .all(|row| lms_i64(row.get("album_id")) == Some(id)),
            "Lyrion did not limit the track list to the selected album"
        );
        match operation {
            "album_details" => {
                let mut discs = BTreeMap::new();
                let mut rows = Vec::with_capacity(tracks.len());
                for row in &tracks {
                    let (disc, number, title) = track_position(row)?;
                    discs.entry(disc).or_insert_with(|| format!("Disc {disc}"));
                    rows.push(json!({"title":title,"subtitle":row["artist"].as_str(),
                        "disc":disc,"number":number,"hidden":false,"seconds":seconds(row),
                        "_lms_target":target(Kind::Track, row_id(row,"track")?, title)}));
                }
                if discs.len() < 2 {
                    discs.clear();
                }
                let year = positive(album_row, "year").map(|n| n.to_string());
                let mut album = album(album_row)?;
                album["kind"] = "Album".into();
                Ok(json!({"album":album,"dates":{"originalRelease":null,
                    "releaseDate":null,"released":year,"addedMs":null},"discs":discs,"tracks":rows}))
            }
            "album_track_times" => {
                let mut times = Vec::with_capacity(tracks.len());
                for row in &tracks {
                    if let Some(duration) = seconds(row) {
                        let (disc, number, title) = track_position(row)?;
                        times.push(json!({"disc":disc,"number":number,"title":title,"seconds":duration.round() as u64}));
                    }
                }
                ensure!(
                    !times.is_empty(),
                    "Lyrion did not report track durations for this album"
                );
                Ok(Value::Array(times))
            }
            _ => tracks
                .iter()
                .map(track)
                .collect::<Result<Vec<_>>>()
                .map(Value::Array),
        }
    }
}

fn search(query: Option<&str>) -> Option<String> {
    query.map(|text| format!("search:{text}"))
}

fn stale_ref() -> ItemUnavailable {
    ItemUnavailable("This item no longer matches the Lyrion catalog; refresh the selection".into())
}

fn same_text(a: &str, b: &str) -> bool {
    a.trim()
        .chars()
        .flat_map(char::to_lowercase)
        .eq(b.trim().chars().flat_map(char::to_lowercase))
}

fn album_artist_matches(row: &Value, folded: &str) -> bool {
    row["artist"]
        .as_str()
        .is_some_and(|artist| artist.to_lowercase().contains(folded))
}

fn required<'a>(row: &'a Value, key: &str) -> Result<&'a str> {
    row[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .with_context(|| format!("Missing Lyrion catalog {key}"))
}

fn row_id(row: &Value, kind: &str) -> Result<i64> {
    loop_entity_id(row, kind).with_context(|| format!("Missing Lyrion {kind} ID"))
}

fn positive(row: &Value, key: &str) -> Option<i64> {
    lms_i64(row.get(key)).filter(|&n| n > 0)
}

fn target_id(params: &Value) -> Result<i64> {
    positive(params, "target_id").context("Missing resolved Lyrion catalog target")
}

fn target(kind: Kind, id: i64, title: &str) -> Value {
    json!({"kind":kind,"id":id,"title":title})
}

fn person(id: Option<i64>, name: &str, kind: &str) -> Value {
    let mut out = json!({"Name":name,"kind":kind});
    if let Some(id) = id {
        out["_lms_target"] = target(Kind::Artist, id, name);
    }
    out
}

fn album(row: &Value) -> Result<Value> {
    let title = required(row, "album")?;
    let raw = row["title"]
        .as_str()
        .filter(|v| !v.is_empty())
        .unwrap_or(title);
    let mut out = json!({"kind":"AlbumLite","Title":title,
        "_lms_target":target(Kind::Album, row_id(row,"album")?, raw)});
    if let Some(name) = row["artist"].as_str().filter(|n| !n.is_empty()) {
        out["MainPerformers"] = json!([person(positive(row, "artist_id"), name, "PerformerLite")]);
    }
    add_text(row, &mut out, "release_type", "ReleaseType");
    add_number(row, &mut out, "year", "Year");
    add_number(row, &mut out, "disccount", "DiscCount");
    if lms_i64(row.get("compilation")).is_some() {
        out["IsCompilation"] = json!(lms_flag(row.get("compilation")));
    }
    add_image(row, &mut out);
    Ok(out)
}

fn artist(row: &Value) -> Result<Value> {
    Ok(person(
        Some(row_id(row, "artist")?),
        required(row, "artist")?,
        "Performer",
    ))
}

fn genre(row: &Value) -> Result<Value> {
    // Genre is descriptive here: hifi_play_ref has no typed LMS genre target.
    row_id(row, "genre")?;
    Ok(json!({"kind":"GenreLite","Name":required(row,"genre")?}))
}

fn appearance(row: &Value) -> Result<Value> {
    let mut played = false;
    let mut wrote = false;
    if let Some(roles) = row["role_ids"].as_str() {
        for role in roles.split(',') {
            // Built-in role IDs from Slim::Schema::Contributor. Custom role
            // IDs do not by themselves indicate who produced a recording.
            match role.trim() {
                "1" | "3" | "4" | "5" | "6" => played = true,
                "2" => wrote = true,
                _ => {}
            }
        }
    }
    let mut album = album(row)?;
    album["roles"] = json!([("Played", played), ("Wrote", wrote)]
        .into_iter()
        .filter_map(|(n, p)| p.then_some(n))
        .collect::<Vec<_>>());
    Ok(album)
}

fn track_position(row: &Value) -> Result<(i64, i64, &str)> {
    Ok((
        positive(row, "disc").unwrap_or(1),
        positive(row, "tracknum").unwrap_or(0),
        required(row, "title")?,
    ))
}

fn seconds(row: &Value) -> Option<f64> {
    let duration = &row["duration"];
    duration
        .as_f64()
        .or_else(|| duration.as_str()?.parse().ok())
        .filter(|&n| n > 0.0 && n.is_finite())
}

fn track(row: &Value) -> Result<Value> {
    let (disc, number, title) = track_position(row)?;
    let mut out = json!({"kind":"TrackLite","Title":title,"MediaNumber":disc,"TrackNumber":number,
        "LengthSeconds":seconds(row),"_lms_target":target(Kind::Track,row_id(row,"track")?,title)});
    add_text(row, &mut out, "artist", "Artist");
    add_text(row, &mut out, "albumartist", "AlbumArtist");
    add_text(row, &mut out, "album", "AlbumTitle");
    add_text(row, &mut out, "type", "Format");
    for (raw, field) in [
        ("year", "Year"),
        ("bpm", "Bpm"),
        ("samplerate", "SampleRate"),
        ("samplesize", "BitDepth"),
    ] {
        add_number(row, &mut out, raw, field);
    }
    if lms_i64(row.get("lossless")).is_some() {
        out["IsLossless"] = json!(lms_flag(row.get("lossless")));
    }
    add_image(row, &mut out);
    Ok(out)
}

fn add_text(row: &Value, out: &mut Value, raw: &str, field: &str) {
    if let Some(value) = row[raw].as_str().filter(|v| !v.is_empty()) {
        out[field] = json!(value);
    }
}

fn add_number(row: &Value, out: &mut Value, raw: &str, field: &str) {
    if let Some(value) = positive(row, raw) {
        out[field] = json!(value);
    }
}

fn add_image(row: &Value, out: &mut Value) {
    if let Some(key) = row_image_key(row) {
        // The LMS art path expects a simple cover id (not an artwork URL).
        if !key.is_empty()
            && key.len() <= 128
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            out["_lms_image"] = json!(key);
        }
    }
}
