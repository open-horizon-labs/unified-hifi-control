//! The Core publishes ParametricEqualizerItem.Spec once per connection. Never
//! use the long-lived connection's bands to construct a whole-spec write.
use super::{
    dsp::{locate, Binding},
    follow, loaded, tenths, Graph, Handle, Method, Object, Reader, Session, Writer,
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq)]
pub struct BandChange {
    /// MUSE band numbers start at one.
    pub band: u16,
    pub setting: BandSetting,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BandSetting {
    GainDb(f64),
    FrequencyHz(u16),
    Q(f64),
    Enabled(bool),
}

struct Controls {
    label: &'static str,
    gain: bool,
    q: bool,
}

fn controls(b: &Value) -> Option<Controls> {
    let (label, gain, q) = match b["Type"].as_str()? {
        "low_shelf" => ("Low shelf", true, true),
        "high_shelf" => ("High shelf", true, true),
        "equalize_frequency" => ("Peak/dip", true, true),
        "band_stop" => ("Band stop", false, true),
        "high_pass" => ("High pass", false, false),
        "low_pass" => ("Low pass", false, false),
        _ => return None,
    };
    Some(Controls { label, gain, q })
}

fn view(item: Handle, spec: &Value) -> Value {
    let bands: Vec<_> = spec["Bands"].as_array().into_iter().flatten().enumerate().map(|(i,b)| {
        if b.is_null() { return json!({"n":i+1,"empty":true}); }
        let c = controls(b);
        json!({"n":i+1,"type":b["Type"],"label":c.as_ref().map_or("Band",|c|c.label),
            "frequency":b["Frequency"],"gain":b["GainDb"].as_f64().unwrap_or(0.0),"q":b["Q"],"order":b["Order"],"on":b["IsEnabled"]==true,
            "can":{"gain":c.as_ref().is_some_and(|c|c.gain),"q":c.as_ref().is_some_and(|c|c.q),"frequency":c.is_some(),"on":c.is_some()}})
    }).collect();
    json!({"handle":item,"gain":spec["GainDb"].as_f64().unwrap_or(0.0),"bands":bands})
}

fn part<'a>(s: &'a Session, id: &str, binding: &Binding) -> Result<&'a Object> {
    follow(&s.graph, binding.checked(s, id)?, "ParametricEqualizer")
        .filter(|p| p.kind == "ParametricEqualizerItem")
        .context("Item has no loaded parametric EQ")
}

async fn fresh(s: &mut Session, id: &str, binding: &Binding, oid: u64) -> Result<Session> {
    tokio::time::timeout(Duration::from_secs(20), async {
        let mut r = s.fresh().await?;
        binding.fresh(&mut r, id).await?;
        r.wait_for(6000, |g| {
            loaded(g, oid)
                .filter(|p| p.kind == "ParametricEqualizerItem" && !p.field("Spec").is_null())
                .map(|_| ())
        })
        .await?;
        ensure!(
            part(&r, id, binding)?.oid == oid,
            "Parametric EQ changed during read"
        );
        Ok(r)
    })
    .await
    .context("Fresh EQ read timed out")?
}

pub(super) async fn read(s: &mut Session, id: &str, item: Handle) -> Result<Value> {
    let binding = locate(s, id, item).await?;
    let oid = part(s, id, &binding)?.oid;
    let r = fresh(s, id, &binding, oid).await?;
    let p = part(&r, id, &binding)?;
    let schema = Schema::load(&r.graph, p)?;
    let spec = schema.normalize(&r.graph, p.field("Spec"))?;
    Ok(json!({"item":view(item,&spec)}))
}

impl BandChange {
    fn index(&self) -> Result<usize> {
        Ok(usize::from(
            self.band
                .checked_sub(1)
                .context("Band numbers start at one")?,
        ))
    }

    fn edit(&self, spec: &mut Value) -> Result<()> {
        let b = spec["Bands"]
            .get_mut(self.index()?)
            .context("Band not in this EQ")?;
        let can = controls(b).context("Empty or unknown EQ band")?;
        match self.setting {
            BandSetting::GainDb(v) => {
                ensure!(can.gain, "This band has no adjustable gain");
                ensure!(
                    tenths(v, -24.0, 24.0),
                    "Band gain must be −24–24 dB, step 0.1"
                );
                b["GainDb"] = json!(v);
            }
            BandSetting::FrequencyHz(v) => {
                ensure!((20..=20000).contains(&v), "Frequency must be 20–20000 Hz");
                b["Frequency"] = json!(f64::from(v));
            }
            BandSetting::Q(v) => {
                ensure!(can.q, "This band has no adjustable Q");
                ensure!(tenths(v, 0.1, 10.0), "Q must be 0.1–10, step 0.1");
                b["Q"] = json!(v);
            }
            BandSetting::Enabled(on) => b["IsEnabled"] = json!(on),
        }
        Ok(())
    }

    fn shown(&self, spec: &Value) -> bool {
        let Ok(i) = self.index() else {
            return false;
        };
        let b = &spec["Bands"][i];
        let Some(can) = controls(b) else {
            return false;
        };
        match self.setting {
            BandSetting::GainDb(v) => {
                can.gain && (b["GainDb"].as_f64().unwrap_or(0.0) - v).abs() < 0.05
            }
            BandSetting::FrequencyHz(v) => b["Frequency"]
                .as_f64()
                .is_some_and(|x| (x - f64::from(v)).abs() < 0.5),
            BandSetting::Q(v) => can.q && b["Q"].as_f64().is_some_and(|x| (x - v).abs() < 0.05),
            BandSetting::Enabled(v) => (b["IsEnabled"] == true) == v,
        }
    }

    pub(super) async fn apply(
        &self,
        s: &mut Session,
        id: &str,
        item: Handle,
        save: Option<bool>,
    ) -> Result<Value> {
        self.index()?;
        let binding = locate(s, id, item).await?;
        let oid = part(s, id, &binding)?.oid;
        let (mut args, save) = {
            let r = fresh(s, id, &binding, oid).await?;
            let p = part(&r, id, &binding)?;
            let schema = Schema::load(&r.graph, p)?;
            let mut spec = schema.normalize(&r.graph, p.field("Spec"))?;
            let before = save.is_none().then(|| view(item, &spec));
            self.edit(&mut spec)?;
            let main = Schema::load(&s.graph, part(s, id, &binding)?)?;
            ensure!(
                schema.matches(&main),
                "EQ declarations differ across connections"
            );
            if let BandSetting::FrequencyHz(hz) = self.setting {
                if matches!(schema.band.member("Frequency")?.1, 0 | 10) {
                    spec["Bands"][self.index()?]["Frequency"] = json!(hz);
                }
            }
            let Some(save) = save else {
                schema.encode(&r.graph, &spec, None)?;
                return Ok(json!({"status":"preview","before":before,"after":view(item,&spec)}));
            };
            (schema.encode(&r.graph, &spec, Some(s))?, save)
        };
        // The session worker serializes the entire read/modify/read sequence.
        ensure!(
            part(s, id, &binding)?.oid == oid,
            "Parametric EQ changed before write"
        );
        args.push(u8::from(save));
        s.call(oid, Method::DspPeqSpec, args).await?;
        let r = fresh(s, id, &binding, oid)
            .await
            .context("SetSpec accepted but fresh read failed")?;
        let p = part(&r, id, &binding)?;
        let after = Schema::load(&r.graph, p)?.normalize(&r.graph, p.field("Spec"))?;
        ensure!(
            self.shown(&after),
            "SetSpec accepted but not observed in fresh EQ"
        );
        Ok(json!({"status":"confirmed","item":view(item,&after)}))
    }
}

// Look up the exact namespace, not the first short-name match. Inline graph
// values use short keys, so declarations with ambiguous keys are unusable.
#[derive(Clone, Copy)]
struct Decl<'a> {
    id: u32,
    name: &'a str,
    members: &'a [(String, u8)],
}
struct Schema<'a> {
    spec: Decl<'a>,
    band: Decl<'a>,
}

fn short(full: &str) -> Result<&str> {
    full.rsplit_once("::")
        .map(|(_, k)| k)
        .context("Invalid EQ member name")
}

impl<'a> Decl<'a> {
    fn find(g: &'a Graph, name: &str) -> Result<Self> {
        let mut defs = g.types.iter().filter(|(_, d)| d.name == name);
        let (&id, d) = defs.next().context("Core did not declare EQ type")?;
        ensure!(defs.next().is_none(), "Ambiguous EQ declaration");
        let mut keys = std::collections::HashSet::new();
        for (full, _) in &d.members {
            let key = short(full)?;
            ensure!(
                !key.is_empty() && !key.starts_with('$') && keys.insert(key),
                "Ambiguous EQ member"
            );
        }
        Ok(Self {
            id,
            name: &d.name,
            members: &d.members,
        })
    }

    fn member(self, key: &str) -> Result<(usize, u8)> {
        self.members
            .iter()
            .enumerate()
            .find_map(|(i, (full, ty))| (short(full).ok()? == key).then_some((i + 1, *ty)))
            .context("Undeclared EQ member")
    }

    fn pack(self, fields: &[(&str, Vec<u8>)], session: Option<&mut Session>) -> Result<Vec<u8>> {
        if let Some(s) = session {
            let members: Vec<_> = self
                .members
                .iter()
                .map(|(name, ty)| (name.as_str(), *ty))
                .collect();
            return s.inline_type(self.name, &members, fields);
        }
        let mut body = Writer::new();
        for (key, v) in fields {
            body.flex(self.member(key)?.0.try_into()?).bytes(v);
        }
        let body = body.flex(0).finish();
        Ok(Writer::new().long(1).flex(self.id).blob(&body).finish())
    }
}

// Only scalar values whose encoding is known can be preserved in a spec.
// In particular, never forward another object's reference as a band.
fn scalar(ty: u8, v: &Value) -> Result<Vec<u8>> {
    let mut w = Writer::new();
    let number = || {
        v.as_f64()
            .filter(|x| x.is_finite())
            .context("Invalid EQ number")
    };
    let integer = || -> Result<i32> { Ok(v.as_i64().context("Invalid EQ integer")?.try_into()?) };
    match ty {
        0 | 7 | 9 => {
            w.int(integer()?);
        }
        2 => {
            w.bool(v.as_bool().context("Invalid EQ flag")?);
        }
        5 => {
            w.double(number()?);
        }
        10 | 19 => {
            w.bool(!v.is_null());
            if !v.is_null() {
                w.int(integer()?);
            }
        }
        15 => {
            w.bool(!v.is_null());
            if !v.is_null() {
                w.double(number()?);
            }
        }
        20 if v.is_null() => {
            w.int(-1);
        }
        20 => {
            w.string(v.as_str().context("Invalid EQ text")?);
        }
        23 if v.is_null() => {
            w.long(0);
        }
        _ => bail!("Unsupported EQ member encoding"),
    }
    Ok(w.finish())
}

fn inline_id(bytes: &[u8]) -> Result<u32> {
    let mut r = Reader::new(bytes);
    ensure!(r.long()? == 1, "Expected an inline EQ value");
    r.flex()
}

impl<'a> Schema<'a> {
    fn load(g: &'a Graph, part: &Object) -> Result<Self> {
        let def = g
            .types
            .get(&part.type_id)
            .context("Missing EQ item declaration")?;
        let prefix = def
            .name
            .strip_suffix("ParametricEqualizerItem")
            .context("Invalid EQ part type")?;
        ensure!(
            matches!(prefix, "Sooloos.Broker.Api." | "Roon.Broker.Api."),
            "Unknown EQ namespace"
        );
        let spec = Decl::find(g, &format!("{prefix}ParametricEqualizerSpec"))?;
        let band = Decl::find(g, &format!("{prefix}ParametricEqualizerBand"))?;
        let (index, ty) = spec.member("Bands")?;
        ensure!(
            matches!(ty, 21 | 24)
                && spec.members[index - 1]
                    .0
                    .starts_with(&format!("System.Collections.Generic.IList<{}> ", band.name)),
            "Invalid EQ band list declaration"
        );
        Ok(Self { spec, band })
    }

    fn matches(&self, other: &Self) -> bool {
        self.spec.name == other.spec.name
            && self.spec.members == other.spec.members
            && self.band.name == other.band.name
            && self.band.members == other.band.members
    }

    fn normalize(&self, g: &Graph, raw: &Value) -> Result<Value> {
        ensure!(
            raw["$type"] == "ParametricEqualizerSpec",
            "Missing inline EQ spec"
        );
        let mut fields = Map::new();
        for (key, v) in raw.as_object().context("Invalid EQ spec")? {
            if key == "$type" {
                continue;
            }
            let (_, ty) = self.spec.member(key)?;
            let value = if key == "Bands" {
                let bytes = hex::decode(v.as_str().context("Invalid EQ band list")?)?;
                self.bands(g, &bytes, self.band.id)?
            } else {
                scalar(ty, v)?;
                v.clone()
            };
            fields.insert(key.clone(), value);
        }
        Ok(Value::Object(fields))
    }

    fn bands(&self, g: &Graph, bytes: &[u8], id: u32) -> Result<Value> {
        let mut r = Reader::new(bytes);
        let n = usize::try_from(r.int()?)?;
        ensure!(n <= r.remaining() && n <= 1024, "Invalid EQ band count");
        let mut bands = Vec::with_capacity(n);
        // Preserve received sparse order for this byte-for-byte completeness
        // check. It need not be declaration order (or JSON key order).
        let mut check = Writer::new();
        check.flex(n.try_into()?);
        for _ in 0..n {
            let marker = r.long()?;
            if marker == 0 {
                check.long(0);
                bands.push(Value::Null);
                continue;
            }
            ensure!(
                marker == 1 && r.flex()? == id,
                "Unexpected EQ band reference or type"
            );
            let body = r.blob()?.context("Null EQ band body")?;
            let (band, encoded) = self.decode_body(g, body, self.band, None)?;
            check.long(1).flex(id).blob(&encoded);
            bands.push(band);
        }
        ensure!(
            check.finish() == bytes,
            "Incomplete or noncanonical EQ band list"
        );
        Ok(Value::Array(bands))
    }

    // A structural readback, including all sparse members, under the type ids
    // actually used by inline_type. The outbound and inbound ids can differ.
    fn decode_body(
        &self,
        g: &Graph,
        body: &[u8],
        decl: Decl<'_>,
        band_id: Option<u32>,
    ) -> Result<(Value, Vec<u8>)> {
        let mut r = Reader::new(body);
        let mut fields = Map::new();
        let mut check = Writer::new();
        loop {
            let index = r.flex()?;
            check.flex(index);
            if index == 0 {
                break;
            }
            let (full, ty) = decl
                .members
                .get(index as usize - 1)
                .context("Undeclared sparse EQ field")?;
            let key = short(full)?;
            let value = if key == "Bands" {
                let bytes = r.blob()?.context("Missing EQ bands")?;
                check.blob(bytes);
                self.bands(g, bytes, band_id.context("Nested band list")?)?
            } else {
                let v = g.read_value(&mut r, *ty)?;
                check.bytes(&scalar(*ty, &v)?);
                v
            };
            ensure!(
                fields.insert(key.to_owned(), value).is_none(),
                "Repeated EQ member"
            );
        }
        ensure!(r.remaining() == 0, "Trailing EQ member bytes");
        Ok((Value::Object(fields), check.finish()))
    }

    fn encode(
        &self,
        g: &Graph,
        spec: &Value,
        mut session: Option<&mut Session>,
    ) -> Result<Vec<u8>> {
        let mut fields = Vec::new();
        let mut band_id = None;
        for (key, v) in spec.as_object().context("Missing EQ spec")? {
            let (_, ty) = self.spec.member(key)?;
            let bytes = if key == "Bands" {
                let bands = v.as_array().context("Missing EQ band list")?;
                let mut list = Writer::new();
                list.flex(bands.len().try_into()?);
                for b in bands {
                    if b.is_null() {
                        list.long(0);
                        continue;
                    }
                    let mut values = Vec::new();
                    for (member, x) in b.as_object().context("Invalid EQ band")? {
                        values.push((member.as_str(), scalar(self.band.member(member)?.1, x)?));
                    }
                    let bytes = self.band.pack(&values, session.as_deref_mut())?;
                    let id = inline_id(&bytes)?;
                    ensure!(
                        *band_id.get_or_insert(id) == id,
                        "Inconsistent band type ids"
                    );
                    list.bytes(&bytes);
                }
                Writer::new().blob(&list.finish()).finish()
            } else {
                scalar(ty, v)?
            };
            fields.push((key.as_str(), bytes));
        }
        let bytes = self.spec.pack(&fields, session)?;
        let mut r = Reader::new(&bytes);
        ensure!(
            r.long()? == 1 && Some(r.flex()?) != band_id,
            "Invalid EQ spec type"
        );
        let body = r.blob()?.context("Missing EQ spec body")?;
        let (decoded, check) = self.decode_body(g, body, self.spec, band_id)?;
        ensure!(
            r.remaining() == 0 && check == body && decoded == *spec,
            "EQ did not round-trip; not sent"
        );
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_band_only_and_type_specific_limits() {
        let mut spec = json!({"GainDb":-3.1,"Bands":[{"Type":"low_shelf","GainDb":-6.0},{"Type":"band_stop","Q":3.3,"GainDb":-3.6},{"Type":"high_pass","Order":1},null]});
        let change = |band, setting| BandChange { band, setting };
        use BandSetting::*;
        for invalid in [
            change(0, Enabled(true)),
            change(4, Enabled(true)),
            change(2, GainDb(2.0)),
            change(3, Q(1.0)),
            change(1, GainDb(-11.05)),
            change(1, GainDb(24.1)),
            change(2, Q(0.0)),
            change(2, Q(10.1)),
            change(1, FrequencyHz(19)),
            change(1, FrequencyHz(20001)),
        ] {
            assert!(invalid.edit(&mut spec).is_err());
        }
        assert!(change(3, Enabled(false)).shown(&spec));
        change(2, Q(3.4)).edit(&mut spec).unwrap();
        assert_eq!(
            spec,
            json!({"GainDb":-3.1,"Bands":[{"Type":"low_shelf","GainDb":-6.0},{"Type":"band_stop","Q":3.4,"GainDb":-3.6},{"Type":"high_pass","Order":1},null]})
        );
        assert!(!change(2, Q(3.3)).shown(&spec));
    }

    #[test]
    fn sparse_bands_keep_non_declaration_order_and_reject_short_reads() {
        let g = Graph::default();
        let spec = [
            ("double Spec::GainDb".into(), 5),
            ("IList<Band> Spec::Bands".into(), 24),
        ];
        let band = [
            ("string Band::Type".into(), 20),
            ("bool Band::IsEnabled".into(), 2),
        ];
        let schema = Schema {
            spec: Decl {
                id: 60,
                name: "Spec",
                members: &spec,
            },
            band: Decl {
                id: 61,
                name: "Band",
                members: &band,
            },
        };
        // One inline band, enabled sent before type, then a null slot.
        let bytes = b"\x02\x01\x3d\x0e\x02\x01\x01\x09low_shelf\x00\x00";
        let raw =
            json!({"$type":"ParametricEqualizerSpec","GainDb":-3.1,"Bands":hex::encode(bytes)});
        let mut data = schema.normalize(&g, &raw).unwrap();
        assert_eq!(
            data["Bands"],
            json!([{"Type":"low_shelf","IsEnabled":true},null])
        );
        BandChange {
            band: 1,
            setting: BandSetting::Enabled(false),
        }
        .edit(&mut data)
        .unwrap();
        let encoded = schema.encode(&g, &data, None).unwrap();
        let mut r = Reader::new(&encoded);
        assert_eq!((r.long().unwrap(), r.flex().unwrap()), (1, 60));
        let (back, _) = schema
            .decode_body(&g, r.blob().unwrap().unwrap(), schema.spec, Some(61))
            .unwrap();
        assert_eq!(
            back,
            json!({"GainDb":-3.1,"Bands":[{"Type":"low_shelf","IsEnabled":false},null]})
        );
        assert!(schema.bands(&g, &bytes[..bytes.len() - 1], 61).is_err());
        assert!(schema.bands(&g, bytes, 62).is_err());
        assert!(schema.bands(&g, &[1, 1, 61, 2, 9, 0], 61).is_err());
        assert!(schema.bands(&g, &[1, 1, 61, 2, 0, 0], 61).is_err());
        assert!(schema.bands(&g, &[1, 9], 61).is_err());
    }
}
