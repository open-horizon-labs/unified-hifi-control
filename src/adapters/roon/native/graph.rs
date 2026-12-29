//! Per-connection Core object graph. Wire layout and snapshot rules from Rouen's
//! roon-direct/{objects,answer-list}.js (MIT). References stay symbolic: a later
//! push can populate the target, and cycles must not expand during decoding.

use super::Reader;
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};

const EVENT: u8 = 2;
const PUSHOBJ: u8 = 3;
const PUSHSTUB: u8 = 4;
const UPDATEOBJ: u8 = 5;
const DEFTYPE: u8 = 7;
const DEFEVENT: u8 = 8;
const OBJECT: u8 = 23;
const MAX_OBJECTS: usize = 200_000;
const MAX_TYPES: usize = 16_384;
const MAX_MEMBERS: usize = 4096;
const MAX_NAME: usize = 4096;
const MAX_DEPTH: usize = 32;
const MAX_VALUES: usize = 200_000;
const MAX_TEXT: usize = 32 * 1024 * 1024;
const MAX_RETAINED: usize = 256 * 1024 * 1024;

type Fields = Map<String, Value>;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct TypeDef {
    pub(super) name: String,
    pub(super) members: Vec<(String, u8)>,
}

#[derive(Clone)]
pub(super) struct Object {
    pub(super) oid: u64,
    pub(super) type_id: u32,
    pub(super) kind: String,
    pub(super) loaded: bool,
    pub(super) fields: Fields,
}

impl Object {
    pub(super) fn field(&self, name: &str) -> &Value {
        self.fields.get(name).unwrap_or(&Value::Null)
    }

    pub(super) fn reference(&self, name: &str) -> Option<u64> {
        self.field(name).get("$ref")?.as_u64()
    }

    pub(super) fn references(&self, mut visit: impl FnMut(u64)) {
        for value in self.fields.values() {
            visit_refs(value, &mut visit);
        }
    }
}

#[derive(Default)]
pub(super) struct Graph {
    pub(super) types: HashMap<u32, TypeDef>,
    events: HashSet<u32>,
    pub(super) objects: HashMap<u64, Object>,
    /// Only enabled around a page request. Repeated pushes matter; stubs do not.
    pub(super) pushed: Option<Vec<u64>>,
    /// New identities, including stubs, during one ordinary virtual query.
    pub(super) page_created: Option<HashSet<u64>>,
    // Count edges, not owners: a list can contain the same target many times.
    // Include unresolved targets so their first push cannot make them private.
    incoming: HashMap<u64, usize>,
    retained: usize,
}

// Inline containers are depth-limited by Decoder. Never recurse across objects.
fn visit_refs(value: &Value, visit: &mut impl FnMut(u64)) {
    match value {
        Value::Array(items) => items.iter().for_each(|v| visit_refs(v, visit)),
        Value::Object(fields) => {
            if let Some(id) = fields.get("$ref").and_then(Value::as_u64) {
                visit(id);
            } else {
                fields.values().for_each(|v| visit_refs(v, visit));
            }
        }
        _ => {}
    }
}

fn unlink(incoming: &mut HashMap<u64, usize>, id: u64) {
    if let Some(n) = incoming.get_mut(&id) {
        *n -= 1;
        if *n == 0 {
            incoming.remove(&id);
        }
    }
}

// Strip the namespace of the outer type, not dots inside a generic argument.
fn short_type(name: &str) -> &str {
    let base = name.split_once('<').map_or(name, |(base, _)| base);
    base.rfind('.').map_or(name, |i| &name[i + 1..])
}

fn member(name: &str) -> &str {
    name.rsplit_once("::").map_or(name, |(_, tail)| tail)
}

// Only these types have evidence that the identity member means omitted
// members reverted to defaults. In particular AlbumId is NOT such a signal.
fn snapshot(kind: &str, fields: &Fields) -> bool {
    let key = match kind {
        "Zone" => "ZoneId",
        "Endpoint" => "EndpointId",
        "Queue" => "Zone",
        "TransportTrack" => "Track",
        "HeadroomAdjustmentItem" => "MinGainDb",
        "BS2BItem" => "MinCutFrequency",
        "SampleRateConversionItem" => "SupportedSampleRateConversionModes",
        "SampleRateConversionRule" => "InputSampleRate",
        "DspConfigItem" => {
            return [
                "HeadroomAdjustment",
                "SampleRateConversion",
                "BS2B",
                "ParametricEqualizer",
                "PEQ",
                "OpenHeadphoneDatabase",
                "Convolution",
                "SpeakerSetup",
                "AudezePresets",
                "AudezeSpatializer",
                "Radiance",
                "SonarworksSR",
            ]
            .iter()
            .any(|key| fields.contains_key(*key))
        }
        _ => return false,
    };
    fields.contains_key(key)
}

fn element_codec(element: &str) -> u8 {
    match element {
        "int" => 0,
        "long" => 1,
        "double" => 5,
        "float" => 6,
        "System.DateTime" => 8,
        "string" => 20,
        _ => match element
            .strip_prefix("Sooloos.Broker.Api.")
            .or_else(|| element.strip_prefix("Roon.Broker.Api."))
        {
            Some(
                "DsdStrategy" | "MediaSource" | "TidalStreamFormat" | "QobuzStreamFormat"
                | "KKBoxStreamFormat" | "NugsStreamFormat",
            ) => 0,
            _ => OBJECT,
        },
    }
}

// Storage weights include slack for hash buckets, small JSON maps (including
// every $ref), keys and vector growth. Count only owned data, never follow refs.
// Replacements credit the old values, so a busy zone does not consume a lifetime
// byte quota. Sparse updates only visit the members they change.
fn value_cost(value: &Value) -> usize {
    match value {
        Value::String(s) => s.len(),
        Value::Array(items) => {
            256 + 128 * items.len() + items.iter().map(value_cost).sum::<usize>()
        }
        Value::Object(fields) => 768 + fields_cost(fields),
        _ => 0,
    }
}

fn fields_cost(fields: &Fields) -> usize {
    fields
        .iter()
        .map(|(k, v)| 192 + k.len() + value_cost(v))
        .sum()
}

impl Graph {
    pub(super) fn release(&mut self, oid: u64) -> bool {
        let Some(obj) = self.objects.remove(&oid) else {
            return false;
        };
        obj.references(|id| unlink(&mut self.incoming, id));
        self.retained -= 1024 + obj.kind.len() + fields_cost(&obj.fields);
        true
    }

    pub(super) fn incoming(&self, oid: u64) -> usize {
        self.incoming.get(&oid).copied().unwrap_or_default()
    }

    pub(super) fn get(&self, oid: u64) -> Option<&Object> {
        self.objects.get(&oid)
    }

    pub(super) fn of_type<'g, 's>(&'g self, short: &'s str) -> impl Iterator<Item = &'g Object> + 's
    where
        'g: 's,
    {
        self.objects.values().filter(move |o| o.kind == short)
    }

    /// The session dispatches non-response frames only. Client-to-Core command
    /// numbers have different meanings from these server pushes.
    pub(super) fn ingest(&mut self, cmd: u8, body: &[u8]) -> Result<()> {
        let mut r = Reader::new(body);
        match cmd {
            DEFTYPE => self.define(&mut r),
            DEFEVENT => {
                let id = r.flex()?;
                let name = r.string()?.context("missing native event name")?;
                ensure!(
                    !name.is_empty() && name.len() <= MAX_NAME && r.remaining() == 0,
                    "invalid native event declaration"
                );
                ensure!(
                    self.events.len() < MAX_TYPES || self.events.contains(&id),
                    "native event limit exceeded"
                );
                self.events.insert(id);
                Ok(())
            }
            EVENT => {
                // VirtualAlbumLiteQuery::Page arrives alongside the object pushes.
                // The notification's arguments are not object fields or proof of a
                // completed request. Page membership comes from the pushed rows.
                let target = r.long()?;
                let event = r.flex()?;
                ensure!(
                    target >= 2 && self.events.contains(&event),
                    "invalid native event target or undeclared event"
                );
                Ok(())
            }
            PUSHOBJ | PUSHSTUB | UPDATEOBJ => self.push(&mut r, cmd != PUSHSTUB),
            _ => bail!("not a native graph command: {cmd}"),
        }
    }

    fn define(&mut self, r: &mut Reader<'_>) -> Result<()> {
        fn name<'a>(r: &mut Reader<'a>) -> Result<&'a str> {
            let s = r.string()?.context("null schema name")?;
            ensure!(
                !s.is_empty() && s.len() <= MAX_NAME,
                "invalid schema name length"
            );
            Ok(s)
        }
        let id = r.flex()?;
        let type_name = name(r)?;
        ensure!(!short_type(type_name).is_empty(), "empty short type name");
        let n = r.flex()? as usize;
        ensure!(
            n <= MAX_MEMBERS && n <= r.remaining() / 3,
            "invalid member count"
        );
        let mut members = Vec::with_capacity(n);
        let mut keys = HashSet::with_capacity(n);
        let mut cost = 256 + type_name.len();
        for _ in 0..n {
            let full = name(r)?;
            let key = member(full);
            ensure!(
                !key.is_empty() && !key.starts_with('$') && keys.insert(key),
                "ambiguous or reserved member"
            );
            let ty = r.flex()?;
            ensure!(ty <= 24, "unknown property type {ty}");
            cost += 64 + full.len();
            members.push((full.to_owned(), ty as u8));
        }
        ensure!(r.remaining() == 0, "trailing type data");
        let def = TypeDef {
            name: type_name.to_owned(),
            members,
        };
        if let Some(old) = self.types.get(&id) {
            ensure!(old == &def, "type id redefined within session");
            return Ok(());
        }
        ensure!(
            self.types.len() < MAX_TYPES && self.retained + cost <= MAX_RETAINED,
            "native schema limit exceeded"
        );
        self.types.insert(id, def);
        self.retained += cost;
        Ok(())
    }

    fn push(&mut self, r: &mut Reader<'_>, populate: bool) -> Result<()> {
        let oid = r.long()?;
        let type_id = r.flex()?;
        let old = self.get(oid);
        if let Some(obj) = old {
            ensure!(
                obj.type_id == type_id,
                "object id changed type within session"
            );
        } else {
            ensure!(
                self.objects.len() < MAX_OBJECTS,
                "native object limit exceeded"
            );
        }
        if !populate {
            // Some senders include the empty sparse body's terminator on a stub.
            ensure!(
                r.remaining() == 0 || (r.flex()? == 0 && r.remaining() == 0),
                "unexpected stub data"
            );
            if old.is_some() {
                return Ok(());
            }
        } else if let Some(ids) = &self.pushed {
            ensure!(ids.len() < MAX_OBJECTS, "native page push limit exceeded");
        }

        let def = self.types.get(&type_id);
        let kind = def.map(|d| short_type(&d.name));
        let (fields, complete) = match (populate, def) {
            (true, Some(d)) => Decoder::new(self).body(r, d, 0)?,
            // Undeclared types cannot be read. Keep the id as unloaded until
            // the Core defines the type AND pushes the object again.
            _ => (Fields::new(), false),
        };
        let whole = complete && kind.is_some_and(|k| snapshot(k, &fields));
        // Charge the same name that replacement and release will credit,
        // including the temporary "#id" of an undeclared type.
        let new_kind = old
            .is_none_or(|o| kind.is_some_and(|k| k != o.kind))
            .then(|| kind.map_or_else(|| format!("#{type_id}"), str::to_owned));
        let mut retained = self.retained + fields_cost(&fields);
        if let Some(obj) = old {
            let replaced = if whole {
                fields_cost(&obj.fields)
            } else {
                fields
                    .keys()
                    .filter_map(|k| obj.fields.get(k).map(|v| 192 + k.len() + value_cost(v)))
                    .sum()
            };
            retained = retained.saturating_sub(replaced);
            if new_kind.is_some() {
                retained = retained.saturating_sub(obj.kind.len());
            }
        } else {
            retained += 1024;
        }
        if let Some(name) = &new_kind {
            retained += name.len();
        }
        ensure!(
            retained <= MAX_RETAINED,
            "native graph memory limit exceeded"
        );

        // Only commit edge changes after the entire push passes validation.
        // Sparse updates must not lose links in untouched fields.
        if let Some(obj) = self.objects.get(&oid) {
            let mut remove = |id| unlink(&mut self.incoming, id);
            if whole {
                obj.references(remove);
            } else {
                for value in fields.keys().filter_map(|k| obj.fields.get(k)) {
                    visit_refs(value, &mut remove);
                }
            }
        } else if let Some(created) = &mut self.page_created {
            created.insert(oid);
        }
        for value in fields.values() {
            visit_refs(value, &mut |id| *self.incoming.entry(id).or_default() += 1);
        }

        let obj = self.objects.entry(oid).or_insert_with(|| Object {
            oid,
            type_id,
            kind: String::new(),
            loaded: false,
            fields: Fields::new(),
        });
        if let Some(name) = new_kind {
            obj.kind = name;
        }
        if whole || obj.fields.is_empty() {
            obj.fields = fields;
        } else {
            obj.fields.extend(fields);
        }
        obj.loaded |= complete;
        self.retained = retained;
        if populate {
            if let Some(ids) = &mut self.pushed {
                ids.push(oid);
            }
        }
        Ok(())
    }

    pub(super) fn read_value(&self, r: &mut Reader<'_>, ty: u8) -> Result<Value> {
        Decoder::new(self).value(r, ty, 0)
    }

    /// IList<T> replies can be byte-length-prefixed or bare. Accept a framing
    /// only if the item count consumes exactly the payload (including [0]).
    pub(super) fn list(&self, payload: &[u8]) -> Result<Vec<Value>> {
        let items = |mut r: Reader<'_>| -> Result<Vec<Value>> {
            let n = r.flex()? as usize;
            ensure!(
                n <= MAX_VALUES && n <= r.remaining(),
                "invalid answer count"
            );
            let mut decoder = Decoder::new(self);
            let mut out = Vec::with_capacity(n);
            for _ in 0..n {
                out.push(decoder.value(&mut r, OBJECT, 0)?);
            }
            ensure!(r.remaining() == 0, "trailing answer data");
            Ok(out)
        };
        let mut r = Reader::new(payload);
        let prefix = r.flex()? as usize;
        if prefix == r.remaining() {
            if let Ok(values) = items(r) {
                return Ok(values);
            }
        }
        items(Reader::new(payload))
    }
}

// Only failures reading a wire value may yield a partial push. Structural
// errors and resource limits must propagate even inside a nested list.
#[derive(Debug)]
struct CutValue;
impl std::fmt::Display for CutValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("incomplete native value")
    }
}

// A single budget per reply/push, shared by all nested containers. A tiny
// inline encoding can copy a long schema name once per element.
struct Decoder<'a> {
    graph: &'a Graph,
    values_left: usize,
    text_left: usize,
}

impl<'a> Decoder<'a> {
    fn new(graph: &'a Graph) -> Self {
        Self {
            graph,
            values_left: MAX_VALUES,
            text_left: MAX_TEXT,
        }
    }

    fn charge(&mut self, bytes: usize) -> Result<()> {
        self.text_left = self
            .text_left
            .checked_sub(bytes)
            .context("native text budget exceeded")?;
        Ok(())
    }

    fn binary(&mut self, bytes: &[u8]) -> Result<Value> {
        self.charge(bytes.len().checked_mul(2).context("binary too large")?)?;
        Ok(Value::String(hex::encode(bytes)))
    }

    fn value(&mut self, r: &mut Reader<'_>, ty: u8, depth: usize) -> Result<Value> {
        ensure!(
            depth <= MAX_DEPTH && self.values_left > 0,
            "native nesting or item limit exceeded"
        );
        self.values_left -= 1;
        // Nullable primitives use a presence byte except bool (three states)
        // and Sooid (a nullable length, like ByteArray and Message).
        let ty = match ty {
            12 => {
                return Ok(match r.byte().context(CutValue)? {
                    0 => Value::Bool(false),
                    1 => Value::Bool(true),
                    _ => Value::Null,
                })
            }
            14 | 21 | 22 => {
                return match r.blob().context(CutValue)? {
                    Some(bytes) => self.binary(bytes),
                    None => Ok(Value::Null),
                }
            }
            10..=19 => {
                if !r.bool().context(CutValue)? {
                    return Ok(Value::Null);
                }
                ty - 10
            }
            _ => ty,
        };
        Ok(match ty {
            0 | 7 | 9 => r.int().context(CutValue)?.into(),
            1 | 8 => r.long().context(CutValue)?.into(),
            2 => r.bool().context(CutValue)?.into(),
            3 => self.binary(r.bytes(16).context(CutValue)?)?,
            4 => self.binary(r.sooid().context(CutValue)?)?,
            5 | 6 => {
                let n = if ty == 5 {
                    r.double().context(CutValue)?
                } else {
                    f64::from(r.float().context(CutValue)?)
                };
                ensure!(n.is_finite(), "non-finite native number");
                n.into()
            }
            20 => match r.string().context(CutValue)? {
                Some(s) => {
                    self.charge(s.len())?;
                    Value::String(s.to_owned())
                }
                None => Value::Null,
            },
            OBJECT => match r.long().context(CutValue)? {
                0 => Value::Null,
                1 => {
                    ensure!(depth < MAX_DEPTH, "native inline depth exceeded");
                    let id = r.flex().context(CutValue)?;
                    let bytes = length_prefixed(r)?;
                    let Some(def) = self.graph.types.get(&id) else {
                        return Ok(json!({"$inline": id}));
                    };
                    let (mut fields, _) = self.body(&mut Reader::new(bytes), def, depth + 1)?;
                    let kind = short_type(&def.name);
                    self.charge(kind.len())?;
                    fields.insert("$type".into(), kind.into());
                    Value::Object(fields)
                }
                oid => json!({"$ref": oid}),
            },
            24 => self.binary(length_prefixed(r)?)?,
            _ => bail!("unknown property type {ty}"),
        })
    }

    fn body(&mut self, r: &mut Reader<'_>, def: &TypeDef, depth: usize) -> Result<(Fields, bool)> {
        let kind = short_type(&def.name);
        if let Some(element) = kind
            .strip_prefix("DataList<")
            .and_then(|s| s.strip_suffix('>'))
        {
            let count = r.int()?;
            ensure!(
                (0..=MAX_VALUES as i32).contains(&count),
                "invalid DataList size"
            );
            return self.collection(r, depth, count, Some(element_codec(element)));
        }
        if let Some(types) = kind
            .strip_prefix("DataDictionary<")
            .and_then(|s| s.strip_suffix('>'))
        {
            // Like DataList, the wire body starts with a count, not a sparse
            // property index. Keep keys typed and separate from graph metadata.
            let (key, value) = types
                .split_once(',')
                .context("invalid DataDictionary type")?;
            let (key, value) = (element_codec(key.trim()), element_codec(value.trim()));
            let count = r.flex()? as usize;
            ensure!(
                count <= self.values_left / 2 && count <= r.remaining() / 2,
                "invalid DataDictionary size"
            );
            let mut items = Vec::with_capacity(count);
            for _ in 0..count {
                items.push(Value::Array(vec![
                    self.value(r, key, depth)?,
                    self.value(r, value, depth)?,
                ]));
            }
            ensure!(r.remaining() == 0, "trailing dictionary data");
            let mut fields = Fields::new();
            fields.insert("$count".into(), count.into());
            fields.insert("$items".into(), Value::Array(items));
            return Ok((fields, true));
        }
        if kind.starts_with("Query<") || kind.starts_with("VirtualQuery<") || kind == "Query" {
            // The total may be a whole library, far larger than the page. It
            // is metadata, never a capacity or a promise of that many pushes.
            let count = match r.flex()? {
                0 => 0,
                1 => {
                    let n = r.int()?;
                    ensure!(n >= 0 && r.flex()? == 0, "invalid query count header");
                    n
                }
                _ => bail!("unknown query property"),
            };
            return self.collection(r, depth, count, None);
        }
        let mut fields = Fields::new();
        loop {
            let idx = r.flex()? as usize;
            if idx == 0 {
                break;
            }
            let (name, ty) = def
                .members
                .get(idx - 1)
                .context("invalid sparse member index")?;
            let key = member(name);
            self.charge(key.len())?;
            ensure!(!fields.contains_key(key), "repeated sparse member");
            match self.value(r, *ty, depth) {
                Ok(v) => {
                    fields.insert(key.to_owned(), v);
                }
                // A cut-off identity-bearing push is a patch, never a snapshot.
                Err(e) if depth == 0 && e.is::<CutValue>() => return Ok((fields, false)),
                Err(e) => return Err(e),
            }
        }
        ensure!(r.remaining() == 0, "trailing object data");
        Ok((fields, true))
    }

    fn collection(
        &mut self,
        r: &mut Reader<'_>,
        depth: usize,
        count: i32,
        codec: Option<u8>,
    ) -> Result<(Fields, bool)> {
        let mut items = Vec::new();
        while items.len() < count as usize && r.remaining() != 0 {
            match self.value(r, codec.unwrap_or(OBJECT), depth) {
                Ok(v) => items.push(v),
                Err(e) if e.is::<CutValue>() => break,
                Err(e) => return Err(e),
            }
        }
        let full = items.len() == count as usize;
        ensure!(!full || r.remaining() == 0, "trailing collection data");
        // A DataList is replaced on every push. Queries can instead be followed
        // by the objects themselves, arriving under their own ids.
        let reported = if codec.is_some() && !full { -1 } else { count };
        let mut fields = Fields::new();
        fields.insert("$count".into(), reported.into());
        fields.insert("$items".into(), Value::Array(items));
        Ok((fields, true))
    }
}

fn length_prefixed<'a>(r: &mut Reader<'a>) -> Result<&'a [u8]> {
    let n = usize::try_from(r.int().context(CutValue)?).context("negative native length")?;
    r.bytes(n).context(CutValue)
}

#[cfg(test)]
mod tests {
    use super::super::Writer;
    use super::*;

    fn define(g: &mut Graph, id: u32, kind: &str, fields: &[(&str, u8)]) -> Result<()> {
        let mut w = Writer::new();
        w.flex(id).string(kind).flex(fields.len() as u32);
        for &(key, ty) in fields {
            w.string(key).int(i32::from(ty));
        }
        g.ingest(DEFTYPE, &w.finish())
    }

    #[test]
    fn identity_patch_cut_and_snapshot() -> Result<()> {
        let mut g = Graph::default();
        g.ingest(7, b"\x01\x14Roon.Broker.Api.Zone\x03\x0bx X::ZoneId\x04\x0cint X::State\x00\x0estring X::Name\x14")?;
        assert_eq!(g.types[&1].members[2], ("string X::Name".to_owned(), 20));
        g.ingest(3, &[10, 1, 1, 2, 0x16, 0xaa, 2, 4, 3, 2, b'T', b'V', 0])?;
        g.ingest(5, &[10, 1, 2, 2, 0])?;
        assert_eq!(g.objects[&10].field("ZoneId"), "16aa");
        // The last string was cut: apply the complete fields only. In
        // particular ZoneId must not cause Name to be reset.
        g.ingest(5, &[10, 1, 1, 2, 0x16, 0xaa, 2, 3, 3, 3, b'T'])?;
        let zone = g.of_type("Zone").next().unwrap();
        assert_eq!(zone.field("State"), 3);
        assert_eq!(zone.field("Name"), "TV");
        g.ingest(5, &[10, 1, 1, 2, 0x16, 0xaa, 0])?;
        assert!(g.objects[&10].field("State").is_null());
        assert!(!g.objects[&10].fields.contains_key("Name"));
        Ok(())
    }

    #[test]
    fn snapshots_are_type_specific() -> Result<()> {
        for (kind, key, resets) in [
            ("Endpoint", "EndpointId", true),
            ("Queue", "Zone", true),
            ("TransportTrack", "Track", true),
            ("DspConfigItem", "PEQ", true),
            ("DspConfigItem", "SonarworksSR", true),
            ("HeadroomAdjustmentItem", "MinGainDb", true),
            ("BS2BItem", "MinCutFrequency", true),
            (
                "SampleRateConversionItem",
                "SupportedSampleRateConversionModes",
                true,
            ),
            ("SampleRateConversionRule", "InputSampleRate", true),
            ("Album", "AlbumId", false),
        ] {
            let mut g = Graph::default();
            define(&mut g, 1, kind, &[(key, OBJECT), ("Enabled", 2)])?;
            g.ingest(3, &[10, 1, 1, 22, 2, 1, 0])?;
            g.ingest(5, &[10, 1, 1, 22, 0])?;
            assert_eq!(g.objects[&10].field("Enabled").is_null(), resets, "{kind}");
        }
        Ok(())
    }

    #[test]
    fn released_undeclared_stubs_leave_room_for_the_next_page() -> Result<()> {
        let mut g = Graph::default();
        g.ingest(PUSHSTUB, &[10, 1])?;
        // Replacing the last stub at the limit must not require extra space.
        g.retained = MAX_RETAINED;
        assert!(g.release(10));
        g.ingest(PUSHSTUB, &[11, 1])?;
        Ok(())
    }

    #[test]
    fn references_survive_late_pushes_and_stubs_but_do_not_cross_sessions() -> Result<()> {
        let mut g = Graph::default();
        define(
            &mut g,
            1,
            "Sooloos.Broker.Api.TrackLite",
            &[("Album", OBJECT), ("Disc", 10)],
        )?;
        g.ingest(3, &[77, 1, 1, 0x83, 0x74, 2, 1, 1, 0])?;
        assert!(g.pushed.is_none());
        let id = g.objects[&77].reference("Album").unwrap();
        assert_eq!(id, 500);
        assert!(g.get(id).is_none());
        g.pushed = Some(Vec::new());
        g.ingest(4, &[0x83, 0x74, 2])?;
        assert!(!g.objects[&id].loaded);
        define(&mut g, 2, "Album", &[("Title", 20)])?;
        g.ingest(5, b"\x83\x74\x02\x01\x04Blue\x00")?;
        g.ingest(4, &[0x83, 0x74, 2, 0])?;
        let album = g.of_type("Album").next().unwrap();
        assert!(album.loaded);
        assert_eq!(album.field("Title"), "Blue");
        g.ingest(5, &[77, 1, 2, 0, 0])?;
        assert!(g.objects[&77].field("Disc").is_null());
        assert_eq!(g.objects[&77].reference("Album"), Some(id));
        g.ingest(3, &[0x83, 0x74, 2, 0])?;
        assert_eq!(g.pushed.as_deref(), Some([500, 77, 500].as_slice()));

        let mut other = Graph::default();
        g.ingest(3, &[80, 2, 0])?;
        other.ingest(3, &[80, 2, 0])?;
        assert!(g.objects[&80].loaded); // declared but all defaults
        assert!(!other.objects[&80].loaded);
        assert!(other.get(id).is_none());
        Ok(())
    }

    #[test]
    fn inline_and_pushed_datalists_keep_their_own_boundaries() -> Result<()> {
        let mut g = Graph::default();
        define(&mut g, 20, "Sooloos.Broker.Api.DataList<string>", &[])?;
        define(
            &mut g,
            30,
            "AlbumLite",
            &[("Title", 20), ("Genres", OBJECT)],
        )?;
        g.ingest(3, b"\x28\x1e\x02\x01\x14\x06\x02\x04Jazz\x01\x04Blue\x00")?;
        let album = &g.objects[&40];
        assert_eq!(
            album.field("Genres"),
            &json!({"$type":"DataList<string>","$items":["Jazz"],"$count":-1})
        );
        assert_eq!(album.field("Title"), "Blue");
        g.ingest(3, b"\x29\x14\x02\x04Jazz\x03Pop")?;
        assert_eq!(g.objects[&41].field("$items"), &json!(["Jazz", "Pop"]));
        g.ingest(5, b"\x29\x14\x02\x01A\x03B")?;
        assert_eq!(g.objects[&41].field("$items"), &json!(["A"]));
        assert_eq!(g.objects[&41].field("$count"), -1);
        g.ingest(5, &[41, 20, 0])?;
        assert_eq!(g.objects[&41].field("$items"), &json!([]));
        assert_eq!(g.objects[&41].field("$count"), 0);
        Ok(())
    }

    #[test]
    fn query_page_events_are_not_rows_or_replacement_snapshots() -> Result<()> {
        let mut g = Graph::default();
        define(&mut g, 1, "VirtualAlbumLiteQuery", &[("Count", 0)])?;
        g.ingest(PUSHOBJ, &[10, 1, 1, 3, 0])?;
        g.pushed = Some(Vec::new());
        let page = [10, 0x81, 0x39, 0, 3, 20, 21, 22];
        // The declaration and callback can arrive before the RetainPage reply.
        assert!(g.ingest(2, &page).is_err());
        g.ingest(
            8,
            b"\x81\x39\x2eSooloos.Broker.Api.VirtualAlbumLiteQuery::Page",
        )?;
        g.ingest(2, &page)?;
        assert_eq!(g.objects[&10].field("Count"), 3);
        assert!(g.pushed.as_ref().unwrap().is_empty());
        assert!(g.ingest(2, &[10, 0x81]).is_err());
        assert!(g.ingest(8, b"\x02\x05cut").is_err());
        Ok(())
    }

    #[test]
    fn dictionary_push_is_a_counted_snapshot_not_sparse_members() -> Result<()> {
        let mut g = Graph::default();
        define(
            &mut g,
            1,
            "Sooloos.Broker.Api.DataDictionary<string, string>",
            &[],
        )?;
        g.ingest(PUSHOBJ, b"\x0a\x01\x02\x01A\x01B\x01X\x01Y")?;
        assert_eq!(
            g.objects[&10].field("$items"),
            &json!([["A", "B"], ["X", "Y"]])
        );
        // A truncated replacement must not erase the last complete snapshot.
        assert!(g.ingest(UPDATEOBJ, b"\x0a\x01\x01\x01A\x02B").is_err());
        assert!(g.ingest(UPDATEOBJ, b"\x0a\x01\x00\x00").is_err());
        assert_eq!(g.objects[&10].field("$count"), 2);
        g.ingest(UPDATEOBJ, b"\x0a\x01\x00")?;
        assert_eq!(g.objects[&10].field("$items"), &json!([]));
        Ok(())
    }

    #[test]
    fn enum_lists_are_not_refs_and_query_totals_are_not_page_lengths() -> Result<()> {
        let mut g = Graph::default();
        define(&mut g, 1, "DataList<Roon.Broker.Api.MediaSource>", &[])?;
        define(
            &mut g,
            2,
            "Roon.Broker.Api.VirtualQuery<Roon.Broker.Api.TrackLite>",
            &[],
        )?;
        define(&mut g, 3, "DataList<Roon.Broker.Api.TrackLite>", &[])?;
        g.ingest(3, &[10, 1, 3, 0, 1, 2])?;
        assert_eq!(g.objects[&10].field("$items"), &json!([0, 1, 2]));
        g.ingest(3, &[11, 2, 1, 0x87, 0x80, 0x80, 0x80, 0x7f, 0, 22])?;
        assert_eq!(g.objects[&11].field("$count"), 0x7000007f_i32);
        assert_eq!(g.objects[&11].field("$items"), &json!([{"$ref":22}]));
        g.ingest(3, &[12, 3, 2, 0, 22])?;
        assert_eq!(g.objects[&12].field("$items"), &json!([null,{"$ref":22}]));
        Ok(())
    }

    #[test]
    fn answers_require_exact_consumption_with_either_framing() -> Result<()> {
        let mut g = Graph::default();
        define(&mut g, 2, "Sooloos.Broker.Api.Link", &[("long X::Id", 1)])?;
        let prefixed = [10, 3, 0, 0x83, 0x74, 1, 2, 3, 1, 42, 0];
        let expected = [
            Value::Null,
            json!({"$ref":500}),
            json!({"$type":"Link","Id":42}),
        ];
        assert_eq!(g.list(&prefixed)?, expected);
        assert_eq!(g.list(&prefixed[1..])?, expected);
        assert!(g.list(&[0])?.is_empty());
        assert!(g.list(&[1, 0])?.is_empty()); // prefixed wins the ambiguity
        assert_eq!(g.list(&[1, 2])?, [json!({"$ref":2})]);
        assert_eq!(g.list(&[1, 1, 99, 2, 18, 19])?, [json!({"$inline":99})]);
        for invalid in [
            &[][..],
            &[0, 0],
            &[2, 3],
            &[1, 1, 2, 3, 1, 42],
            &[1, 1, 2, 4, 1, 42, 0, 7],
            &prefixed[..10],
        ] {
            assert!(g.list(invalid).is_err(), "{invalid:?}");
        }
        Ok(())
    }

    #[test]
    fn property_vectors_preserve_nulls_bytes_and_long_precision() -> Result<()> {
        let g = Graph::default();
        let null = [0x8f, 0xff, 0xff, 0xff, 0x7f];
        let max = [0x81, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f];
        let vectors: &[(u8, &[u8], Value)] = &[
            (0, &null, json!(-1)),
            (1, &max, json!(u64::MAX)),
            (2, &[1], json!(true)),
            (3, &[0xab; 16], json!("abababababababababababababababab")),
            (4, &[2, 0, 0xff], json!("00ff")),
            (5, &1.5_f64.to_le_bytes(), json!(1.5)),
            (6, &(-0.25_f32).to_le_bytes(), json!(-0.25)),
            (7, &[65], json!(65)),
            (8, &max, json!(u64::MAX)),
            (9, &[42], json!(42)),
            (10, &[0], Value::Null),
            (11, &[1, 9], json!(9)),
            (12, &[0], json!(false)),
            (12, &[1], json!(true)),
            (12, &[2], Value::Null),
            (13, &[0], Value::Null),
            (14, &null, Value::Null),
            (14, &[1, 0xfe], json!("fe")),
            (15, &[0], Value::Null),
            (16, &[0], Value::Null),
            (17, &[1, 65], json!(65)),
            (18, &[1, 3], json!(3)),
            (19, &[1, 4], json!(4)),
            (20, &null, Value::Null),
            (21, &[0], json!("")),
            (22, &[2, 1, 0xab], json!("01ab")),
            (23, &max, json!({"$ref":u64::MAX})),
            (24, &[1, 15], json!("0f")),
        ];
        for (ty, bytes, expected) in vectors {
            let mut r = Reader::new(bytes);
            assert_eq!(&g.read_value(&mut r, *ty)?, expected, "property {ty}");
            assert_eq!(r.remaining(), 0);
        }
        assert!(g.read_value(&mut Reader::new(&null), 24).is_err());
        assert!(g.read_value(&mut Reader::new(&[0; 15]), 3).is_err());
        assert!(g.read_value(&mut Reader::new(&[]), 25).is_err());
        Ok(())
    }

    #[test]
    fn invalid_schema_or_frame_cannot_reinterpret_a_live_object() -> Result<()> {
        let mut g = Graph::default();
        for bad in [
            &[1, 2, b'A'][..],
            &[1, 1, b'T', 1],
            &[1, 1, b'T', 1, 1, b'x', 25],
        ] {
            assert!(g.ingest(DEFTYPE, bad).is_err());
        }
        assert!(define(&mut g, 1, "Bad", &[("X::$ref", 1)]).is_err());
        assert!(define(&mut g, 1, "Bad", &[("X::A", 0), ("Y::A", 1)]).is_err());
        define(&mut g, 1, "Profile", &[("Id", 1)])?;
        g.ingest(3, &[10, 1, 1, 12, 0])?;
        g.pushed = Some(Vec::new());
        assert!(define(&mut g, 1, "Zone", &[("Id", 1)]).is_err());
        for bad in [
            &[0x80][..],
            &[10],
            &[10, 2, 0],
            &[10, 1, 2, 0],
            &[10, 1, 1, 60],
            &[10, 1, 1, 60, 0, 1],
        ] {
            assert!(g.ingest(5, bad).is_err(), "{bad:?}");
        }
        assert_eq!(g.objects[&10].field("Id"), 12);
        assert!(g.pushed.as_ref().unwrap().is_empty());
        Ok(())
    }

    #[test]
    fn nested_limits_are_not_downgraded_to_partial_updates() -> Result<()> {
        let mut g = Graph::default();
        define(&mut g, 1, "Node", &[("Next", OBJECT)])?;
        define(&mut g, 2, "DataList<Node>", &[])?;
        let mut value = vec![0];
        for _ in 0..=MAX_DEPTH {
            let body = Writer::new().flex(1).bytes(&value).flex(0).finish();
            value = Writer::new().long(1).int(1).blob(&body).finish();
        }
        let overdeep = Writer::new().long(10).flex(2).int(1).bytes(&value).finish();
        assert!(g.ingest(3, &overdeep).is_err());
        let huge = Writer::new()
            .long(10)
            .flex(2)
            .int(MAX_VALUES as i32 + 1)
            .finish();
        assert!(g.ingest(3, &huge).is_err());
        assert!(g.get(10).is_none());
        g.ingest(3, &[10, 1, 1, 20, 0])?;
        g.retained = MAX_RETAINED;
        // Replacing the same ref is still possible; growing the graph is not.
        g.ingest(5, &[10, 1, 1, 21, 0])?;
        assert!(g.ingest(3, &[11, 1, 0]).is_err());
        assert_eq!(g.objects[&10].reference("Next"), Some(21));
        g.pushed = Some(vec![10; MAX_OBJECTS]);
        assert!(g.ingest(5, &[10, 1, 1, 22, 0]).is_err());
        assert_eq!(g.objects[&10].reference("Next"), Some(21));
        Ok(())
    }
}
