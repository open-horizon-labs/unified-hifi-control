//! A MUSE item belongs to a specific output's GetDspConfig result. A valid
//! handle by itself is never enough authority to change an item or rule.
use super::{
    follow, loaded, tenths, Graph, Handle, Method, Object, Reader, Session, Writer, OBJECT, WAIT_MS,
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};

const LISTS: [&str; 3] = ["BeforeItems", "Items", "AfterItems"];
const PARTS: [(&str, &str); 12] = [
    ("HeadroomAdjustment", "Headroom management"),
    ("SampleRateConversion", "Sample rate conversion"),
    ("BS2B", "Crossfeed"),
    ("ParametricEqualizer", "Parametric EQ"),
    ("PEQ", "Procedural EQ"),
    ("OpenHeadphoneDatabase", "Headphone EQ"),
    ("Convolution", "Convolution"),
    ("SpeakerSetup", "Speaker setup"),
    ("AudezePresets", "Audeze presets"),
    ("AudezeSpatializer", "Audeze spatializer"),
    ("Radiance", "Radiance"),
    ("SonarworksSR", "Sonarworks"),
];

#[derive(Clone, Debug, PartialEq)]
pub enum DspSetting {
    Enabled(bool),
    HeadroomGainDb(f64),
    ClippingIndicator(bool),
    CrossfeedPreset(String),
    CrossfeedCutHz(i32),
    CrossfeedFeedDb(f64),
    SrcMode(String),
    SrcFilter(String),
    DsdToPcmFilter(String),
    /// None restores the input's own rate.
    SrcRule {
        rule: Handle,
        output_hz: Option<i32>,
    },
}

async fn info(s: &mut Session, common: u64) -> Result<Value> {
    let payload = s.call(common, Method::ConfigInfo, vec![]).await?;
    let mut r = Reader::new(&payload);
    let v = s.graph.read_value(&mut r, OBJECT)?;
    ensure!(r.remaining() == 0, "Trailing device configuration bytes");
    if let Some(oid) = v["$ref"].as_u64() {
        s.loaded(oid).await?;
        ensure!(
            loaded(&s.graph, oid).is_some_and(|o| o.kind == "AudioDeviceCommonConfigInfo"),
            "Invalid configuration object"
        );
    } else {
        ensure!(
            v.is_null() || v["$type"] == "AudioDeviceCommonConfigInfo",
            "Invalid configuration value"
        );
    }
    s.view(&v, 3)
}

async fn config(s: &mut Session, common: u64) -> Result<u64> {
    ensure!(
        loaded(&s.graph, common).is_some_and(|o| o.kind == "AudioDeviceCommonConfig"),
        "Device settings unavailable"
    );
    let id = s.object_call(common, Method::DspConfig, vec![]).await?;
    ensure!(
        loaded(&s.graph, id).is_some_and(|o| o.kind == "DspConfig"),
        "Not a DSP configuration"
    );
    Ok(id)
}

// Include disabled and unzoned devices, not only the ones playing now. The
// detailed config includes presets and parts beyond the editable controls.
pub(super) async fn devices(s: &mut Session) -> Result<Value> {
    let mut devices: Vec<_> = s
        .graph
        .objects
        .values()
        .filter(|d| d.loaded && d.kind.ends_with("AudioDevice"))
        .map(|d| d.oid)
        .collect();
    devices.sort_unstable();
    let mut rows = Vec::new();
    for &oid in devices.iter().take(20) {
        let d = loaded(&s.graph, oid).context("Audio device disappeared")?;
        let mut row = json!({"device":d.field("Name"),"type":d.kind,"details":s.describe(oid,1)?});
        if let Some(common) = d.reference("CommonConfig") {
            if !current_common(&s.graph, oid, common) {
                row["error"] = json!("Device settings not loaded");
            } else {
                row["config"] = s.describe(common, 1)?;
                row["configInfo"] = match info(s, common).await {
                    Ok(v) => v,
                    Err(_) => json!({"error":"Could not read device configuration"}),
                };
                ensure!(
                    current_common(&s.graph, oid, common),
                    "Device changed during configuration read"
                );
                row["dsp"] = match read_config(s, common).await {
                    Ok(id) => s.describe(id, 4)?,
                    Err(_) => json!({"error":"Could not read complete DSP configuration"}),
                };
            }
        }
        rows.push(row);
    }
    Ok(json!({"devices":rows,"more":devices.len().saturating_sub(20)}))
}

fn current_common(g: &Graph, device: u64, common: u64) -> bool {
    loaded(g, device)
        .filter(|d| d.kind.ends_with("AudioDevice"))
        .and_then(|d| follow(g, d, "CommonConfig"))
        .is_some_and(|c| c.oid == common && c.kind == "AudioDeviceCommonConfig")
}

fn list<'a>(g: &'a Graph, o: &Object, key: &str) -> Option<&'a [Value]> {
    let l = follow(g, o, key)?;
    let items = l.field("$items").as_array()?;
    (l.field("$count") == items.len()).then_some(items)
}

fn member<'a>(g: &'a Graph, v: &Value, kind: &str) -> Option<&'a Object> {
    loaded(g, v["$ref"].as_u64()?).filter(|x| x.kind == kind)
}

// Validate every list before using even the first item. Missing list fields
// mean empty sections, but a named list that has not arrived is incomplete.
fn items(g: &Graph, id: u64) -> Option<impl Iterator<Item = &Object>> {
    let cfg = loaded(g, id).filter(|o| o.kind == "DspConfig")?;
    let mut lists: [&[Value]; 3] = [&[]; 3];
    for (key, slot) in LISTS.iter().zip(&mut lists) {
        if !cfg.field(key).is_null() {
            *slot = list(g, cfg, key)?;
        }
    }
    let all = lists
        .into_iter()
        .flatten()
        .map(move |x| member(g, x, "DspConfigItem"));
    if all.clone().any(|o| o.is_none()) {
        return None;
    }
    Some(all.flatten())
}

async fn read_config(s: &mut Session, common: u64) -> Result<u64> {
    let cfg = config(s, common).await?;
    // A list can precede the parts carrying settings. Give pending pushes
    // a turn, but an item can be switched without ever receiving its part.
    let pending = s
        .wait_for(1500, |g| {
            let mut all = items(g, cfg)?;
            Some(all.any(|item| {
                PARTS.iter().any(|(key, _)| {
                    item.reference(key)
                        .is_some_and(|oid| loaded(g, oid).is_none())
                })
            }))
        })
        .await
        .context("Incomplete DSP item list")?;
    if pending {
        s.settle(100).await?;
    }
    Ok(cfg)
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Output {
    zone: u64,
    endpoint: u64,
    device: u64,
    common: u64,
}

fn output(g: &Graph, zone: u64, endpoint: u64) -> Result<Option<Output>> {
    let e = loaded(g, endpoint)
        .filter(|o| o.kind == "Endpoint" && o.reference("Zone") == Some(zone))
        .context("Output is not in the zone")?;
    if e.field("Device").is_null() {
        return Ok(None);
    }
    let d = follow(g, e, "Device").context("Output device not loaded")?;
    if d.field("CommonConfig").is_null() {
        return Ok(None);
    }
    let common = d
        .reference("CommonConfig")
        .context("Missing device configuration reference")?;
    ensure!(
        current_common(g, d.oid, common),
        "Output settings not loaded"
    );
    Ok(Some(Output {
        zone,
        endpoint,
        device: d.oid,
        common,
    }))
}

fn endpoints(g: &Graph, zone: u64) -> Vec<u64> {
    let mut ids: Vec<_> = g
        .of_type("Endpoint")
        .filter(|o| o.loaded && o.reference("Zone") == Some(zone))
        .map(|o| o.oid)
        .collect();
    ids.sort_unstable();
    ids
}

pub(super) async fn read(s: &mut Session, id: &str) -> Result<Value> {
    let zone = s.zone(id)?;
    let endpoints = endpoints(&s.graph, zone);
    let mut outputs = Vec::new();
    for &oid in endpoints.iter().take(8) {
        ensure!(s.zone(id)? == zone, "Zone replaced during DSP read");
        let e = loaded(&s.graph, oid).context("Output disappeared")?;
        let mut row = json!({"output":e.field("Name"),"id":e.field("EndpointId")});
        match output(&s.graph, zone, oid) {
            Ok(None) => row["items"] = json!([]),
            Err(_) => row["why"] = json!("Output or settings not loaded"),
            Ok(Some(out)) => match read_config(s, out.common).await {
                Ok(cfg) => {
                    ensure!(
                        output(&s.graph, zone, oid)? == Some(out),
                        "Output changed during DSP read"
                    );
                    let all = items(&s.graph, cfg).context("Incomplete DSP configuration")?;
                    row["items"] = Value::Array(all.map(|i| item_view(s, i)).collect());
                }
                Err(_) => row["why"] = json!("Could not read complete DSP configuration"),
            },
        }
        outputs.push(row);
    }
    ensure!(s.zone(id)? == zone, "Zone replaced during DSP read");
    Ok(json!({"zone_id":id,"outputs":outputs,"more":endpoints.len().saturating_sub(8)}))
}

pub(super) struct Binding {
    output: Output,
    config: u64,
    item: u64,
}

impl Binding {
    pub(super) fn current<'a>(&self, g: &'a Graph) -> Option<&'a Object> {
        let out = self.output;
        if output(g, out.zone, out.endpoint).ok()?? != out {
            return None;
        }
        items(g, self.config)?.find(|x| x.oid == self.item)
    }

    pub(super) fn checked<'a>(&self, s: &'a Session, id: &str) -> Result<&'a Object> {
        ensure!(
            s.zone(id)? == self.output.zone,
            "Zone replaced during DSP operation"
        );
        self.current(&s.graph)
            .context("DSP item no longer belongs to this output")
    }

    // The Core uses stable object numbers across simultaneous connections.
    // Re-establish the complete ownership chain on the fresh graph before
    // using any of them; never resolve a handle from the original session here.
    pub(super) async fn fresh(&self, s: &mut Session, id: &str) -> Result<()> {
        let out = self.output;
        let zone = s.zone(id)?;
        ensure!(zone == out.zone, "Zone changed before EQ read");
        s.wait_for(6000, |g| {
            (output(g, zone, out.endpoint).ok()?? == out).then_some(())
        })
        .await?;
        ensure!(s.zone(id)? == zone, "Zone replaced before EQ read");
        let cfg = read_config(s, out.common).await?;
        ensure!(
            cfg == self.config,
            "DSP configuration changed before EQ read"
        );
        self.checked(s, id)?;
        Ok(())
    }
}

pub(super) async fn locate(s: &mut Session, id: &str, handle: Handle) -> Result<Binding> {
    let item = s.resolve(handle, &["DspConfigItem"])?;
    let zone = s.zone(id)?;
    for oid in endpoints(&s.graph, zone).into_iter().take(8) {
        ensure!(s.zone(id)? == zone, "Zone replaced during DSP lookup");
        let Ok(Some(output)) = output(&s.graph, zone, oid) else {
            continue;
        };
        // Other outputs can be present but have no readable DSP.
        let Ok(config) = read_config(s, output.common).await else {
            continue;
        };
        let binding = Binding {
            output,
            config,
            item,
        };
        if binding.current(&s.graph).is_some() {
            binding.checked(s, id)?;
            return Ok(binding);
        }
    }
    bail!("DSP item does not belong to a current output of this zone")
}

fn choices(g: &Graph, o: &Object, key: &str, selected: &str) -> Vec<Value> {
    let mut values: Vec<_> = list(g, o, key)
        .unwrap_or_default()
        .iter()
        .filter(|v| v.is_string() || v.is_number())
        .cloned()
        .collect();
    let current = o.field(selected);
    if (current.is_string() || current.is_number()) && !values.contains(current) {
        values.push(current.clone());
    }
    values
}

fn rules<'a>(g: &'a Graph, src: &Object) -> Option<impl Iterator<Item = &'a Object>> {
    if src.field("SupportsSampleRateConversionRules") != true {
        return None;
    }
    let rules = list(g, src, "SampleRateConversionRules")?
        .iter()
        .map(move |x| member(g, x, "SampleRateConversionRule"));
    if rules.clone().any(|o| o.is_none()) {
        return None;
    }
    Some(rules.flatten())
}

fn item_view(s: &Session, item: &Object) -> Value {
    let g = &s.graph;
    let part = PARTS.iter().find(|(k, _)| !item.field(k).is_null());
    let name = part
        .map(|(_, n)| *n)
        .or_else(|| {
            item.fields
                .keys()
                .find(|k| {
                    !matches!(
                        k.as_str(),
                        "SupportsSetEnabled" | "SupportsRemove" | "IsEnabled"
                    ) && !k.starts_with('$')
                })
                .map(String::as_str)
        })
        .unwrap_or("DSP item");
    let mut view = json!({"handle":s.handle(item.oid),"name":name,"on":item.field("IsEnabled")==true,"can":item.field("SupportsSetEnabled")==true});
    let Some(o) = part.and_then(|(key, _)| follow(g, item, key)) else {
        return view;
    };
    let flag = |key| o.field(key) == true;
    let num = |key| o.field(key).as_f64().unwrap_or(0.0);
    view["settings"] = match o.kind.as_str() {
        "HeadroomAdjustmentItem" => {
            json!({"kind":"headroom","gain":num("GainDb"),"min":o.field("MinGainDb").as_f64().unwrap_or(-30.0),"max":0,
            "canGain":flag("SupportsGainDb"),"clipping":flag("ClippingIndicator"),"canClipping":flag("SupportsClippingIndicator")})
        }
        "BS2BItem" => {
            json!({"kind":"crossfeed","preset":o.field("Preset"),"presets":choices(g,o,"SupportedPresets","Preset"),"canPreset":flag("SupportsPreset"),
            "cut":num("CutFrequency"),"cutMin":num("MinCutFrequency"),"cutMax":num("MaxCutFrequency"),"canCut":flag("SupportsCutFrequency"),
            "feed":num("FeedLevelDb"),"feedMin":num("MinFeedLevelDb"),"feedMax":num("MaxFeedLevelDb"),"canFeed":flag("SupportsFeedLevelDb")})
        }
        "ParametricEqualizerItem" => json!({"kind":"peq"}),
        "SampleRateConversionItem" => {
            let all = rules(g, o);
            let complete = all.is_some();
            let rows: Vec<_> = all.into_iter().flatten().map(|r| json!({"handle":s.handle(r.oid),"input":r.field("InputSampleRate"),"output":r.field("OutputSampleRate"),
                "outputs":choices(g,r,"SupportedOutputSampleRates","OutputSampleRate")})).collect();
            json!({"kind":"src","mode":o.field("SampleRateConversionMode"),"modes":choices(g,o,"SupportedSampleRateConversionModes","SampleRateConversionMode"),
                "canMode":flag("SupportsSampleRateConversionMode"),"filter":o.field("SRCFilterType"),"filters":choices(g,o,"SupportedSRCFilterType","SRCFilterType"),
                "canFilter":flag("SupportsSRCFilterType"),"dsdToPcm":o.field("DsdToPcmFilter"),"dsdToPcms":choices(g,o,"SupportedDsdToPcmFilterValues","DsdToPcmFilter"),
                "canDsdToPcm":flag("SupportsDsdToPcmFilter"),"canRules":flag("SupportsSampleRateConversionRules"),"rulesComplete":complete,"rules":rows})
        }
        _ => return view,
    };
    view
}

fn rate_args(hz: Option<i32>) -> Vec<u8> {
    let mut w = Writer::new();
    w.bool(hz.is_some());
    if let Some(n) = hz {
        w.int(n);
    }
    w.finish()
}

impl DspSetting {
    fn target<'a>(&self, g: &'a Graph, item: &'a Object) -> Option<&'a Object> {
        let (member, kind) = match self {
            Self::Enabled(_) => return Some(item),
            Self::HeadroomGainDb(_) | Self::ClippingIndicator(_) => {
                ("HeadroomAdjustment", "HeadroomAdjustmentItem")
            }
            Self::CrossfeedPreset(_) | Self::CrossfeedCutHz(_) | Self::CrossfeedFeedDb(_) => {
                ("BS2B", "BS2BItem")
            }
            Self::SrcMode(_)
            | Self::SrcFilter(_)
            | Self::DsdToPcmFilter(_)
            | Self::SrcRule { .. } => ("SampleRateConversion", "SampleRateConversionItem"),
        };
        let o = follow(g, item, member).filter(|o| o.kind == kind)?;
        if let Self::SrcRule { rule, .. } = self {
            if o.field("SampleRateConversionMode") != "custom" {
                return None;
            }
            return rules(g, o)?.find(|r| r.oid == rule.oid);
        }
        Some(o)
    }

    fn request(&self, g: &Graph, o: &Object) -> Result<(Method, Vec<u8>)> {
        let supports = |k| o.field(k) == true;
        let in_list = |key, selected, v: &str| {
            o.field(selected) == v || list(g, o, key).is_some_and(|xs| xs.iter().any(|x| x == v))
        };
        let mut w = Writer::new();
        let method = match self {
            Self::Enabled(on) => {
                ensure!(
                    supports("SupportsSetEnabled"),
                    "DSP item cannot be switched"
                );
                w.bool(*on);
                Method::DspItemEnabled
            }
            Self::HeadroomGainDb(db) => {
                let min = o.field("MinGainDb").as_f64().unwrap_or(-30.0);
                ensure!(
                    supports("SupportsGainDb") && tenths(*db, min, 0.0),
                    "Unsupported headroom gain (expected {min}–0 dB, step 0.1)"
                );
                w.double(*db);
                Method::DspHeadroomGain
            }
            Self::ClippingIndicator(on) => {
                ensure!(
                    supports("SupportsClippingIndicator"),
                    "Clipping indicator unavailable"
                );
                w.bool(*on);
                Method::DspHeadroomClipping
            }
            Self::CrossfeedPreset(v) => {
                ensure!(
                    supports("SupportsPreset") && in_list("SupportedPresets", "Preset", v),
                    "Unsupported crossfeed preset"
                );
                w.string(v);
                Method::DspCrossfeedPreset
            }
            Self::CrossfeedCutHz(hz) => {
                let min = o.field("MinCutFrequency").as_i64().unwrap_or(0);
                let max = o
                    .field("MaxCutFrequency")
                    .as_i64()
                    .context("Missing cut frequency limit")?;
                ensure!(
                    supports("SupportsCutFrequency") && (min..=max).contains(&i64::from(*hz)),
                    "Unsupported cut frequency"
                );
                w.int(*hz);
                Method::DspCrossfeedCut
            }
            Self::CrossfeedFeedDb(db) => {
                let min = o.field("MinFeedLevelDb").as_f64().unwrap_or(0.0);
                let max = o.field("MaxFeedLevelDb").as_f64().unwrap_or(0.0);
                ensure!(
                    supports("SupportsFeedLevelDb") && tenths(*db, min, max),
                    "Unsupported feed level (expected {min}–{max} dB, step 0.1)"
                );
                w.double(*db);
                Method::DspCrossfeedFeed
            }
            Self::SrcMode(v) => {
                ensure!(
                    supports("SupportsSampleRateConversionMode")
                        && in_list(
                            "SupportedSampleRateConversionModes",
                            "SampleRateConversionMode",
                            v
                        ),
                    "Unsupported SRC mode"
                );
                w.string(v);
                Method::DspSrcMode
            }
            Self::SrcFilter(v) => {
                ensure!(
                    supports("SupportsSRCFilterType")
                        && in_list("SupportedSRCFilterType", "SRCFilterType", v),
                    "Unsupported SRC filter"
                );
                w.string(v);
                Method::DspSrcFilter
            }
            Self::DsdToPcmFilter(v) => {
                ensure!(
                    supports("SupportsDsdToPcmFilter")
                        && in_list("SupportedDsdToPcmFilterValues", "DsdToPcmFilter", v),
                    "Unsupported DSD to PCM filter"
                );
                w.string(v);
                Method::DspSrcDsdToPcm
            }
            Self::SrcRule { output_hz, .. } => {
                if let Some(n) = output_hz {
                    ensure!(
                        *n > 0
                            && (o.field("OutputSampleRate") == *n
                                || list(g, o, "SupportedOutputSampleRates")
                                    .is_some_and(|xs| xs.iter().any(|x| x == *n))),
                        "Unsupported rule output rate"
                    );
                }
                return Ok((Method::DspSrcRule, rate_args(*output_hz)));
            }
        };
        Ok((method, w.finish()))
    }

    fn shown(&self, g: &Graph, o: &Object) -> bool {
        match self {
            Self::Enabled(on) => (o.field("IsEnabled") == true) == *on,
            Self::HeadroomGainDb(db) => {
                (o.field("GainDb").as_f64().unwrap_or(0.0) - db).abs() < 0.05
            }
            Self::ClippingIndicator(on) => (o.field("ClippingIndicator") == true) == *on,
            Self::CrossfeedPreset(v) => o.field("Preset") == v.as_str(),
            Self::CrossfeedCutHz(hz) => {
                o.field("CutFrequency").as_i64().unwrap_or(0) == i64::from(*hz)
            }
            Self::CrossfeedFeedDb(db) => {
                (o.field("FeedLevelDb").as_f64().unwrap_or(0.0) - db).abs() < 0.05
            }
            Self::SrcMode(v) => {
                o.field("SampleRateConversionMode") == v.as_str()
                    && (v != "custom"
                        || o.field("SupportsSampleRateConversionRules") != true
                        || rules(g, o).is_some())
            }
            Self::SrcFilter(v) => o.field("SRCFilterType") == v.as_str(),
            Self::DsdToPcmFilter(v) => o.field("DsdToPcmFilter") == v.as_str(),
            Self::SrcRule {
                output_hz: Some(n), ..
            } => o.field("OutputSampleRate") == *n,
            Self::SrcRule {
                output_hz: None, ..
            } => o.field("OutputSampleRate").is_null(),
        }
    }

    pub(super) async fn apply(&self, s: &mut Session, id: &str, item: Handle) -> Result<Value> {
        if let Self::SrcRule { rule, .. } = self {
            s.resolve(*rule, &["SampleRateConversionRule"])?;
        }
        let binding = locate(s, id, item).await?;
        let target = self
            .target(&s.graph, binding.checked(s, id)?)
            .context("No such setting or current rule on this item")?;
        let oid = target.oid;
        let (method, args) = self.request(&s.graph, target)?;
        s.call(oid, method, args).await?;
        s.wait_for(WAIT_MS, |g| {
            let o = self.target(g, binding.current(g)?)?;
            (o.oid == oid && self.shown(g, o)).then_some(())
        })
        .await
        .context("DSP change accepted but not observed")?;
        Ok(json!({"status":"confirmed","item":item_view(s,binding.checked(s,id)?)}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(oid: u64, kind: &str, fields: Value) -> Object {
        Object {
            oid,
            type_id: 1,
            kind: kind.into(),
            loaded: true,
            fields: fields.as_object().unwrap().clone(),
        }
    }

    #[test]
    fn moving_an_endpoint_or_removing_an_item_invalidates_the_binding() {
        let mut g = Graph::default();
        for obj in [
            object(
                10,
                "Endpoint",
                json!({"Zone":{"$ref":9},"Device":{"$ref":11}}),
            ),
            object(11, "SonosAudioDevice", json!({"CommonConfig":{"$ref":12}})),
            object(12, "AudioDeviceCommonConfig", json!({})),
            object(13, "DspConfig", json!({"AfterItems":{"$ref":14}})),
            object(14, "DataList", json!({"$count":1,"$items":[{"$ref":15}]})),
            object(15, "DspConfigItem", json!({"IsEnabled":true})),
        ] {
            g.objects.insert(obj.oid, obj);
        }
        let mut binding = Binding {
            output: Output {
                zone: 9,
                endpoint: 10,
                device: 11,
                common: 12,
            },
            config: 13,
            item: 15,
        };
        assert_eq!(binding.current(&g).unwrap().oid, 15);
        binding.item = 16;
        assert!(binding.current(&g).is_none());
        binding.item = 15;
        g.objects
            .get_mut(&10)
            .unwrap()
            .fields
            .insert("Zone".into(), json!({"$ref":8}));
        assert!(binding.current(&g).is_none());
    }
    #[test]
    fn incomplete_and_foreign_rules_are_never_targets() {
        let mut g = Graph::default();
        let item = object(
            2,
            "DspConfigItem",
            json!({"SampleRateConversion":{"$ref":3}}),
        );
        g.objects.insert(3,object(3,"SampleRateConversionItem",json!({"SupportsSampleRateConversionRules":true,"SampleRateConversionMode":"custom","SampleRateConversionRules":{"$ref":4}})));
        g.objects.insert(
            4,
            object(4, "DataList", json!({"$items":[{"$ref":5}],"$count":-1})),
        );
        g.objects.insert(
            5,
            object(
                5,
                "SampleRateConversionRule",
                json!({"InputSampleRate":44100}),
            ),
        );
        let set = |oid| DspSetting::SrcRule {
            rule: Handle { epoch: 1, oid },
            output_hz: None,
        };
        assert!(set(5).target(&g, &item).is_none());
        g.objects
            .get_mut(&4)
            .unwrap()
            .fields
            .insert("$count".into(), json!(1));
        assert_eq!(set(5).target(&g, &item).unwrap().oid, 5);
        assert!(set(6).target(&g, &item).is_none());
        assert_eq!(rate_args(None), [0]);
        assert_eq!(rate_args(Some(48000)), [1, 0x82, 0xf7, 0]);
    }

    #[test]
    fn headroom_checks_capability_and_device_minimum() {
        let g = Graph::default();
        let mut o = object(
            3,
            "HeadroomAdjustmentItem",
            json!({"MinGainDb":-10,"SupportsGainDb":true}),
        );
        let gain = DspSetting::HeadroomGainDb(-9.1);
        assert_eq!(gain.request(&g, &o).unwrap().1, (-9.1f64).to_le_bytes());
        for db in [-11.0, -0.05, 0.1, f64::NAN] {
            assert!(DspSetting::HeadroomGainDb(db).request(&g, &o).is_err());
        }
        o.fields.remove("SupportsGainDb");
        assert!(gain.request(&g, &o).is_err());
    }
}
