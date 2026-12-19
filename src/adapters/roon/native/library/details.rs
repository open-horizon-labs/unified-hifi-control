use super::*;
use regex::Regex;
use std::{collections::BTreeMap, sync::LazyLock};

fn arg(id: u64) -> Vec<u8> {
    Writer::new().long(id).finish()
}

async fn full_album(s: &mut Session, album: Handle) -> Result<Value> {
    let oid = s.resolve(album, ALBUM)?;
    if s.graph.get(oid).is_some_and(|o| o.kind == "Album") {
        return Ok(reference(oid));
    }
    let id = s
        .object_call(s.root("Library")?, Method::GetAlbum, arg(oid))
        .await?;
    s.resolve(s.handle(id), &["Album"])?;
    Ok(reference(id))
}

pub(super) async fn performer(s: &mut Session, performer: Handle) -> Result<Value> {
    let oid = s.resolve(performer, PERFORMER)?;
    let id = s
        .object_call(s.root("Library")?, Method::GetPerformer, arg(oid))
        .await?;
    s.resolve(s.handle(id), &["Performer"])?;
    let similar = members(s, &reference(id), "SimilarTo").await?;
    let mut out = s.describe(id, 2)?;
    out["SimilarTo"] = views(s, &similar, 1).await?;
    Ok(out)
}

pub(super) async fn versions(s: &mut Session, handle: Handle) -> Result<Value> {
    let own = s.resolve(handle, ALBUM)?;
    let album = full_album(s, handle).await?;
    let groups = field(&s.graph, &album, "AlternateAlbumVersions").clone();
    load(s, &groups).await?;
    let mut items = Vec::new();
    for (name, group) in [
        ("LibraryGroupVersions", "library"),
        ("LibraryOtherVersions", "other"),
        ("StreamingVersions", "streaming"),
    ] {
        for version in members(s, &groups, name).await? {
            let copy = field(&s.graph, &version, "Album").clone();
            let id = oid(&copy).context("missing version album")?;
            s.loaded(id).await?;
            s.resolve(s.handle(id), ALBUM)?;
            let raw = field(&s.graph, &version, "Formats").clone();
            let formats = list(s, raw, STRING).await?;
            ensure!(formats.iter().all(Value::is_string), "invalid album format");
            let places = members(s, &version, "ContentLocations").await?;
            let folder = places.iter().find_map(|p| {
                field(&s.graph, p, "RelativePath")
                    .as_str()?
                    .rsplit(['/', '\\'])
                    .find(|x| !x.is_empty())
            });
            let edition = field(&s.graph, &version, "Version")
                .as_str()
                .filter(|v| !v.is_empty());
            let title = field(&s.graph, &copy, "Title")
                .as_str()
                .filter(|v| field(&s.graph, &album, "Title") != *v);
            let label = edition
                .or(title)
                .or(folder)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Version {}", items.len() + 1));
            items.push(json!({"group":group,"current":id==own || copy==album,"name":label,"version":edition,
                "formats":formats,"tracks":field(&s.graph,&version,"TrackCount"),"album":s.view(&copy,1)?}));
        }
    }
    let complete = field(&s.graph, &album, "IsLoading") != true
        && field(&s.graph, &album, "AlternateVersionsReady") != false;
    Ok(json!({"complete":complete,"items":items}))
}

fn number(v: &Value, default: u64) -> u64 {
    v.as_u64()
        .or_else(|| v["Value"].as_u64())
        .filter(|n| *n > 0)
        .unwrap_or(default)
}

async fn line(s: &mut Session, track: &Value) -> Result<String> {
    let mut names: Vec<String> = Vec::new();
    for credit in members(s, track, "Credits").await? {
        if !matches!(
            field(&s.graph, &credit, "Type").as_u64(),
            Some(1 | 2 | 3 | 5)
        ) {
            continue;
        }
        let who = field(&s.graph, &credit, "Performer").clone();
        load(s, &who).await?;
        if who.is_null()
            || field(&s.graph, &who, "IsVariousArtists") == true
            || field(&s.graph, &who, "IsUnknownComposer") == true
        {
            continue;
        }
        let name = field(&s.graph, &who, "Name")
            .as_str()
            .context("unnamed track performer")?
            .trim();
        if !name.is_empty() && !names.iter().any(|v| v.eq_ignore_ascii_case(name)) {
            names.push(name.to_owned());
        }
    }
    Ok(if names.is_empty() {
        "Various Artists".to_owned()
    } else {
        names.join(", ")
    })
}

fn date(v: &Value) -> Option<String> {
    let n = if let Some(value) = v.as_u64() {
        u32::try_from(value).ok()?
    } else {
        let bytes = hex::decode(v.as_str()?).ok()?;
        let mut reader = Reader::new(&bytes);
        let value = reader.flex().ok()?;
        if reader.remaining() != 0 {
            return None;
        }
        value
    };
    let (year, month, day) = (n >> 16, (n >> 8) & 255, n & 255);
    if !(1000..=2999).contains(&year) || month > 12 || day > 31 || (month == 0 && day != 0) {
        return None;
    }
    Some(if month == 0 {
        year.to_string()
    } else if day == 0 {
        format!("{year}-{month:02}")
    } else {
        format!("{year}-{month:02}-{day:02}")
    })
}

fn dates(g: &Graph, album: &Value) -> Value {
    let original = date(field(g, album, "OriginalReleaseDate"));
    let release = date(field(g, album, "ReleaseDate"));
    let released = match (&original, &release) {
        (Some(o), Some(r)) if r.starts_with(o) => Some(r),
        (Some(o), _) => Some(o),
        _ => release.as_ref(),
    };
    let added = field(g, album, "ImportDate")
        .as_u64()
        .map(|raw| ((raw & 0x3fff_ffff_ffff_ffff) / 10_000) as i64 - 62_135_596_800_000)
        .filter(|ms| (631_152_000_000..4_133_980_800_000).contains(ms));
    json!({"originalRelease":original,"releaseDate":release,"released":released,"addedMs":added})
}

pub(super) async fn album_page(s: &mut Session, handle: Handle) -> Result<Value> {
    let album = full_album(s, handle).await?;
    let tracks = members(s, &album, "Tracks").await?;
    ensure!(!tracks.is_empty(), "album has no tracks");
    let mut discs = BTreeMap::new();
    let mut rows = Vec::with_capacity(tracks.len());
    for track in tracks {
        let id = oid(&track).context("missing album track reference")?;
        s.resolve(s.handle(id), &["Track", "TrackLite"])?;
        let subtitle = line(s, &track).await?;
        let title = field(&s.graph, &track, "Title")
            .as_str()
            .context("missing track title")?;
        let medium = number(field(&s.graph, &track, "MediaNumber"), 1);
        discs
            .entry(medium)
            .or_insert_with(|| format!("Disc {medium}"));
        rows.push(json!({"handle":s.handle(id),"title":title,"subtitle":subtitle,"disc":medium,
            "number":number(field(&s.graph,&track,"TrackNumber"),0),"hidden":field(&s.graph,&track,"IsHidden")==true,
            "seconds":field(&s.graph,&track,"LengthSeconds")}));
    }
    if discs.len() > 1 {
        for d in members(s, &album, "Discs").await? {
            let medium = number(field(&s.graph, &d, "MediaNumber"), 1);
            if let Some(title) = field(&s.graph, &d, "Title")
                .as_str()
                .map(str::trim)
                .filter(|v| !v.is_empty())
            {
                if let Some(label) = discs.get_mut(&medium) {
                    label.push_str(": ");
                    label.push_str(title);
                }
            }
        }
    } else {
        discs.clear();
    }
    let mut detail = s.view(&album, 1)?;
    for name in [
        "MainPerformers",
        "Performers",
        "SeeAlso",
        "GenreObjects",
        "Tags",
    ] {
        if !field(&s.graph, &album, name).is_null() {
            let entries = members(s, &album, name).await?;
            detail[name] = views(s, &entries, 2).await?;
        }
    }
    let mut out = json!({"dates":dates(&s.graph,&album),"discs":discs});
    out["album"] = detail;
    out["tracks"] = Value::Array(rows);
    Ok(out)
}

pub(super) async fn tracks(
    s: &mut Session,
    album: Handle,
    hidden: bool,
    times: bool,
) -> Result<Value> {
    let id = s.resolve(album, ALBUM)?;
    let method = if hidden {
        Method::AlbumTrackLitesIncludingHidden
    } else {
        Method::AlbumTrackLites
    };
    let items = s.list_call(s.root("Library")?, method, arg(id)).await?;
    ensure!(items.len() <= MAX_LIST, "album track list too large");
    if !times {
        return views(s, &items, 2).await;
    }
    ensure!(!items.is_empty(), "no tracks for timing");
    let mut out = Vec::with_capacity(items.len());
    for track in items {
        load(s, &track).await?;
        let Some(seconds) = field(&s.graph, &track, "LengthSeconds")
            .as_f64()
            .filter(|v| *v > 0.0 && v.is_finite())
        else {
            continue;
        };
        out.push(json!({"disc":number(field(&s.graph,&track,"MediaNumber"),1),"number":number(field(&s.graph,&track,"TrackNumber"),0),
            "title":field(&s.graph,&track,"Title").as_str().unwrap_or_default(),"seconds":seconds.round() as u64}));
    }
    sort_tracks(&mut out);
    Ok(Value::Array(out))
}

fn sort_tracks(rows: &mut [Value]) {
    rows.sort_by_key(|v| (v["disc"].as_u64(), v["number"].as_u64()));
}

async fn album_info(
    s: &mut Session,
    albums: &[Handle],
    languages: &[String],
) -> Result<Vec<Value>> {
    ensure!(
        (1..=40).contains(&albums.len()) && languages.len() <= 16,
        "invalid album edit request size"
    );
    for lang in languages {
        language(lang)?;
    }
    let ids = albums
        .iter()
        .map(|h| s.resolve(*h, ALBUM))
        .collect::<Result<Vec<_>>>()?;
    let args = s.inline(
        Schema::AlbumEditInfoParameters,
        &[
            ("Albums", Writer::new().refs(&ids).finish()),
            ("LanguagePreferences", string_list(languages)?),
        ],
    )?;
    let rows = s
        .list_call(s.root("Library")?, Method::AlbumEditInfo, args)
        .await?;
    let mut pending = ids;
    for row in &rows {
        let id = oid(&row["Album"]).context("missing album in edit info")?;
        let index = pending
            .iter()
            .position(|n| *n == id)
            .context("unexpected album in edit info")?;
        pending.swap_remove(index);
    }
    ensure!(pending.is_empty(), "missing album edit info");
    Ok(rows)
}

async fn track_info(s: &mut Session, album: Handle) -> Result<Vec<Value>> {
    let id = s.resolve(album, ALBUM)?;
    let rows = s
        .list_call(s.root("Library")?, Method::TrackEditInfo, arg(id))
        .await?;
    ensure!(
        rows.len() <= MAX_LIST && rows.iter().all(|v| v.is_object() && oid(v).is_none()),
        "invalid track edit info"
    );
    Ok(rows)
}

// List-valued edit layers are opaque length-prefixed members. Decode the
// element type before projection so callers can distinguish missing, false,
// empty and set values without ever handling wire bytes.
async fn edit_rows(s: &mut Session, mut rows: Vec<Value>) -> Result<Value> {
    for row in &mut rows {
        let fields = row.as_object_mut().context("invalid edit row")?;
        for (name, layer) in fields {
            let Some(m) = layer.as_object_mut() else {
                continue;
            };
            let kind = m.get("$type").and_then(Value::as_str).unwrap_or_default();
            let ty = if name == "Labels" || kind.ends_with("<string>") || kind.ends_with("<String>")
            {
                STRING
            } else if kind.ends_with("<int>") {
                0
            } else {
                OBJECT
            };
            for key in [
                "Values",
                "LocalValues",
                "MetadataValues",
                "BaseValues",
                "EditValues",
            ] {
                if let Some(value) = m.get_mut(key) {
                    if value.is_null() {
                        continue;
                    }
                    let entries = list(s, value.take(), ty).await?;
                    for v in &entries {
                        load(s, v).await?;
                        if name == "Credits" {
                            load(s, &v["Performer"]).await?;
                        }
                    }
                    *value = Value::Array(entries);
                }
            }
        }
    }
    views(s, &rows, 3).await
}

pub(super) async fn album_edits(
    s: &mut Session,
    albums: &[Handle],
    languages: &[String],
) -> Result<Value> {
    let rows = album_info(s, albums, languages).await?;
    edit_rows(s, rows).await
}

pub(super) async fn track_edits(s: &mut Session, album: Handle) -> Result<Value> {
    let rows = track_info(s, album).await?;
    edit_rows(s, rows).await
}

async fn credit_list(s: &mut Session, row: &Value, unnamed: &mut usize) -> Result<Value> {
    let holder = &row["Credits"];
    load(s, holder).await?;
    let mut credits = Vec::new();
    for credit in members(s, holder, "Values").await? {
        let who = field(&s.graph, &credit, "Performer").clone();
        load(s, &who).await?;
        let Some(name) = field(&s.graph, &who, "Name")
            .as_str()
            .map(str::trim)
            .filter(|n| !n.is_empty())
        else {
            *unnamed += 1;
            continue;
        };
        credits.push(
            json!({"role":field(&s.graph,&credit,"Role"),"type":field(&s.graph,&credit,"Type"),
            "name":name,"performer":s.view(&who,1)?}),
        );
    }
    Ok(Value::Array(credits))
}

pub(super) async fn credits(s: &mut Session, album: Handle) -> Result<Value> {
    let rows = album_info(s, &[album], &[]).await?;
    let mut unnamed = 0;
    let whole = credit_list(s, &rows[0], &mut unnamed).await?;
    let mut tracks = Vec::new();
    for row in track_info(s, album).await? {
        let credits = credit_list(s, &row, &mut unnamed).await?;
        tracks.push(json!({"disc":number(&row["MediaNumber"],1),"number":number(&row["TrackNumber"],0),"credits":credits}));
    }
    sort_tracks(&mut tracks);
    Ok(json!({"album":whole,"tracks":tracks,"unnamed":unnamed}))
}

fn review_args(external: Option<&[u8]>, id: u64, lang: &str) -> Result<Vec<u8>> {
    let sources = string_list(&[format!("Rovi-albums:{lang}"), format!("Wikipedia:{lang}")])?;
    let mut w = Writer::new();
    if let Some(ext) = external {
        w.sooid(ext);
    } else {
        w.int(-1);
    }
    Ok(w.long(id).string("review").bytes(&sources).finish())
}

fn plain(text: &str) -> String {
    static LINK: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
        Regex::new(
            r"!\[[^\[\]]*\]\((?:[^()\s]|\([^()\s]*\))*\)|\[\[[^|\[\]]*(?:\|([^\]]*))?\]\]|\[([^\[\]]+)\]\((?:[^()\s]|\([^()\s]*\))*\)",
        )
    });
    let unlinked = LINK
        .as_ref()
        .map_or_else(|_| text.into(), |re| re.replace_all(text, "$1$2"));
    let mut out = String::with_capacity(unlinked.len());
    for line in unlinked.lines() {
        let mut line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if let Some(i) = line.rfind('[') {
            if !line[i..].contains(']') {
                line.remove(i);
            }
        }
        if line.is_empty() && (out.is_empty() || out.ends_with("\n\n")) {
            continue;
        }
        out.push_str(&line);
        out.push('\n');
    }
    out.truncate(out.trim_end().len());
    out
}

fn description(g: &Graph, v: &Value, source: Option<&str>) -> Option<Value> {
    let text = plain(field(g, v, "Text").as_str()?);
    let author = field(g, v, "Author")
        .as_str()
        .map(str::trim)
        .filter(|a| !a.is_empty());
    (!text.is_empty()).then(|| json!({"source":source,"author":author,"text":text}))
}

pub(super) async fn review(
    s: &mut Session,
    handle: Handle,
    lang: &str,
    pick: bool,
) -> Result<Value> {
    language(lang)?;
    let album = full_album(s, handle).await?;
    let legacy = field(&s.graph, &album, "Review").clone();
    let ext = field(&s.graph, &album, "ExternalAlbumId")
        .as_str()
        .filter(|x| !x.is_empty())
        .map(hex::decode)
        .transpose()?;
    let id = field(&s.graph, &album, "AlbumId")
        .as_u64()
        .unwrap_or(u64::MAX);
    let mut found = Vec::new();
    if ext.is_some() || (!pick && id != u64::MAX) {
        let args = review_args(ext.as_deref(), id, lang)?;
        let result = s
            .call(s.root("Library")?, Method::LocalizedEntityText, args)
            .await;
        let container = match result {
            Ok(payload) => read_object(&s.graph, &payload)?,
            Err(e)
                if e.chain().any(|cause| {
                    cause.to_string().split_whitespace().last() == Some("NotFound")
                }) =>
            {
                Value::Null
            }
            Err(e) => return Err(e),
        };
        load(s, &container).await?;
        let blobs = members(s, &container, "Blobs").await?;
        for (key, label) in [("Rovi-albums", "TiVo"), ("Wikipedia", "Wikipedia")] {
            for blob in &blobs {
                if field(&s.graph, blob, "Source")
                    .as_str()
                    .is_some_and(|n| n.eq_ignore_ascii_case(key))
                    && field(&s.graph, blob, "Language")
                        .as_str()
                        .is_some_and(|n| n.eq_ignore_ascii_case(lang))
                {
                    if let Some(mut value) = description(&s.graph, blob, Some(label)) {
                        value["language"] = json!(lang);
                        if pick {
                            return Ok(value);
                        }
                        found.push(value);
                    }
                }
            }
        }
    }
    if !pick {
        return Ok(Value::Array(found));
    }
    load(s, &legacy).await?;
    Ok(description(&s.graph, &legacy, None).unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dates_preserve_partial_precision_and_reject_impossible_months() {
        assert_eq!(
            date(&json!((1967 << 16) | (6 << 8))).as_deref(),
            Some("1967-06")
        );
        assert_eq!(date(&json!((1967 << 16) | (13 << 8))), None);
        assert_eq!(date(&json!((1967 << 16) | 1)), None);
    }
    #[test]
    fn localized_review_wire_matches_roon() {
        assert_eq!(
            review_args(Some(&[1, 2, 0xab, 0xcd]), 1234, "en").unwrap(),
            b"\x04\x01\x02\xab\xcd\x89\x52\x06review\x1d\x02\x0eRovi-albums:en\x0cWikipedia:en"
        );
        assert_eq!(
            &review_args(None, u64::MAX, "en").unwrap()[..15],
            &[
                0x8f, 0xff, 0xff, 0xff, 0x7f, 0x81, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
                0x7f
            ]
        );
    }
    #[test]
    fn plain_reviews_keep_the_words_not_the_links() {
        assert_eq!(plain("![Cover](https://example.org/(cover))\n\nRecorded by [[123|Miles Davis]] and [John Coltrane](4567).  \nEnd."),"Recorded by Miles Davis and John Coltrane.\nEnd.");
        assert_eq!(plain("No marks [at all]."), "No marks [at all].");
    }
}
