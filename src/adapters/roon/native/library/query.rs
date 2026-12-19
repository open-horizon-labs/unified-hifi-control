use super::*;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Source {
    Local,
    Tidal,
    Qobuz,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum History {
    PlayedWithin(u32),
    NotPlayedWithin(u32),
    ImportedWithin(u32),
    NotImportedWithin(u32),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tracks {
    pub source: Option<Source>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub title: Option<String>,
    pub history: Option<History>,
    pub play_count: Option<(u32, u32)>,
    pub include_hidden: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AlbumOrder {
    Artist,
    Added,
    Year,
    Title,
    Random(i32),
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Direction {
    Ascending,
    Descending,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PerformerRole {
    Main,
    Performer,
    Production,
    Composer,
}

/// Format values come from the Core's histogram (not a hardcoded codec table).
#[derive(Clone, Debug, PartialEq)]
pub enum Format {
    FileFormats(Vec<u32>),
    SampleRates(Vec<u32>),
    BitsPerSample(Vec<u32>),
    ChannelLayouts(Vec<String>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum AlbumFilter {
    Text(String),
    Locations(Vec<Handle>),
    Performers(PerformerRole, Vec<Handle>),
    Genres { exclude: bool, genres: Vec<Handle> },
    Labels { exclude: bool, labels: Vec<String> },
    Types { exclude: bool, types: Vec<u32> },
    Formats { exclude: bool, formats: Format },
    Years { first: u16, last: u16 },
    History(History),
    Favorite,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Albums {
    pub order: Option<(AlbumOrder, Direction)>,
    pub include_hidden: bool,
    pub filters: Vec<AlbumFilter>,
}

type Fields = Vec<(&'static str, Vec<u8>)>;

fn base(hidden: bool) -> Fields {
    let mut fields = vec![("UiLanguage", Writer::new().string("en").finish())];
    if hidden {
        fields.push(("IncludeHidden", Writer::new().bool(true).finish()));
    }
    fields
}

fn optional(n: u32) -> Result<Vec<u8>> {
    Ok(Writer::new().bool(true).int(n.try_into()?).finish())
}

fn history(value: History) -> Result<(&'static str, Vec<u8>)> {
    let (name, days) = match value {
        History::PlayedWithin(n) => ("RequirePlayedInLastNDays", n),
        History::NotPlayedWithin(n) => ("ExcludePlayedInLastNDays", n),
        History::ImportedWithin(n) => ("RequireImportedInLastNDays", n),
        History::NotImportedWithin(n) => ("ExcludeImportedInLastNDays", n),
    };
    ensure!((1..=36500).contains(&days), "invalid history window");
    Ok((name, optional(days)?))
}

pub(super) async fn tracks(
    s: &mut Session,
    profile: &str,
    query: &Tracks,
    page: Page,
) -> Result<Value> {
    page.check()?;
    let (_, pid) = s.profile(profile)?;
    let library = s.root("Library")?;
    let mut fields = base(query.include_hidden);
    if let Some(src) = query.source {
        let key = match src {
            Source::Local => "RequireIsLocal",
            Source::Tidal => "RequireIsTidal",
            Source::Qobuz => "RequireIsQobuz",
        };
        fields.push((key, Writer::new().bool(true).finish()));
    }
    if let Some(h) = query.history {
        fields.push(history(h)?);
    }
    if let Some((min, max)) = query.play_count {
        ensure!(min <= max, "invalid play count range");
        fields.push(("MinPlayCount", optional(min)?));
        fields.push(("MaxPlayCount", optional(max)?));
    }
    for (key, value) in [
        ("AlbumTitleTextFilter", &query.album),
        ("AlbumPerformedByTextFilter", &query.album_artist),
        ("TrackTitleTextFilter", &query.title),
    ] {
        if let Some(value) = value {
            text(value)?;
            fields.push((key, Writer::new().string(value).finish()));
        }
    }
    let criteria = s.inline(Schema::TrackQueryCriteria, &fields)?;
    s.page(
        library,
        Method::TrackQuery,
        &pid,
        criteria,
        page.offset,
        page.limit,
    )
    .await
}

fn refs(s: &Session, values: &[Handle], kind: &str) -> Result<Vec<u8>> {
    ensure!(
        (1..=100).contains(&values.len()),
        "invalid number of filter objects"
    );
    let ids = values
        .iter()
        .map(|h| s.resolve(*h, &[kind]))
        .collect::<Result<Vec<_>>>()?;
    Ok(Writer::new().refs(&ids).finish())
}

fn numbers(values: &[u32], types: bool) -> Result<Vec<u8>> {
    ensure!(
        (1..=100).contains(&values.len()),
        "invalid number of facet values"
    );
    let mut w = Writer::new();
    w.flex(values.len() as u32);
    for &v in values {
        ensure!(if types { v <= 7 } else { v > 0 }, "invalid facet value");
        w.int(v.try_into()?);
    }
    Ok(Writer::new().blob(&w.finish()).finish())
}

fn facet(formats: &Format, exclude: bool) -> Result<(&'static str, Vec<u8>)> {
    let n = usize::from(exclude);
    Ok(match formats {
        Format::FileFormats(v) => (
            ["RequireFileFormats", "ExcludeFileFormats"][n],
            numbers(v, false)?,
        ),
        Format::BitsPerSample(v) => (
            ["RequireBitsPerSample", "ExcludeBitsPerSample"][n],
            numbers(v, false)?,
        ),
        Format::SampleRates(v) => (
            ["RequireSampleRates", "ExcludeSampleRates"][n],
            numbers(v, false)?,
        ),
        Format::ChannelLayouts(v) => {
            ensure!(!v.is_empty(), "empty channel layout filter");
            (
                ["RequireChannelLayout", "ExcludeChannelLayout"][n],
                string_list(v)?,
            )
        }
    })
}

fn criteria(s: &mut Session, query: &Albums) -> Result<Vec<u8>> {
    ensure!(query.filters.len() <= 32, "too many album filters");
    let mut fields = base(query.include_hidden);
    for filter in &query.filters {
        let f = match filter {
            AlbumFilter::Text(v) => {
                text(v)?;
                ("TextFilter", Writer::new().string(v).finish())
            }
            AlbumFilter::Locations(v) => ("RequireLocations", refs(s, v, "Location")?),
            AlbumFilter::Performers(role, v) => {
                let key = match role {
                    PerformerRole::Main => "RequireMainPerformers",
                    PerformerRole::Performer => "RequirePerformers",
                    PerformerRole::Production => "RequireProduction",
                    PerformerRole::Composer => "RequireComposers",
                };
                (key, refs(s, v, "PerformerLite")?)
            }
            AlbumFilter::Genres { exclude, genres } => {
                if !exclude {
                    fields.push(("GenresMode", Writer::new().int(1).finish()));
                }
                (
                    if *exclude {
                        "ExcludeGenreObjects"
                    } else {
                        "RequireGenreObjects"
                    },
                    refs(s, genres, "GenreLite")?,
                )
            }
            AlbumFilter::Labels { exclude, labels } => {
                ensure!(!labels.is_empty(), "empty label filter");
                if !exclude {
                    fields.push(("LabelsMode", Writer::new().int(1).finish()));
                }
                (
                    if *exclude {
                        "ExcludeLabels"
                    } else {
                        "RequireLabels"
                    },
                    string_list(labels)?,
                )
            }
            AlbumFilter::Types { exclude, types } => (
                if *exclude {
                    "ExcludeTypes"
                } else {
                    "RequireTypes"
                },
                numbers(types, true)?,
            ),
            AlbumFilter::Formats { exclude, formats } => facet(formats, *exclude)?,
            AlbumFilter::Years { first, last } => {
                ensure!(
                    *first > 0 && first <= last && *last <= 9999,
                    "invalid year range"
                );
                let date = |n| Writer::new().blob(&Writer::new().int(n).finish()).finish();
                fields.push(("MinDate", date(i32::from(*first) << 16)));
                ("MaxDate", date((i32::from(*last) << 16) | (12 << 8) | 31))
            }
            AlbumFilter::History(h) => history(*h)?,
            AlbumFilter::Favorite => ("RequireIsFavorite", Writer::new().bool(true).finish()),
        };
        ensure!(
            !fields.iter().any(|(key, _)| *key == f.0),
            "duplicate album filter"
        );
        fields.push(f);
    }
    if let Some((order, dir)) = query.order {
        let n = match order {
            AlbumOrder::Artist => 0,
            AlbumOrder::Added => 1,
            AlbumOrder::Year => 2,
            AlbumOrder::Title => 4,
            AlbumOrder::Random(_) => 7,
        };
        let mut sort = vec![
            ("Ordering", Writer::new().int(n).finish()),
            (
                "Direction",
                Writer::new()
                    .int(if dir == Direction::Ascending { 1 } else { 2 })
                    .finish(),
            ),
        ];
        if let AlbumOrder::Random(seed) = order {
            ensure!(seed > 0, "invalid random seed");
            sort.push(("RandomSeed", Writer::new().int(seed).finish()));
        }
        fields.push(("Ordering", s.inline(Schema::AlbumQueryOrdering, &sort)?));
    }
    s.inline(Schema::AlbumQueryCriteria, &fields)
}

pub(super) async fn albums(
    s: &mut Session,
    profile: &str,
    query: &Albums,
    page: Page,
) -> Result<Value> {
    page.check()?;
    let (_, pid) = s.profile(profile)?;
    let library = s.root("Library")?;
    let criteria = criteria(s, query)?;
    s.page(
        library,
        Method::AlbumQuery,
        &pid,
        criteria,
        page.offset,
        page.limit,
    )
    .await
}

pub(super) async fn appears_on(s: &mut Session, profile: &str, performer: Handle) -> Result<Value> {
    s.resolve(performer, &["PerformerLite"])?;
    let library = s.root("Library")?;
    let size = s
        .graph
        .get(library)
        .and_then(|o| o.field("AlbumCount").as_u64());
    let mut indices = HashMap::new();
    let mut items: Vec<Value> = Vec::new();
    let mut truncated = false;
    for (kind, role) in [
        (PerformerRole::Main, "Played"),
        (PerformerRole::Performer, "Played"),
        (PerformerRole::Production, "Produced"),
        (PerformerRole::Composer, "Wrote"),
    ] {
        let query = Albums {
            filters: vec![AlbumFilter::Performers(kind, vec![performer])],
            ..Default::default()
        };
        let mut offset = 0;
        loop {
            let mut result = albums(s, profile, &query, Page { offset, limit: 100 }).await?;
            let total = result["total"]
                .as_u64()
                .context("missing performer query count")?;
            ensure!(
                total == 0 || !size.is_some_and(|n| n > 0 && total >= n),
                "performer query matched the entire library"
            );
            let rows = result["items"]
                .as_array_mut()
                .context("missing performer query items")?;
            ensure!(!rows.is_empty() || total == 0, "incomplete performer page");
            for row in rows.iter_mut() {
                let handle = row.get("handle").context("missing album handle")?;
                let i = *indices.entry(handle.clone()).or_insert_with(|| {
                    let index = items.len();
                    row["roles"] = json!([]);
                    items.push(row.take());
                    index
                });
                let roles = items[i]["roles"]
                    .as_array_mut()
                    .context("missing album roles")?;
                if !roles.iter().any(|x| x == role) {
                    roles.push(json!(role));
                }
            }
            offset += rows.len() as u32;
            if u64::from(offset) >= total {
                break;
            }
            if offset >= 500 {
                truncated = true;
                break;
            }
        }
    }
    Ok(json!({"items":items,"truncated":truncated}))
}

pub(super) fn locations(s: &Session) -> Result<Value> {
    let mut items = Vec::new();
    for obj in s.graph.of_type("Location").filter(|o| o.loaded) {
        ensure!(items.len() < MAX_LIST, "too many locations");
        let source = match (obj.field("Category").as_u64(), obj.field("Type").as_u64()) {
            (Some(100 | 300), _) => Some("local"),
            (_, Some(406)) => Some("tidal"),
            (_, Some(407)) => Some("qobuz"),
            _ => None,
        };
        items.push(json!({"handle":s.handle(obj.oid),"source":source,"name":obj.fields.get("DisplayName").unwrap_or_else(||obj.field("Name")),
            "category":obj.field("Category"),"type":obj.field("Type"),"online":obj.field("IsOnline"),"files":obj.field("MusicFileCount")}));
    }
    Ok(Value::Array(items))
}

pub(super) async fn genres(s: &mut Session, hidden: bool) -> Result<Value> {
    let library = s.root("Library")?;
    let args = if hidden {
        s.inline(
            Schema::GetGenreParameters,
            &[("IncludeHidden", Writer::new().bool(true).finish())],
        )?
    } else {
        s.inline(Schema::GetGenreParameters, &[])?
    };
    let payload = s.call(library, Method::ToplevelGenres, args).await?;
    let root = read_object(&s.graph, &payload)?;
    load(s, &root).await?;
    s.view(&root, 4)
}

pub(super) async fn tags(s: &mut Session, profile: &str) -> Result<Value> {
    let library = s.root("Library")?;
    let (id, _) = s.profile(profile)?;
    let payload = s
        .call(
            library,
            Method::AllTagLites,
            Writer::new().long(id).finish(),
        )
        .await?;
    let root = read_object(&s.graph, &payload)?;
    let tags = list(s, root, OBJECT).await?;
    views(s, &tags, 1).await
}

pub(super) enum Info<'a> {
    All,
    Labels(&'a str),
    Formats,
}

async fn histogram(s: &mut Session, rows: Vec<Value>, name: &str) -> Result<Value> {
    ensure!(rows.len() <= MAX_LIST, "histogram too large");
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        load(s, &row).await?;
        let value = field(&s.graph, &row, "Value");
        let count = field(&s.graph, &row, "Count");
        let count = if count.is_null() {
            0
        } else {
            count.as_u64().context("invalid histogram count")?
        };
        if name == "Labels" {
            ensure!(value.is_null() || value.is_string(), "invalid label");
        } else {
            if value.is_null() || value == 0 || value == "" {
                continue;
            }
            ensure!(
                if name == "ChannelLayout" {
                    value.is_string()
                } else {
                    value.as_u64().is_some_and(|n| n <= i32::MAX as u64)
                },
                "invalid format histogram"
            );
        }
        out.push(json!({"value":value,"albums":count,"priority":field(&s.graph,&row,"IsPriority")==true}));
    }
    Ok(Value::Array(out))
}

pub(super) async fn focus(
    s: &mut Session,
    profile: &str,
    query: &Albums,
    info: Info<'_>,
) -> Result<Value> {
    if let Info::Labels(prefix) = info {
        if !prefix.is_empty() {
            text(prefix)?;
        }
    }
    let (_, pid) = s.profile(profile)?;
    let library = s.root("Library")?;
    let args = Writer::new()
        .sooid(&pid)
        .bytes(&criteria(s, query)?)
        .finish();
    let payload = s.call(library, Method::AlbumQueryInfo, args).await?;
    let id = oid(&read_object(&s.graph, &payload)?).context("expected album query info")?;
    let root = reference(id);
    s.loaded(id).await?;
    s.resolve(s.handle(id), &["AlbumQueryInfo"])?;
    let result = async {
        let mut out =
            json!({"total":field(&s.graph,&root,"FilteredTotalCount").as_u64().unwrap_or(0)});
        match info {
            Info::All => {
                let mut details = s.describe(id, 3)?;
                if let Some(fields) = details.as_object_mut() {
                    fields.remove("handle");
                }
                out["info"] = details;
            }
            Info::Labels(prefix) => {
                let rows = s
                    .list_call(id, Method::Labels, Writer::new().string(prefix).finish())
                    .await?;
                out["labels"] = histogram(s, rows, "Labels").await?;
            }
            Info::Formats => {
                for name in ["FileFormat", "SampleRate", "BitsPerSample", "ChannelLayout"] {
                    ensure!(
                        !field(&s.graph, &root, name).is_null(),
                        "missing format histogram"
                    );
                    let rows = members(s, &root, name).await?;
                    out[name] = histogram(s, rows, name).await?;
                }
            }
        }
        Ok(out)
    }
    .await;
    s.send(id, Method::AlbumQueryInfoDispose, Vec::new())
        .await?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn windows_are_nullable_and_rates_are_length_prefixed() {
        assert_eq!(history(History::NotPlayedWithin(30)).unwrap().1, [1, 30]);
        assert!(history(History::PlayedWithin(0)).is_err());
        assert_eq!(
            facet(&Format::SampleRates(vec![44100]), false).unwrap().1,
            [4, 1, 0x82, 0xd8, 0x44]
        );
        assert_eq!(numbers(&[0, 7], true).unwrap(), [3, 2, 0, 7]);
        assert!(numbers(&[0], false).is_err());
    }
}
