//! Compose indexed Lyrion searches before asking the server for a page.
use super::{
    album, positive, required, row_id, same_text, search, track, CatalogLimitation, Entity,
    LmsAdapter, Page, ALBUM_TAGS, MAX_ROWS, TRACK_TAGS,
};
use crate::music_actions::discovery::LibraryFilters;
use anyhow::{bail, ensure, Result};
use serde_json::{json, Value};
use std::collections::BTreeSet;

impl LmsAdapter {
    pub(super) async fn statistics_available(&self) -> Result<bool> {
        let reply = self
            .rpc
            .execute(
                None,
                vec![json!("pref"), json!("disableStatistics"), json!("?")],
            )
            .await?;
        Ok(reply["_p2"] == false || super::lms_i64(reply.get("_p2")) == Some(0))
    }

    async fn require_statistics(&self) -> Result<()> {
        ensure!(
            self.statistics_available().await?,
            CatalogLimitation(
                "Listening statistics are disabled or unavailable on this Lyrion server".into()
            )
        );
        Ok(())
    }

    /// LMS accepts comma-separated genre IDs. Its genre name search is fuzzy,
    /// so intersect with exact case-insensitive names before using those IDs.
    async fn discovery_genres(&self, names: &[String]) -> Result<Option<String>> {
        let mut ids = BTreeSet::new();
        for name in names {
            let name = name.trim();
            ensure!(!name.starts_with("sql="), "Use a plain genre name");
            let query = format!("search:{name}");
            let (rows, _) = self
                .catalog_window(Entity::Genres, &[&query], MAX_ROWS, false)
                .await?;
            for row in rows {
                if same_text(required(&row, "genre")?, name) {
                    ids.insert(row_id(&row, "genre")?);
                }
            }
        }
        Ok((!ids.is_empty()).then(|| format!("genre_id:{}", id_list(ids))))
    }

    pub(super) async fn catalog_library_albums(
        &self,
        params: &Value,
        offset: u64,
        limit: u64,
    ) -> Result<Value> {
        let filters = LibraryFilters::from_params(params)?;
        let sort = match params["sort"].as_str() {
            None => None,
            Some("title") => Some("sort:album"),
            Some("artist") => Some("sort:artistalbum"),
            Some("year") => Some("sort:yearalbum"),
            Some("added") => Some("sort:new"),
            Some("random") => Some("sort:random"),
            Some("play_count") => Some("sort:playcount"),
            Some("last_played") => Some("sort:recentlyplayed"),
            _ => bail!("Unsupported Lyrion album sort"),
        };
        if matches!(
            params["sort"].as_str(),
            Some("added" | "play_count" | "last_played")
        ) {
            self.require_statistics().await?;
        }
        let terms = search(params["terms"].as_str());
        let mut options = vec![ALBUM_TAGS];
        let genre_filter;
        if let Some(names) = &filters.genres {
            let Some(genre) = self.discovery_genres(names).await? else {
                return Ok(empty(offset));
            };
            genre_filter = genre;
            options.push(&genre_filter);
        }
        let year_range = filters.year_min != filters.year_max;
        let year = filters
            .year_min
            .filter(|_| !year_range)
            .map(|y| format!("year:{y}"));
        options.extend(year.as_deref());
        // albumsQuery supports equality, not a range. Its full-text search
        // also replaces any requested ordering with relevance. In either case
        // resolve a complete candidate set first, never just the requested page.
        let album_filter;
        options.extend(terms.as_deref());
        if year_range || (terms.is_some() && sort.is_some()) {
            let (mut rows, _) = self
                .catalog_window(Entity::Albums, &options, MAX_ROWS, false)
                .await?;
            if year_range {
                rows.retain(|row| {
                    positive(row, "year").is_some_and(|y| {
                        filters.year_min.is_none_or(|min| y >= i64::from(min))
                            && filters.year_max.is_none_or(|max| y <= i64::from(max))
                    })
                });
            }
            if sort.is_none() || rows.len() <= 1 {
                let total = rows.len() as u64;
                let rows = rows
                    .into_iter()
                    .skip(offset.min(total) as usize)
                    .take(limit as usize)
                    .collect();
                return Page { total, rows }.output(offset, album);
            }
            album_filter = format!("album_id:{}", row_ids(&rows, "album")?);
            if terms.is_some() {
                options.pop();
            }
            options.push(&album_filter);
        }
        options.extend(sort);
        self.catalog_page(Entity::Albums, offset, limit, &options)
            .await?
            .output(offset, album)
    }

    pub(super) async fn catalog_library_tracks(
        &self,
        params: &Value,
        offset: u64,
        limit: u64,
    ) -> Result<Value> {
        let title = params["title"].as_str();
        // `titles search:` reserves this prefix. Even internal callers may
        // only supply plain text; no input is copied into a query expression.
        ensure!(
            !title.is_some_and(|s| s.trim_start().starts_with("sql=")),
            "Use a plain track title"
        );
        let filters = LibraryFilters::from_params(params)?;
        let order = params["sort"].as_str();
        let sort = track_order(order)?;
        let mut predicates = track_predicates(&filters)?;
        let needs_stats = query_needs_stats(&filters, order);
        if needs_stats {
            self.require_statistics().await?;
        }
        let album_name = params["album"].as_str();
        let artist_name = params["album_artist"].as_str();
        let mut options = vec![TRACK_TAGS];
        let album_filter;
        if album_name.is_some() || artist_name.is_some() {
            let albums = self
                .catalog_track_album_ids(album_name, artist_name)
                .await?;
            if albums.is_empty() {
                return Ok(empty(offset));
            }
            album_filter = format!("album_id:{}", id_list(albums));
            options.push(&album_filter);
        }
        let genre_filter;
        if let Some(names) = &filters.genres {
            let Some(genre) = self.discovery_genres(names).await? else {
                return Ok(empty(offset));
            };
            genre_filter = genre;
            options.push(&genre_filter);
        }
        let title = search(title);
        if let Some(text) = title.as_deref() {
            options.push(text);
            if !predicates.is_empty() || sort.is_some() {
                // Search text and generated predicates occupy the same LMS
                // option. Full-text relevance also overrides explicit sorts.
                let (rows, _) = self
                    .catalog_window(Entity::Tracks, &options, MAX_ROWS, false)
                    .await?;
                if rows.is_empty() {
                    return Ok(empty(offset));
                }
                options.pop();
                predicates.push(format!("tracks.id IN ({})", row_ids(&rows, "track")?));
            }
        }
        let query;
        if !predicates.is_empty() {
            query = format!("search:sql={}", predicates.join(" AND "));
            options.push(&query);
        }
        // O enables the tracks_persistent LEFT JOIN used for counts and
        // last-played times. 'a' in TRACK_TAGS enables the contributors join.
        let extra = [
            (needs_stats, 'O'),
            (filters.source.is_some(), 'x'),
            (
                filters.added_within_days.is_some() || order == Some("added"),
                'D',
            ),
        ];
        let tags;
        if extra.iter().any(|&(needed, _)| needed) {
            let mut requested = TRACK_TAGS.to_owned();
            requested.extend(
                extra
                    .into_iter()
                    .filter_map(|(needed, tag)| needed.then_some(tag)),
            );
            tags = requested;
            options[0] = &tags;
        }
        options.extend(sort);
        self.catalog_page(Entity::Tracks, offset, limit, &options)
            .await?
            .output(offset, track)
    }
}

fn empty(offset: u64) -> Value {
    json!({"offset":offset,"total":0,"items":[]})
}

fn id_list(ids: BTreeSet<i64>) -> String {
    ids.into_iter()
        .map(|id| id.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

fn row_ids(rows: &[Value], kind: &str) -> Result<String> {
    rows.iter()
        .map(|row| row_id(row, kind).map(|id| id.to_string()))
        .collect::<Result<Vec<_>>>()
        .map(|ids| ids.join(","))
}

fn query_needs_stats(filters: &LibraryFilters, sort: Option<&str>) -> bool {
    filters.play_count_min.is_some()
        || filters.play_count_max.is_some()
        || filters.played_within_days.is_some()
        || filters.not_played_within_days.is_some()
        || matches!(sort, Some("play_count" | "last_played"))
}

// LMS 9.1 titlesQuery only has named orders for title and track order. Its
// expression form is private to this adapter: only constants and typed numbers
// may reach it. Keep a stable tie-breaker across pages except for random.
fn track_order(sort: Option<&str>) -> Result<Option<&'static str>> {
    Ok(match sort {
        None => None,
        Some("title") => Some("sort:title"),
        Some("artist") => Some("sort:sql=contributors.namesort, tracks.titlesort, tracks.id"),
        Some("year") => Some("sort:sql=tracks.year, tracks.titlesort, tracks.id"),
        Some("added") => Some("sort:sql=tracks.added_time DESC, tracks.id"),
        Some("random") => Some("sort:sql=RANDOM()"),
        Some("play_count") => {
            Some("sort:sql=COALESCE(tracks_persistent.playcount, 0) DESC, tracks.id")
        }
        Some("last_played") => {
            Some("sort:sql=COALESCE(tracks_persistent.lastplayed, 0) DESC, tracks.id")
        }
        _ => bail!("Unsupported Lyrion track sort"),
    })
}

fn track_predicates(f: &LibraryFilters) -> Result<Vec<String>> {
    let mut clauses = Vec::new();
    if let Some(names) = &f.formats {
        let formats = names
            .iter()
            .map(|name| codec(name))
            .collect::<Result<Vec<_>>>()?;
        clauses.push(format!("tracks.content_type IN ({})", formats.join(",")));
    }
    if let Some(source) = &f.source {
        let remote = match source.as_str() {
            "local" => 0,
            "remote" => 1,
            _ => bail!("Unsupported Lyrion source"),
        };
        clauses.push(format!("COALESCE(tracks.remote, 0) = {remote}"));
    }
    if let Some(year) = f.year_min {
        clauses.push(format!("tracks.year >= {year}"));
    }
    if let Some(year) = f.year_max {
        clauses.push(format!("tracks.year BETWEEN 1 AND {year}"));
    }
    if let Some(rate) = f.sample_rate_min {
        clauses.push(format!("tracks.samplerate >= {rate}"));
    }
    if let Some(bits) = f.bit_depth_min {
        clauses.push(format!("tracks.samplesize >= {bits}"));
    }
    if let Some(min) = f.play_count_min {
        clauses.push(format!("COALESCE(tracks_persistent.playcount, 0) >= {min}"));
    }
    if let Some(max) = f.play_count_max {
        clauses.push(format!("COALESCE(tracks_persistent.playcount, 0) <= {max}"));
    }
    // Timestamps are Unix seconds. Zero and absent history mean never played.
    let cutoff = |days: u32| (chrono::Utc::now().timestamp() - i64::from(days) * 86400).max(1);
    if let Some(days) = f.played_within_days {
        clauses.push(format!("tracks_persistent.lastplayed >= {}", cutoff(days)));
    }
    if let Some(days) = f.not_played_within_days {
        clauses.push(format!(
            "COALESCE(tracks_persistent.lastplayed, 0) < {}",
            cutoff(days)
        ));
    }
    if let Some(days) = f.added_within_days {
        clauses.push(format!("tracks.added_time >= {}", cutoff(days)));
    }
    Ok(clauses)
}

// Static literals only. Normalized spellings follow Lyrion's types.conf.
fn codec(name: &str) -> Result<&'static str> {
    Ok(match name.trim().to_ascii_lowercase().as_str() {
        "aif" | "aiff" => "'aif'",
        "alc" | "alac" => "'alc'",
        "ape" => "'ape'",
        "dff" => "'dff'",
        "dsf" => "'dsf'",
        "dsd" => "'dsf','dff'",
        "flc" | "flac" | "fla" => "'flc'",
        "aac" => "'aac'",
        "mp4" | "m4a" | "m4b" => "'mp4'",
        "mp2" | "mp3" => "'mp3'",
        "mpc" => "'mpc'",
        "ogg" | "oga" | "vorbis" => "'ogg'",
        "ogf" => "'ogf'",
        "ops" | "opus" => "'ops'",
        "pcm" | "l16" | "l24" => "'pcm'",
        "sls" => "'sls'",
        "wav" | "wave" => "'wav'",
        "wma" => "'wma'",
        "wmal" => "'wmal'",
        "wmap" => "'wmap'",
        "wv" | "wvp" | "wavpack" => "'wvp'",
        _ => bail!(CatalogLimitation(
            "Unsupported Lyrion audio format; use an indexed audio type such as FLAC, WAV or MP3"
                .into()
        )),
    })
}
