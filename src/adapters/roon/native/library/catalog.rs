use super::*;
use regex::Regex;
use std::{
    collections::VecDeque,
    sync::LazyLock,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Service {
    Tidal,
    Qobuz,
}

impl Service {
    fn source(self) -> u64 {
        match self {
            Self::Tidal => 128,
            Self::Qobuz => 256,
        }
    }
}

/// Only the result roots are retained. The graph owns all catalog objects;
/// disposing a successful search immediately loses actionable version refs.
#[derive(Default)]
pub(in super::super) struct Searches(VecDeque<(u64, Instant)>);

const TOP: &[&str] = &[
    "TopPerformer",
    "TopComposer",
    "TopAlbum",
    "TopTrack",
    "TopWork",
    "TopLibraryPerformer",
    "TopLibraryComposer",
    "TopLibraryAlbum",
    "TopLibraryTrack",
    "TopLibraryWork",
];
const GROUPS: &[&str] = &[
    "TopSearchResults",
    "Performers",
    "Albums",
    "Composers",
    "Playlists",
    "Tags",
    "Tracks",
    "Works",
];

async fn open(s: &mut Session, profile: &str, terms: &str, count: u8, hidden: bool) -> Result<u64> {
    text(terms)?;
    ensure!((1..=50).contains(&count), "invalid search count");
    let (_, pid) = s.profile(profile)?;
    let library = s.root("Library")?;
    let mut fields = vec![
        ("ProfileId", Writer::new().sooid(&pid).finish()),
        ("Terms", Writer::new().string(terms).finish()),
        ("MaxCount", Writer::new().int(count.into()).finish()),
        ("MaxTopResultCount", Writer::new().int(10).finish()),
    ];
    if hidden {
        fields.push(("IncludeHidden", Writer::new().bool(true).finish()));
    }
    let args = s.inline(Schema::SearchParameters, &fields)?;
    while let Some(&(id, at)) = s.searches.0.front() {
        if s.searches.0.len() < 5 && at.elapsed() < Duration::from_secs(60) {
            break;
        }
        s.searches.0.pop_front();
        if s.graph.get(id).is_some() {
            s.resolve(s.handle(id), &["UnifiedSearchResults"])?;
            s.send(id, Method::SearchDispose, Vec::new()).await?;
        }
    }
    let id = s.object_call(library, Method::UnifiedSearch, args).await?;
    s.resolve(s.handle(id), &["UnifiedSearchResults"])
}

async fn finish(s: &mut Session, id: u64, result: Result<Value>) -> Result<Value> {
    if result.is_ok() {
        s.searches.0.push_back((id, Instant::now()));
    } else {
        s.send(id, Method::SearchDispose, Vec::new()).await?;
    }
    result
}

// Search returns AlbumLiteVersions/TrackLiteVersions, not just the first
// playable copy. Some Cores also send plain AlbumLite in the top results.
async fn copies(s: &mut Session, v: &Value, member: &str) -> Result<Vec<Value>> {
    load(s, v).await?;
    if !field(&s.graph, v, member).is_null() {
        return members(s, v, member).await;
    }
    let ty = oid(v)
        .and_then(|id| s.graph.get(id))
        .map(|o| o.kind.as_str())
        .or_else(|| v["$type"].as_str());
    if v.is_null() || matches!(ty, Some("AlbumLiteVersions" | "TrackLiteVersions")) {
        return Ok(Vec::new());
    }
    Ok(vec![v.clone()])
}

async fn hit(s: &mut Session, name: &str, v: &Value) -> Result<Value> {
    let member = match name {
        "Albums" | "TopAlbum" | "TopLibraryAlbum" => "Albums",
        "Tracks" | "TopTrack" | "TopLibraryTrack" => "Tracks",
        _ => {
            load(s, v).await?;
            return s.view(v, 2);
        }
    };
    let versions = copies(s, v, member).await?;
    Ok(json!({(member): views(s,&versions,2).await?}))
}

pub(super) async fn search(
    s: &mut Session,
    profile: &str,
    terms: &str,
    count: u8,
    hidden: bool,
) -> Result<Value> {
    let id = open(s, profile, terms, count, hidden).await?;
    let root = reference(id);
    let result = async {
        let mut out = json!({});
        for &name in TOP {
            let v = field(&s.graph, &root, name).clone();
            if !v.is_null() {
                out[name] = hit(s, name, &v).await?;
            }
        }
        for &name in GROUPS {
            let items = members(s, &root, name).await?;
            let mut group = Vec::with_capacity(items.len());
            for v in items {
                group.push(hit(s, name, &v).await?);
            }
            out[name] = Value::Array(group);
        }
        Ok(out)
    }
    .await;
    finish(s, id, result).await
}

static EDITION: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\s*[\[(][^()\[\]]*[)\]]\s*$|\s+[-–—]\s+[^-–—]*\b(?:remaster(?:ed)?|deluxe|edition|expanded|anniversary|bonus|reissue|mono|stereo|version|remix(?:ed)?|legacy)\b[^-–—]*$",
    )
});

fn bare(title: &str) -> &str {
    let mut t = title.trim();
    for _ in 0..6 {
        let Some(m) = EDITION.as_ref().ok().and_then(|re| re.find(t)) else {
            break;
        };
        let next = t[..m.start()].trim();
        if next.is_empty() {
            break;
        }
        t = next;
    }
    t
}

fn norm(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

async fn lookup(
    s: &mut Session,
    id: u64,
    title: &str,
    artist: &str,
    service: Service,
) -> Result<Value> {
    let root = reference(id);
    let mut groups = Vec::new();
    for top in members(s, &root, "TopSearchResults").await? {
        groups.push((field(&s.graph, &top, "Album").clone(), false));
        groups.push((field(&s.graph, &top, "LibraryAlbum").clone(), true));
    }
    groups.push((field(&s.graph, &root, "TopAlbum").clone(), false));
    groups.push((field(&s.graph, &root, "TopLibraryAlbum").clone(), true));
    groups.extend(
        members(s, &root, "Albums")
            .await?
            .into_iter()
            .map(|v| (v, false)),
    );
    let title = norm(bare(title));
    let artist = norm(artist);
    let mut matches: Vec<(Value, bool)> = Vec::new();
    for (group, library) in groups {
        for v in copies(s, &group, "Albums").await? {
            let by = field(&s.graph, &v, "PerformedBy")
                .as_str()
                .unwrap_or_default();
            let name = field(&s.graph, &v, "Title").as_str().unwrap_or_default();
            if norm(bare(name)) != title
                || (!artist.is_empty() && norm(&super::super::plain_credit(by)) != artist)
            {
                continue;
            }
            let library = library
                || field(&s.graph, &v, "ContentSource") == 1
                || field(&s.graph, &v, "IsInLibrary") == true
                || field(&s.graph, &v, "LibraryAlbumId")
                    .as_u64()
                    .is_some_and(|n| n > 0);
            if let Some((_, known)) = matches.iter_mut().find(|(a, _)| a == &v) {
                *known |= library;
            } else {
                matches.push((v, library));
            }
        }
    }
    let mut items = Vec::with_capacity(matches.len());
    let mut chosen = None;
    let mut rank = 5;
    for (i, (v, library)) in matches.iter().enumerate() {
        let source = field(&s.graph, v, "ContentSource").as_u64();
        let usable = field(&s.graph, v, "AlbumId").as_u64().is_some();
        let priority = if *library {
            0
        } else if source == Some(service.source()) {
            if usable {
                1
            } else {
                2
            }
        } else if matches!(source, Some(128 | 256)) && usable {
            3
        } else {
            4
        };
        if priority < rank {
            rank = priority;
            chosen = Some(i);
        }
        items.push(json!({"album":s.view(v,1)?,"inLibrary":library}));
    }
    let verdict = match rank {
        0 => "in-library",
        1 | 3 => "found",
        2 => "no-id",
        4 => "other-source",
        _ => "not-found",
    };
    Ok(json!({"verdict":verdict,"selected":chosen.filter(|_|rank<=1 || rank==3),"items":items}))
}

pub(super) async fn find(
    s: &mut Session,
    profile: &str,
    title: &str,
    artist: &str,
    service: Service,
) -> Result<Value> {
    text(title)?;
    if !artist.is_empty() {
        text(artist)?;
    }
    let full = title.trim();
    let mut query = full;
    loop {
        let terms = format!("{query} {artist}");
        let id = open(s, profile, terms.trim(), 20, false).await?;
        let result = lookup(s, id, title, artist, service).await;
        let shorter = bare(query);
        if query == full
            && shorter != query
            && result.as_ref().is_ok_and(|v| v["verdict"] == "not-found")
        {
            s.send(id, Method::SearchDispose, Vec::new()).await?;
            query = shorter;
        } else {
            return finish(s, id, result).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn edition_suffixes_preserve_real_titles() {
        assert_eq!(bare("Blue (Stereo) [Deluxe Edition]"), "Blue");
        assert_eq!(bare("The Album – 2025 Remaster"), "The Album");
        assert_eq!(
            bare("(What's the Story) Morning Glory?"),
            "(What's the Story) Morning Glory?"
        );
    }
}
