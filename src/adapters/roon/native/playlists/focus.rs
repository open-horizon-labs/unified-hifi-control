//! The subset of AlbumQueryCriteria that can be read *and* written losslessly.
//! A partial decode is fine for inspection, never for UpdatePlaylist.
use super::*;
use serde::Deserialize;
use serde_json::Map;
use std::hash::Hash;

type Fields = Map<String, Value>;
type Members = Vec<(&'static str, Vec<u8>)>;
const MAX_FILTER: usize = 256;

macro_rules! ordinal {
    ($ty:ident { $($name:ident=$value:literal),+ $(,)? }) => {
        #[derive(Clone,Copy,Debug,PartialEq,Eq,Hash,Serialize,Deserialize)]
        #[repr(i32)]
        pub enum $ty { $($name=$value),+ }
        impl TryFrom<i32> for $ty {
            type Error=anyhow::Error;
            fn try_from(value:i32)->Result<Self> {
                match value { $($value=>Ok(Self::$name),)+ _=>bail!("unsupported {} value {value}",stringify!($ty)) }
            }
        }
    }
}
ordinal!(AlbumType{Album=0,Single=1,Live=2,Compilation=3,Other=4,Ep=6,Soundtrack=7});
ordinal!(FileFormat{Flac=1,Aac=2,Alac=3,Mpeg=4,Wave=5,Ogg=6,Aiff=7,Wma=8,Tidal=12,Dsf=13,Dsdiff=14,Qobuz=15,Kkbox=17});
ordinal!(Sort{Artist=0,Added=1,Year=2,Album=4,Random=7});
ordinal!(Direction{Default=0,Ascending=1,Descending=2});
ordinal!(Match{All=0,Any=1});

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
pub enum Source {
    Local,
    Tidal,
    Qobuz,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Filter<T> {
    pub require: Vec<T>,
    pub exclude: Vec<T>,
}
impl<T> Default for Filter<T> {
    fn default() -> Self {
        Self {
            require: vec![],
            exclude: vec![],
        }
    }
}
impl<T: Eq + Hash> Filter<T> {
    fn check(&self) -> Result<()> {
        let mut seen = HashSet::new();
        ensure!(
            self.require.len() + self.exclude.len() <= MAX_FILTER,
            "too many Focus values"
        );
        ensure!(
            self.require
                .iter()
                .chain(&self.exclude)
                .all(|x| seen.insert(x)),
            "duplicate or conflicting Focus values"
        );
        Ok(())
    }
}

impl Filter<FileFormat> {
    /// Source and format are one OR list in Roon. A conjunction of streaming
    /// sources with specific formats cannot be represented by concatenation.
    pub fn with_sources(mut self, sources: &Filter<Source>) -> Result<Self> {
        sources.check()?;
        let allowed = |s| {
            (sources.require.is_empty() || sources.require.contains(&s))
                && !sources.exclude.contains(&s)
        };
        let local = allowed(Source::Local);
        ensure!(
            local || allowed(Source::Qobuz) || allowed(Source::Tidal),
            "empty source selection"
        );
        ensure!(
            local || self.require.is_empty(),
            "cannot combine required formats with streaming-only sources"
        );
        for (source, format) in [
            (Source::Qobuz, FileFormat::Qobuz),
            (Source::Tidal, FileFormat::Tidal),
        ] {
            if !local && allowed(source) {
                self.require.push(format);
            } else if local && !allowed(source) && !self.exclude.contains(&format) {
                self.exclude.push(format);
            }
        }
        if local && !sources.require.is_empty() && !self.exclude.contains(&FileFormat::Kkbox) {
            self.exclude.push(FileFormat::Kkbox);
        }
        self.check()?;
        Ok(self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Order {
    pub sort: Sort,
    pub direction: Direction,
    pub seed: Option<i32>,
}
impl Default for Order {
    fn default() -> Self {
        Self {
            sort: Sort::Album,
            direction: Direction::Ascending,
            seed: None,
        }
    }
}

/// Inclusive first and last decade, e.g. 1970..1980 covers 1970 through 1989.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decades {
    pub first: u16,
    pub last: u16,
}
impl Decades {
    fn dates(self) -> Result<(i32, i32)> {
        ensure!(
            self.first > 0
                && self.last >= self.first
                && self.last <= 9990
                && self.first.is_multiple_of(10)
                && self.last.is_multiple_of(10),
            "invalid decade range"
        );
        Ok((
            i32::from(self.first) << 16,
            ((i32::from(self.last) + 9) << 16) | (12 << 8) | 31,
        ))
    }
    fn from_dates(min: i32, max: i32) -> Result<Self> {
        let range = Self {
            first: (min >> 16).try_into()?,
            last: ((max >> 16) - 9).try_into()?,
        };
        ensure!(
            range.dates()? == (min, max),
            "date range is not whole decades"
        );
        Ok(range)
    }
}

/// Positive day windows. Rouen's played/never is 36,500 days; a month is 30.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Window {
    pub require: Option<i32>,
    pub exclude: Option<i32>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Focus {
    pub order: Order,
    pub genres: Filter<Handle>,
    pub genres_mode: Match,
    pub labels: Filter<String>,
    pub labels_mode: Match,
    pub formats: Filter<FileFormat>,
    pub types: Filter<AlbumType>,
    pub sample_rates: Filter<i32>,
    pub bits: Filter<i32>,
    pub played: Window,
    pub imported: Window,
    pub decades: Option<Decades>,
}
impl Default for Focus {
    fn default() -> Self {
        Self {
            order: Order::default(),
            genres: Filter::default(),
            genres_mode: Match::Any,
            labels: Filter::default(),
            labels_mode: Match::Any,
            formats: Filter::default(),
            types: Filter::default(),
            sample_rates: Filter::default(),
            bits: Filter::default(),
            played: Window::default(),
            imported: Window::default(),
            decades: None,
        }
    }
}

#[derive(Debug, PartialEq)]
pub(super) struct Criteria {
    pub focus: Focus,
    pub language: String,
    pub kept: Members,
}

fn int(n: i32) -> Vec<u8> {
    Writer::new().int(n).finish()
}
fn packed_date(n: i32) -> Vec<u8> {
    Writer::new().blob(&int(n)).finish()
}
fn day(n: i32) -> Vec<u8> {
    Writer::new().bool(true).int(n).finish()
}
fn pack<T>(xs: &[T], mut encode: impl FnMut(&mut Writer, &T)) -> Vec<u8> {
    let mut w = Writer::new();
    w.flex(xs.len() as u32);
    for x in xs {
        encode(&mut w, x);
    }
    Writer::new().blob(&w.finish()).finish()
}

impl Focus {
    /// Canonicalize sets, not ordering or mode. A server may reorder facets.
    pub(super) fn validate(&mut self, s: &Session) -> Result<()> {
        self.genres.check()?;
        self.formats.check()?;
        self.types.check()?;
        self.sample_rates.check()?;
        self.bits.check()?;
        self.labels.check()?;
        for genre in self.genres.require.iter().chain(&self.genres.exclude) {
            let oid = s.resolve(*genre, &["GenreLite"])?;
            ensure!(
                s.graph
                    .get(oid)
                    .is_some_and(|g| g.field("Name").is_string()),
                "unavailable genre"
            );
        }
        ensure!(
            self.labels
                .require
                .iter()
                .chain(&self.labels.exclude)
                .all(|x| !x.trim().is_empty()
                    && x.len() <= 1024
                    && !x.chars().any(char::is_control)),
            "invalid Focus label"
        );
        ensure!(
            self.sample_rates
                .require
                .iter()
                .chain(&self.sample_rates.exclude)
                .all(|x| (1..=100_000_000).contains(x)),
            "invalid sample rate"
        );
        ensure!(
            self.bits
                .require
                .iter()
                .chain(&self.bits.exclude)
                .all(|x| (1..=64).contains(x)),
            "invalid bit depth"
        );
        for window in [self.played, self.imported] {
            ensure!(
                window
                    .require
                    .into_iter()
                    .chain(window.exclude)
                    .all(|n| n > 0),
                "day count must be positive"
            );
            if let (Some(r), Some(e)) = (window.require, window.exclude) {
                ensure!(r > e, "empty Focus day window");
            }
        }
        if let Some(range) = self.decades {
            range.dates()?;
        }
        if self.order.sort == Sort::Random {
            self.order.seed.get_or_insert(1);
        } else {
            ensure!(
                self.order.seed.is_none(),
                "random seed supplied for a non-random order"
            );
        }
        for xs in [&mut self.genres.require, &mut self.genres.exclude] {
            xs.sort_unstable_by_key(|h| h.oid);
        }
        for xs in [&mut self.formats.require, &mut self.formats.exclude] {
            xs.sort_unstable_by_key(|v| *v as i32);
        }
        for xs in [&mut self.types.require, &mut self.types.exclude] {
            xs.sort_unstable_by_key(|v| *v as i32);
        }
        for xs in [
            &mut self.sample_rates.require,
            &mut self.sample_rates.exclude,
            &mut self.bits.require,
            &mut self.bits.exclude,
        ] {
            xs.sort_unstable();
        }
        for xs in [&mut self.labels.require, &mut self.labels.exclude] {
            xs.sort_unstable();
        }
        if self.labels.require.is_empty() {
            self.labels_mode = Match::Any;
        }
        if self.genres.require.is_empty() {
            self.genres_mode = Match::Any;
        }
        Ok(())
    }

    fn filters(&self) -> Result<Members> {
        let mut out = Vec::new();
        if !self.genres.require.is_empty() {
            out.push(("GenresMode", int(self.genres_mode as i32)));
        }
        if !self.labels.require.is_empty() {
            out.push(("LabelsMode", int(self.labels_mode as i32)));
        }
        macro_rules! lists {
            ($key:literal,$filter:expr,$encode:expr) => {
                for (name, values) in [
                    (concat!("Require", $key), &$filter.require),
                    (concat!("Exclude", $key), &$filter.exclude),
                ] {
                    if !values.is_empty() {
                        out.push((name, pack(values, $encode)));
                    }
                }
            };
        }
        lists!("GenreObjects", self.genres, |w, h| {
            w.long(h.oid);
        });
        lists!("FileFormats", self.formats, |w, v| {
            w.int(*v as i32);
        });
        lists!("Types", self.types, |w, v| {
            w.int(*v as i32);
        });
        lists!("SampleRates", self.sample_rates, |w, v| {
            w.int(*v);
        });
        lists!("BitsPerSample", self.bits, |w, v| {
            w.int(*v);
        });
        lists!("Labels", self.labels, |w, v| {
            w.string(v);
        });
        for (name, value) in [
            ("RequirePlayedInLastNDays", self.played.require),
            ("ExcludePlayedInLastNDays", self.played.exclude),
            ("RequireImportedInLastNDays", self.imported.require),
            ("ExcludeImportedInLastNDays", self.imported.exclude),
        ] {
            if let Some(n) = value {
                out.push((name, day(n)));
            }
        }
        if let Some(range) = self.decades {
            let (min, max) = range.dates()?;
            out.push(("MinDate", packed_date(min)));
            out.push(("MaxDate", packed_date(max)));
        }
        Ok(out)
    }
}

impl Criteria {
    pub(super) fn encode(&self, s: &mut Session) -> Result<Vec<u8>> {
        let o = self.focus.order;
        let mut order = vec![
            ("Ordering", int(o.sort as i32)),
            ("Direction", int(o.direction as i32)),
        ];
        if let Some(seed) = o.seed {
            order.push(("RandomSeed", int(seed)));
        }
        order.extend_from_slice(&self.kept);
        let ordering = s.inline(Schema::AlbumQueryOrdering, &order)?;
        let mut fields = self.focus.filters()?;
        fields.push(("Ordering", ordering));
        fields.push(("UiLanguage", Writer::new().string(&self.language).finish()));
        s.inline(Schema::AlbumQueryCriteria, &fields)
    }
}

pub(super) fn decode_list(g: &Graph, raw: &str, codec: u8, limit: usize) -> Result<Vec<Value>> {
    ensure!(raw.len() <= 2 * 1024 * 1024, "Focus list too large");
    let bytes = hex::decode(raw)?;
    let mut r = Reader::new(&bytes);
    let count = match r.int()? {
        -1 => 0,
        n => usize::try_from(n)?,
    };
    ensure!(
        count <= limit && count <= r.remaining(),
        "invalid Focus list count"
    );
    let items = (0..count)
        .map(|_| g.read_value(&mut r, codec))
        .collect::<Result<Vec<_>>>()?;
    ensure!(r.remaining() == 0, "trailing Focus list data");
    Ok(items)
}

fn fields<'a>(g: &'a Graph, value: &'a Value, expected: &str) -> Result<&'a Fields> {
    if let Some(oid) = value.get("$ref").and_then(Value::as_u64) {
        let o = g
            .get(oid)
            .filter(|o| o.loaded && o.kind == expected)
            .context("missing or unexpected Focus object")?;
        return Ok(&o.fields);
    }
    ensure!(
        value["$type"] == expected,
        "missing or unexpected {expected}"
    );
    value.as_object().context("invalid Focus object")
}
fn number(v: &Value) -> Result<i32> {
    Ok(i32::try_from(
        v.as_i64().context("expected Focus integer")?,
    )?)
}
fn sparse(f: &Fields, k: &str) -> Result<i32> {
    f.get(k).map(number).unwrap_or(Ok(0))
}
fn date(v: &Value) -> Result<i32> {
    let bytes = hex::decode(
        v.as_str()
            .filter(|s| s.len() <= 10)
            .context("invalid Focus date")?,
    )?;
    let mut r = Reader::new(&bytes);
    let d = r.int()?;
    ensure!(r.remaining() == 0, "trailing Focus date data");
    Ok(d)
}
fn member(schema: Schema, name: &str) -> Option<(&'static str, u8)> {
    schema.members().iter().find_map(|(full, ty)| {
        let (_, short) = full.rsplit_once("::")?;
        (short == name).then_some((*full, *ty))
    })
}
fn list_codec(decl: &str) -> Option<u8> {
    let el = decl
        .strip_prefix("System.Collections.Generic.IList<")?
        .split_once("> ")?
        .0;
    Some(match el.rsplit('.').next()? {
        "string" => 20,
        "int" | "FileFormat" | "AlbumType" | "ImageSize" => 0,
        _ => 23,
    })
}
fn read_order(f: &Fields) -> Result<(Order, Members)> {
    let sort = Sort::try_from(sparse(f, "Ordering")?)?;
    let direction = Direction::try_from(sparse(f, "Direction")?)?;
    let seed = sparse(f, "RandomSeed")?;
    ensure!(
        sort == Sort::Random || seed == 0,
        "unexpected seed for non-random order"
    );
    let mut kept = Vec::new();
    for (name, v) in f {
        if matches!(
            name.as_str(),
            "$type" | "Ordering" | "Direction" | "RandomSeed"
        ) {
            continue;
        }
        let (decl, codec) = member(Schema::AlbumQueryOrdering, name)
            .with_context(|| format!("unsupported order member {name}"))?;
        let bytes = match codec {
            2 => Writer::new()
                .bool(v.as_bool().context("invalid ordering flag")?)
                .finish(),
            0 | 9 => int(number(v)?),
            20 => Writer::new()
                .string(
                    v.as_str()
                        .filter(|x| x.len() <= 1024)
                        .context("invalid ordering key")?,
                )
                .finish(),
            _ => bail!("unsupported ordering codec"),
        };
        kept.push((decl.rsplit_once("::").context("ordering schema")?.1, bytes));
    }
    Ok((
        Order {
            sort,
            direction,
            seed: (sort == Sort::Random).then_some(seed),
        },
        kept,
    ))
}

fn read_values<T>(
    g: &Graph,
    v: &Value,
    codec: u8,
    mut parse: impl FnMut(&Value) -> Result<T>,
) -> Result<Vec<T>> {
    let values = decode_list(
        g,
        v.as_str().context("Focus list not length-prefixed")?,
        codec,
        MAX_FILTER,
    )?;
    values.iter().map(&mut parse).collect()
}
fn read_strings(g: &Graph, v: &Value) -> Result<Vec<String>> {
    read_values(g, v, 20, |x| {
        Ok(x.as_str().context("invalid list string")?.to_owned())
    })
}
fn read_genres(s: &Session, v: &Value) -> Result<Vec<Handle>> {
    read_values(&s.graph, v, 23, |x| {
        let id = x
            .get("$ref")
            .and_then(Value::as_u64)
            .context("expected genre reference")?;
        ensure!(
            s.graph
                .get(id)
                .is_some_and(|g| g.loaded && g.kind == "GenreLite"),
            "unloaded genre"
        );
        Ok(s.handle(id))
    })
}

fn empty_default(g: &Graph, k: &str, v: &Value) -> Result<bool> {
    let Some((decl, ty)) = member(Schema::AlbumQueryCriteria, k) else {
        return Ok(false);
    };
    if let Some(codec) = list_codec(decl) {
        return Ok(decode_list(g, v.as_str().context("invalid Focus list")?, codec, 0)?.is_empty());
    }
    Ok(match ty {
        2 => v == false,
        0 | 9 => v == 0,
        20 => v == "",
        _ => false,
    })
}

pub(super) fn read(s: &Session, p: &Object) -> Result<Criteria> {
    ensure!(
        p.field("TrackCriteria").is_null(),
        "cannot overwrite a track Focus"
    );
    let g = &s.graph;
    let fields_map = fields(g, p.field("AlbumCriteria"), "AlbumQueryCriteria")?;
    let (order, kept) = read_order(fields(
        g,
        fields_map
            .get("Ordering")
            .context("missing Focus ordering")?,
        "AlbumQueryOrdering",
    )?)?;
    let mut f = Focus {
        order,
        genres_mode: Match::try_from(sparse(fields_map, "GenresMode")?)?,
        labels_mode: Match::try_from(sparse(fields_map, "LabelsMode")?)?,
        ..Focus::default()
    };
    let language = fields_map
        .get("UiLanguage")
        .map(|v| {
            v.as_str()
                .filter(|x| !x.is_empty() && x.len() <= 64)
                .context("invalid Focus language")
        })
        .transpose()?
        .unwrap_or("en")
        .to_owned();
    let mut names = Filter::default();
    let (mut min, mut max) = (None, None);
    for (key, v) in fields_map {
        if v.is_null() {
            continue;
        }
        match key.as_str() {
            "$type" | "Ordering" | "UiLanguage" | "GenresMode" | "LabelsMode" => {}
            "LanguagePreferences" => {
                // The client declaration uses Object, not LengthPrefixed. Only
                // leave out known server defaults, never custom preferences.
                let langs = read_strings(g, v)?;
                ensure!(
                    langs.is_empty()
                        || (langs.len() == 2
                            && langs[0] == language
                            && langs[1] == format!(">{language}")),
                    "custom Focus language preferences"
                );
            }
            "RequireGenres" => names.require = read_strings(g, v)?,
            "ExcludeGenres" => names.exclude = read_strings(g, v)?,
            "RequireGenreObjects" => f.genres.require = read_genres(s, v)?,
            "ExcludeGenreObjects" => f.genres.exclude = read_genres(s, v)?,
            "RequireLabels" => f.labels.require = read_strings(g, v)?,
            "ExcludeLabels" => f.labels.exclude = read_strings(g, v)?,
            "RequireFileFormats" => {
                f.formats.require = read_values(g, v, 0, |x| FileFormat::try_from(number(x)?))?
            }
            "ExcludeFileFormats" => {
                f.formats.exclude = read_values(g, v, 0, |x| FileFormat::try_from(number(x)?))?
            }
            "RequireTypes" => {
                f.types.require = read_values(g, v, 0, |x| AlbumType::try_from(number(x)?))?
            }
            "ExcludeTypes" => {
                f.types.exclude = read_values(g, v, 0, |x| AlbumType::try_from(number(x)?))?
            }
            "RequireSampleRates" => f.sample_rates.require = read_values(g, v, 0, number)?,
            "ExcludeSampleRates" => f.sample_rates.exclude = read_values(g, v, 0, number)?,
            "RequireBitsPerSample" => f.bits.require = read_values(g, v, 0, number)?,
            "ExcludeBitsPerSample" => f.bits.exclude = read_values(g, v, 0, number)?,
            "RequirePlayedInLastNDays" => f.played.require = Some(number(v)?),
            "ExcludePlayedInLastNDays" => f.played.exclude = Some(number(v)?),
            "RequireImportedInLastNDays" => f.imported.require = Some(number(v)?),
            "ExcludeImportedInLastNDays" => f.imported.exclude = Some(number(v)?),
            "MinDate" => min = Some(date(v)?),
            "MaxDate" => max = Some(date(v)?),
            k => ensure!(
                empty_default(g, k, v).with_context(|| format!("unsupported Focus member {k}"))?,
                "unsupported Focus member {k}"
            ),
        }
    }
    f.decades = match (min, max) {
        (None, None) => None,
        (Some(a), Some(b)) => Some(Decades::from_dates(a, b)?),
        _ => bail!("incomplete date range"),
    };
    f.validate(s)?;
    for (mut expected, genres) in [
        (names.require, &f.genres.require),
        (names.exclude, &f.genres.exclude),
    ] {
        if expected.is_empty() {
            continue;
        }
        let mut actual = genres
            .iter()
            .map(|h| {
                g.get(h.oid)
                    .and_then(|o| o.field("Name").as_str())
                    .context("missing genre name")
            })
            .collect::<Result<Vec<_>>>()?;
        actual.sort_unstable();
        expected.sort_unstable();
        ensure!(
            actual == expected,
            "genre names do not match the genre objects"
        );
    }
    Ok(Criteria {
        focus: f,
        language,
        kept,
    })
}

/// Read-only inspection remains possible for track and unsupported album
/// criteria. Decode only known types; never return opaque protocol bytes.
pub(super) fn inspect(s: &Session, p: &Object, track: bool) -> Result<Value> {
    let (key, ty, schema) = if track {
        (
            "TrackCriteria",
            "TrackQueryCriteria",
            Schema::TrackQueryCriteria,
        )
    } else {
        (
            "AlbumCriteria",
            "AlbumQueryCriteria",
            Schema::AlbumQueryCriteria,
        )
    };
    if p.field(key).is_null() {
        return Ok(Value::Null);
    }
    let mut out = Fields::new();
    for (k, v) in fields(&s.graph, p.field(key), ty)? {
        if k == "$type" || v.is_null() {
            continue;
        }
        let Some((decl, codec)) = member(schema, k) else {
            out.insert(k.clone(), json!({"unsupported":true}));
            continue;
        };
        let display = if let (Some(element), Some(raw)) = (list_codec(decl), v.as_str()) {
            let entries = decode_list(&s.graph, raw, element, 4096)?;
            let first = entries
                .iter()
                .take(20)
                .map(|item| s.view(item, 1))
                .collect::<Result<Vec<_>>>()?;
            json!({"count":entries.len(),"items":first})
        } else if decl.starts_with("Sooloos.NullDate ") && v.is_string() {
            let d = date(v)?;
            json!({"year":d>>16,"month":(d>>8)&255,"day":d&255})
        } else if codec == 24 {
            json!({"unsupported":true})
        } else {
            s.view(v, 1)?
        };
        out.insert(k.clone(), display);
    }
    Ok(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn focus_wire_uses_length_prefixed_lists_and_present_optional_days() {
        let mut f = Focus::default();
        f.formats.require = vec![FileFormat::Flac, FileFormat::Dsf];
        f.labels.exclude = vec!["ABC".into()];
        f.played.exclude = Some(180);
        f.decades = Some(Decades {
            first: 1970,
            last: 1970,
        });
        let members: std::collections::HashMap<_, _> = f.filters().unwrap().into_iter().collect();
        assert_eq!(members["RequireFileFormats"], [3, 2, 1, 13]);
        assert_eq!(members["ExcludeLabels"], [5, 1, 3, 65, 66, 67]);
        assert_eq!(members["ExcludePlayedInLastNDays"], [1, 0x81, 52]);
        assert_eq!(members["MinDate"], [4, 0xbd, 0xc8, 0x80, 0]);
        assert_eq!(members["MaxDate"], [4, 0xbd, 0xec, 0x98, 31]);
    }
    #[test]
    fn unsupported_or_partial_criteria_are_not_empty_defaults() {
        let g = Graph::default();
        assert!(decode_list(&g, "0201", 0, 8).is_err());
        assert!(decode_list(&g, "0001", 0, 8).is_err());
        assert!(!empty_default(&g, "RequireIsFavorite", &json!(true)).unwrap());
        assert!(empty_default(&g, "RequireTags", &json!("00")).unwrap());
        assert!(empty_default(&g, "RequireTags", &json!("0102")).is_err());
        assert!(Decades::from_dates(1970 << 16, 1979 << 16).is_err());
        assert!(Sort::try_from(99).is_err());
        assert_eq!(read_order(&Fields::new()).unwrap().0.sort, Sort::Artist);
    }
    #[test]
    fn source_is_not_an_extra_or_format() {
        let format = Filter {
            require: vec![FileFormat::Flac],
            exclude: vec![],
        };
        assert!(format
            .with_sources(&Filter {
                require: vec![Source::Tidal],
                exclude: vec![]
            })
            .is_err());
        let local = Filter::default()
            .with_sources(&Filter {
                require: vec![Source::Local],
                exclude: vec![],
            })
            .unwrap();
        assert_eq!(
            local.exclude,
            [FileFormat::Qobuz, FileFormat::Tidal, FileFormat::Kkbox]
        );
    }
}
