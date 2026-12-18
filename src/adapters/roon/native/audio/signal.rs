//! SignalPath is pushed with the zone. Don't report IsClipping: a partial
//! update can omit it after a clip ends, leaving a stale true in the graph.
use super::{follow, loaded, Graph, Object, Reader, Session, OBJECT};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::borrow::Cow;

const OUTPUTS: &[&str] = &[
    "Meridian",
    "AirPlay",
    "Songcast",
    "Roon Speakers",
    "Core Audio (shared)",
    "Core Audio (exclusive)",
    "WASAPI (shared)",
    "WASAPI (exclusive)",
    "Android (shared)",
    "Android (exclusive)",
    "Local (lossless)",
    "ASIO",
    "Sonavox",
    "RAAT",
    "Squeezebox",
    "ALSA",
    "Digital",
    "Analogue",
    "Analogue and digital",
    "USB",
    "Local",
    "HQPlayer",
    "AES",
    "I2S",
    "Sonos",
    "Ravenna",
    "Speakers",
    "Headphones",
    "BluOS",
    "Devialet",
    "KEF",
    "Core Audio (iOS)",
    "Songcast Direct",
    "Chromecast",
    "Android (exclusive)",
    "Android (shared)",
    "Bluetooth",
    "MSB Pro ISL",
];

fn quality(o: &Object) -> Option<&'static str> {
    match o.field("Quality").as_i64()? {
        1 => Some("low"),
        2 => Some("high"),
        3 => Some("lossless"),
        4 => Some("enhanced"),
        _ => None,
    }
}

fn source(v: i64) -> Option<String> {
    Some(
        match v {
            1 => "Library",
            32 => "iHeartRadio",
            128 => "TIDAL",
            256 => "Qobuz",
            1024 => "Hiro",
            2048 => "KKBOX",
            4096 => "nugs.net",
            _ => return None,
        }
        .to_owned(),
    )
}

fn join<const N: usize>(parts: [Option<String>; N], sep: &str) -> Option<String> {
    parts.into_iter().flatten().reduce(|mut a, b| {
        a.push_str(sep);
        a.push_str(&b);
        a
    })
}

fn rate(hz: f64) -> Option<String> {
    if hz < 1000.0 {
        return None;
    }
    let (unit, scale) = if hz >= 1e6 {
        ("MHz", 1e6)
    } else {
        ("kHz", 1e3)
    };
    Some(format!("{}{unit}", (hz / scale * 10.0).round() / 10.0))
}

fn bits(n: i64) -> Option<String> {
    (n > 0).then(|| format!("{n}-bit"))
}

fn gain(db: f64) -> String {
    // Round half toward positive infinity before choosing the sign.
    let rounded = (db * 10.0 + 0.5).floor() / 10.0;
    let sign = if rounded < 0.0 {
        "−"
    } else if rounded > 0.0 {
        "+"
    } else {
        ""
    };
    format!("{sign}{:.1} dB", rounded.abs())
}

fn text(v: &Value) -> Option<String> {
    v.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn source_format(o: &Object) -> Option<String> {
    let fmt = text(o.field("Format"));
    let codec = fmt.as_deref().unwrap_or_default().to_ascii_lowercase();
    let name = fmt.map(|f| {
        if f.len() <= 4 {
            f.to_ascii_uppercase()
        } else {
            f
        }
    });
    if matches!(
        codec.as_str(),
        "mp3" | "aac" | "m4a" | "ogg" | "vorbis" | "opus" | "wma" | "mqa-lossy" | "mqalossy"
    ) {
        return join(
            [
                name,
                o.field("BitRate")
                    .as_i64()
                    .filter(|v| *v > 0)
                    .map(|v| format!("{v}kbps")),
            ],
            " ",
        );
    }
    let hz = o.field("SampleRate").as_f64();
    let dsd = hz.filter(|v| *v >= 1e6);
    if dsd.is_some() || matches!(codec.as_str(), "dsd" | "dsf" | "dff") {
        return join([Some("DSD".into()), dsd.and_then(rate)], " ");
    }
    join(
        [
            name,
            hz.and_then(rate),
            o.field("BitsPerSample").as_i64().and_then(bits),
        ],
        " ",
    )
}

// Only these part names identify a processing step. In particular, a Broker
// reference or an unknown enum value isn't itself an audio step.
fn label(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "Source" => "Source",
        "UpgradeBitDepth" => "Bit depth",
        "Truncate" => "Truncation",
        "MQBRestore" => "MQB restore",
        "MQBPreserve" => "MQB Preserve",
        "VolumeNormalization" => "Volume levelling",
        "HeadroomGain" => "Headroom",
        "DigitalVolume" => "Volume",
        "AnalogVolume" => "Volume (analogue)",
        "SampleRateConversion" => "Sample rate conversion",
        "DsdSampleRateConversion" => "DSD rate conversion",
        "PcmToDsd" => "PCM to DSD",
        "DsdToPcm" => "DSD to PCM",
        "Crossfeed" => "Crossfeed",
        "ParametricEQ" => "Parametric EQ",
        "ProceduralEQ" => "Procedural EQ",
        "MultiBandEQ" | "EQ" => "EQ",
        "Convolution" => "Convolution",
        "CrossFade" => "Crossfade",
        "Delay" => "Delay",
        "Balance" => "Balance",
        "ChannelMapping" => "Channel mapping",
        "ChannelMixing" => "Channel mixing",
        "Dither" => "Dither",
        "HQPlayer" => "HQPlayer",
        "Raat" => "RAAT",
        "Output" => "Output",
        "MonoToStereo" => "Mono To Stereo",
        "DsdEncapsulate" => "Dsd Encapsulate",
        "DevialetAir" => "Devialet Air",
        "SpeakerSetup" => "Speaker Setup",
        "OpenHeadphones" => "Open Headphones",
        "Loudness" => "Loudness",
        "Upmixing" => "Upmixing",
        "AudioDistribution" => "Audio Distribution",
        "InvertPhase" => "Invert Phase",
        "DownmixToMono" => "Downmix To Mono",
        "DSP" => "DSP",
        "WirelessTransmission" => "Wireless Transmission",
        "WiredTransmission" => "Wired Transmission",
        "Amplifier" => "Amplifier",
        "MQA" => "MQA",
        "Wisa" => "Wisa",
        "SpeakerPlacement" => "Speaker Placement",
        _ => return None,
    })
}

fn line(g: &Graph, o: &Object, kind: &str, format: &mut Option<String>) -> Option<String> {
    let number = |key| o.field(key).as_i64();
    let string = |key| text(o.field(key));
    let hz = |key| o.field(key).as_f64().and_then(rate);
    let conversion = || join([hz("FromSampleRate"), hz("ToSampleRate")], " → ");
    match kind {
        "Source" => {
            let f = source_format(o);
            if format.is_none() {
                *format = f.clone();
            }
            let channels = match number("Channels") {
                Some(1) => Some("Mono".into()),
                Some(2) => Some("Stereo".into()),
                Some(n) if n > 0 => Some(format!("{n} channels")),
                _ => None,
            };
            join(
                [
                    f,
                    channels,
                    hz("MQASampleRate").map(|r| format!("MQA {r}")),
                    number("ContentSource").and_then(source),
                ],
                " · ",
            )
        }
        "UpgradeBitDepth" | "Truncate" | "MQBRestore" => join(
            [
                number("FromBitsPerSample").and_then(bits),
                number("ToBitsPerSample").and_then(bits),
            ],
            " → ",
        ),
        "VolumeNormalization" | "HeadroomGain" | "DigitalVolume" | "AnalogVolume" | "EQ" => {
            o.field("GainDb").as_f64().map(gain)
        }
        "SampleRateConversion" | "DsdSampleRateConversion" | "DsdToPcm" => conversion(),
        "PcmToDsd" => join([conversion(), string("Modulator")], " · "),
        "Crossfeed" | "ChannelMapping" | "ChannelMixing" => string("Description"),
        "ParametricEQ" | "ProceduralEQ" => {
            let n = number("FilterCount")
                .map(|n| format!("{n} filter{}", if n == 1 { "" } else { "s" }));
            if kind == "ParametricEQ" {
                join([n, string("PresetName")], " · ")
            } else {
                n
            }
        }
        "MultiBandEQ" => string("PresetName"),
        "Convolution" => number("TapCount").map(|t| format!("{t} taps")),
        "CrossFade" => number("Milliseconds").map(|ms| format!("{ms} ms")),
        "Delay" => o.field("DelayMs").as_f64().map(|ms| format!("{ms} ms")),
        "Balance" => string("StringValue"),
        "Dither" => number("SignificantBits")
            .and_then(bits)
            .map(|b| format!("to {b}")),
        "HQPlayer" => join([string("Filter"), string("Shaper"), hz("Rate")], " · "),
        "Raat" => {
            let dev = follow(g, o, "Device")?;
            join(
                [
                    text(dev.field("VendorModel")).or_else(|| text(dev.field("Name"))),
                    text(dev.field("BridgedDeviceName")),
                ],
                " → ",
            )
        }
        "Output" => join(
            [
                string("Model"),
                number("OutputType")
                    .and_then(|n| OUTPUTS.get(n as usize))
                    .map(|s| (*s).to_owned()),
            ],
            " · ",
        ),
        _ => None,
    }
}

fn elements<'a>(g: &'a Graph, path: &'a Object) -> Result<(Cow<'a, [Value]>, bool)> {
    let v = path.field("Elements");
    if let Some(hex) = v.as_str() {
        let bytes = hex::decode(hex)?;
        let mut r = Reader::new(&bytes);
        let count = usize::try_from(r.int()?)?;
        ensure!(
            count <= 1024 && count <= r.remaining(),
            "Invalid signal path count"
        );
        let mut items = Vec::with_capacity(count);
        for _ in 0..count {
            items.push(g.read_value(&mut r, OBJECT)?);
        }
        ensure!(r.remaining() == 0, "Trailing signal path bytes");
        return Ok((Cow::Owned(items), true));
    }
    let list = match follow(g, path, "Elements") {
        Some(list) => &list.fields,
        None => v.as_object().context("Missing signal path list")?,
    };
    let items = list
        .get("$items")
        .and_then(Value::as_array)
        .context("Unread signal path list")?;
    let complete = list.get("$count").is_none_or(|count| *count == items.len());
    Ok((Cow::Borrowed(items), complete))
}

pub(super) fn read(s: &Session, zone: &Object) -> Result<Value> {
    let g = &s.graph;
    let Some(path) = follow(g, zone, "SignalPath").filter(|p| p.kind == "SignalPath") else {
        return Ok(json!({"zone_id":zone.field("ZoneId"),"path":null}));
    };
    let (items, mut complete) = elements(g, path)?;
    let mut steps = Vec::new();
    let mut detail = Vec::new();
    let mut format = None;
    for (i, x) in items.iter().enumerate() {
        let Some(el) = x["$ref"]
            .as_u64()
            .and_then(|id| loaded(g, id))
            .filter(|el| el.kind == "SignalPathElement")
        else {
            complete = false;
            continue;
        };
        if i < 20 {
            detail.push(s.describe(el.oid, 3)?);
        }
        let Some((kind, name, id)) = el
            .fields
            .keys()
            .find_map(|k| Some((k, label(k)?, el.reference(k)?)))
        else {
            continue;
        };
        let part = loaded(g, id).filter(|o| o.kind.ends_with("SignalPathElement"));
        complete &= part.is_some();
        let text = part.and_then(|o| line(g, o, kind, &mut format));
        steps.push(json!({"kind":kind,"name":name,"quality":quality(el),"text":text}));
    }
    Ok(
        json!({"zone_id":zone.field("ZoneId"),"path":{"quality":quality(path),"speed":path.field("ProcessingSpeed"),"format":format,"steps":steps},
        "detail":{"count":items.len(),"complete":complete,"more":items.len().saturating_sub(20),"elements":detail}}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_formats_and_rounded_gain() {
        let mut o = Object {
            oid: 2,
            type_id: 1,
            kind: "SourceSignalPathElement".into(),
            loaded: true,
            fields: json!({"Format":"Flac","SampleRate":44100,"BitsPerSample":16,"BitRate":256})
                .as_object()
                .unwrap()
                .clone(),
        };
        assert_eq!(source_format(&o).as_deref(), Some("FLAC 44.1kHz 16-bit"));
        o.fields.insert("Format".into(), json!("aac"));
        assert_eq!(source_format(&o).as_deref(), Some("AAC 256kbps"));
        o.fields.insert("Format".into(), json!("dsf"));
        o.fields.insert("SampleRate".into(), json!(2822400));
        assert_eq!(source_format(&o).as_deref(), Some("DSD 2.8MHz"));
        assert_eq!(gain(-0.04), "0.0 dB");
        assert_eq!(gain(-0.793), "−0.8 dB");
    }
}
