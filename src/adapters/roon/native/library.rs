//! Library and catalog reads. Object identity never crosses connections; service
//! objects, performers, and albums come from the paired session, not caller IDs.
use super::{Graph, Handle, Method, Reader, Schema, Session, Writer};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

mod catalog;
mod details;
mod query;

pub(super) use catalog::Searches;
pub use catalog::Service;
pub use query::{
    AlbumFilter, AlbumOrder, Albums, Direction, Format, History, PerformerRole, Source, Tracks,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Page {
    pub offset: u32,
    pub limit: u32,
}

impl Page {
    fn check(self) -> Result<()> {
        ensure!(
            (1..=500).contains(&self.limit) && self.offset <= i32::MAX as u32 - self.limit,
            "invalid catalog page"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Search {
        profile: String,
        terms: String,
        count: u8,
        include_hidden: bool,
    },
    FindAlbum {
        profile: String,
        title: String,
        artist: String,
        service: Service,
    },
    Tracks {
        profile: String,
        query: Tracks,
        page: Page,
    },
    Albums {
        profile: String,
        query: Albums,
        page: Page,
    },
    Locations,
    AppearsOn {
        profile: String,
        performer: Handle,
    },
    Genres {
        include_hidden: bool,
    },
    Tags {
        profile: String,
    },
    Focus {
        profile: String,
        query: Albums,
    },
    Labels {
        profile: String,
        query: Albums,
        prefix: String,
    },
    Formats {
        profile: String,
        query: Albums,
    },
    AlbumEditInfo {
        albums: Vec<Handle>,
        languages: Vec<String>,
    },
    TrackEditInfo {
        album: Handle,
    },
    Review {
        album: Handle,
    },
    LocalizedEntityText {
        album: Handle,
        language: String,
    },
    Credits {
        album: Handle,
    },
    Performer {
        performer: Handle,
    },
    Versions {
        album: Handle,
    },
    AlbumPage {
        album: Handle,
    },
    AlbumTracks {
        album: Handle,
        include_hidden: bool,
    },
    TrackTimes {
        album: Handle,
        include_hidden: bool,
    },
}

impl Action {
    pub(super) fn is_write(&self) -> bool {
        false
    }

    pub(super) async fn execute(&self, s: &mut Session) -> Result<Value> {
        use Action::*;
        match self {
            Search {
                profile,
                terms,
                count,
                include_hidden,
            } => catalog::search(s, profile, terms, *count, *include_hidden).await,
            FindAlbum {
                profile,
                title,
                artist,
                service,
            } => catalog::find(s, profile, title, artist, *service).await,
            Tracks {
                profile,
                query,
                page,
            } => query::tracks(s, profile, query, *page).await,
            Albums {
                profile,
                query,
                page,
            } => query::albums(s, profile, query, *page).await,
            AppearsOn { profile, performer } => query::appears_on(s, profile, *performer).await,
            Locations => query::locations(s),
            Genres { include_hidden } => query::genres(s, *include_hidden).await,
            Tags { profile } => query::tags(s, profile).await,
            Focus { profile, query } => query::focus(s, profile, query, query::Info::All).await,
            Labels {
                profile,
                query,
                prefix,
            } => query::focus(s, profile, query, query::Info::Labels(prefix)).await,
            Formats { profile, query } => {
                query::focus(
                    s,
                    profile,
                    query,
                    query::Info::Formats(&[
                        "FileFormat",
                        "SampleRate",
                        "BitsPerSample",
                        "ChannelLayout",
                    ]),
                )
                .await
            }
            AlbumEditInfo { albums, languages } => details::album_edits(s, albums, languages).await,
            TrackEditInfo { album } => details::track_edits(s, *album).await,
            Review { album } => details::review(s, *album, "en", true).await,
            LocalizedEntityText { album, language } => {
                details::review(s, *album, language, false).await
            }
            Credits { album } => details::credits(s, *album).await,
            Performer { performer } => details::performer(s, *performer).await,
            Versions { album } => details::versions(s, *album).await,
            AlbumPage { album } => details::album_page(s, *album).await,
            AlbumTracks {
                album,
                include_hidden,
            } => details::tracks(s, *album, *include_hidden, false).await,
            TrackTimes {
                album,
                include_hidden,
            } => details::tracks(s, *album, *include_hidden, true).await,
        }
    }
}

const ALBUM: &[&str] = &["AlbumLite", "Album"];
const PERFORMER: &[&str] = &["PerformerLite", "Performer"];
const OBJECT: u8 = 23;
const STRING: u8 = 20;
const MAX_LIST: usize = 5000;

fn text(value: &str) -> Result<()> {
    ensure!(
        !value.trim().is_empty() && value.len() <= 1024 && !value.contains('\0'),
        "invalid catalog text"
    );
    Ok(())
}

fn language(value: &str) -> Result<()> {
    ensure!(
        value.len() <= 32
            && value
                .split('-')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric())),
        "invalid language"
    );
    Ok(())
}

fn string_list(strings: &[String]) -> Result<Vec<u8>> {
    ensure!(strings.len() <= 100, "too many catalog filters");
    let mut body = Writer::new();
    body.flex(strings.len() as u32);
    for v in strings {
        text(v)?;
        body.string(v);
    }
    Ok(Writer::new().blob(&body.finish()).finish())
}

fn reference(oid: u64) -> Value {
    json!({"$ref":oid})
}
fn oid(v: &Value) -> Option<u64> {
    v.get("$ref")?.as_u64()
}

fn field<'a>(g: &'a Graph, v: &'a Value, name: &str) -> &'a Value {
    if let Some(id) = oid(v) {
        g.get(id).map(|o| o.field(name)).unwrap_or(&Value::Null)
    } else {
        &v[name]
    }
}

async fn load(s: &mut Session, v: &Value) -> Result<()> {
    if let Some(id) = oid(v) {
        s.loaded(id).await?;
    }
    Ok(())
}

fn read_object(g: &Graph, payload: &[u8]) -> Result<Value> {
    let mut r = Reader::new(payload);
    let value = g.read_value(&mut r, OBJECT)?;
    ensure!(r.remaining() == 0, "trailing data after catalog object");
    Ok(value)
}

// A length-prefixed *member* already lost its outer length when the graph
// decoded it. Do not try the ambiguous bare-or-framed callback codec here.
fn packed_list(g: &Graph, hex: &str, ty: u8) -> Result<Vec<Value>> {
    let bytes = hex::decode(hex)?;
    let mut r = Reader::new(&bytes);
    let count = r.int()?;
    if count == -1 && r.remaining() == 0 {
        return Ok(Vec::new());
    }
    ensure!(
        count >= 0 && count as usize <= r.remaining().min(MAX_LIST),
        "invalid catalog list count"
    );
    let values = (0..count)
        .map(|_| g.read_value(&mut r, ty))
        .collect::<Result<Vec<_>>>()?;
    ensure!(r.remaining() == 0, "trailing data after catalog list");
    Ok(values)
}

async fn list(s: &mut Session, value: Value, ty: u8) -> Result<Vec<Value>> {
    let items = match value {
        Value::Null => Vec::new(),
        Value::Array(a) => a,
        Value::String(raw) => packed_list(&s.graph, &raw, ty)?,
        mut v => {
            if let Some(id) = oid(&v) {
                s.wait_for(8000, |g| {
                    let obj = g.get(id).filter(|o| o.loaded)?;
                    let items = obj.field("$items").as_array()?;
                    match obj.field("$count").as_i64() {
                        Some(n) if n < 0 || n as usize != items.len() => None,
                        _ => Some(()),
                    }
                })
                .await?;
                let a = field(&s.graph, &v, "$items")
                    .as_array()
                    .context("catalog list expired")?;
                ensure!(a.len() <= MAX_LIST, "catalog list too large");
                a.clone()
            } else {
                let Value::Array(a) = v
                    .get_mut("$items")
                    .context("expected a catalog list")?
                    .take()
                else {
                    anyhow::bail!("expected catalog items")
                };
                if let Some(count) = v.get("$count") {
                    ensure!(
                        count.as_u64() == Some(a.len() as u64),
                        "incomplete inline list"
                    );
                }
                a
            }
        }
    };
    ensure!(items.len() <= MAX_LIST, "catalog list too large");
    Ok(items)
}

async fn members(s: &mut Session, holder: &Value, name: &str) -> Result<Vec<Value>> {
    let raw = field(&s.graph, holder, name).clone();
    let items = list(s, raw, OBJECT).await?;
    for item in &items {
        load(s, item).await?;
    }
    Ok(items)
}

async fn views(s: &mut Session, values: &[Value], depth: usize) -> Result<Value> {
    ensure!(values.len() <= MAX_LIST, "catalog response too large");
    let mut out = Vec::with_capacity(values.len());
    for value in values {
        load(s, value).await?;
        out.push(s.view(value, depth)?);
    }
    Ok(Value::Array(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_lists_are_not_framed_twice() {
        let g = Graph::default();
        assert_eq!(
            packed_list(&g, "0201410142", STRING).unwrap(),
            [json!("A"), json!("B")]
        );
        assert!(packed_list(&g, "020141", STRING).is_err());
        assert!(packed_list(&g, "01014100", STRING).is_err());
    }
}
