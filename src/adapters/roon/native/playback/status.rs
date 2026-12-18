//! The projections in Rouen's zone-feed.js and queue-rows.js. A queue row
//! describes the work; now playing describes its current movement.
use super::*;

fn line(text: &str) -> Cow<'_, str> {
    if text.len() <= 256 || text.encode_utf16().take(257).count() <= 256 {
        return Cow::Borrowed(text);
    }
    let mut left = 253usize;
    let mut short: String = text
        .chars()
        .take_while(|c| {
            if let Some(n) = left.checked_sub(c.len_utf16()) {
                left = n;
                true
            } else {
                false
            }
        })
        .collect();
    short.push_str("...");
    Cow::Owned(short)
}

fn artists(g: &Graph, track: &Fields, album: &Fields) -> Result<String> {
    let composers = items(g, field(album, "Genres"), 20)?
        .iter()
        .any(|genre| matches!(genre.as_str(), Some("Jazz" | "Classical" | "vocal")));
    let credits = items(g, field(track, "Credits"), 23)?;
    let mut names = Vec::new();
    for pass in 0..=usize::from(composers) {
        for credit in credits.iter() {
            let c = fields(g, credit)?;
            let role = field(c, "Type").as_u64();
            if !matches!((pass, role), (0, Some(2 | 3 | 5)) | (1, Some(1))) {
                continue;
            }
            let performer = field(c, "Performer");
            if performer.is_null() {
                continue;
            }
            let p = fields(g, performer)?;
            if let Some(name) = field(p, "Name").as_str().map(str::trim) {
                if !name.is_empty() && !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }
    Ok(names.join(" / "))
}

fn track<'a>(g: &'a Graph, tt: &'a Value) -> Result<&'a Fields> {
    fields(g, field(fields(g, tt)?, "Track"))
}

fn current_track<'a>(g: &'a Graph, tracks: &'a [Value]) -> Result<&'a Fields> {
    for tt in tracks {
        if field(fields(g, tt)?, "IsCurrent") == true {
            return track(g, tt);
        }
    }
    track(g, tracks.first().context("item has no tracks")?)
}

pub(super) fn current_length(g: &Graph, z: &Object) -> Result<f64> {
    let item = fields(g, z.field("NowPlaying"))?;
    let tracks = items(g, field(item, "Tracks"), 23)?;
    field(current_track(g, &tracks)?, "LengthSeconds")
        .as_f64()
        .context("current track has no known duration")
}

fn title<'a>(g: &'a Graph, t: &'a Fields, work: bool) -> Result<&'a str> {
    if work {
        let perf = fields(g, field(t, "Performance"))?;
        field(fields(g, field(perf, "Work"))?, "Title")
    } else {
        field(t, "Title")
    }
    .as_str()
    .context("missing track or work title")
}

#[cfg(feature = "standalone")]
pub(super) fn past_item(g: &Graph, item: &Fields) -> Result<Value> {
    let tracks = items(g, field(item, "Tracks"), 23)?;
    let t = track(g, tracks.first().context("item has no tracks")?)?;
    let album = fields(g, field(t, "Album"))?;
    let genre = items(g, field(album, "Genres"), 20)?
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    Ok(json!({
        "title":title(g, t, tracks.len() > 1)?, "artist":artists(g, t, album)?,
        "album":field(album, "Title").as_str(), "genre":(!genre.is_empty()).then_some(genre),
    }))
}

fn row(g: &Graph, item: &Fields, now: bool) -> Result<Value> {
    let tracks = items(g, field(item, "Tracks"), 23)?;
    let first = tracks.first().context("item has no tracks")?;
    let t = if now {
        current_track(g, &tracks)?
    } else {
        track(g, first)?
    };
    let album = fields(g, field(t, "Album"))?;
    let album_name = field(album, "Title")
        .as_str()
        .context("missing album title")?;
    let title = title(g, t, !now && tracks.len() > 1)?;
    let names = artists(g, t, album)?;
    let length = if now {
        field(t, "LengthSeconds").as_f64().unwrap_or_default()
    } else {
        tracks.iter().try_fold(0.0, |sum, tt| -> Result<f64> {
            Ok(sum
                + field(track(g, tt)?, "LengthSeconds")
                    .as_f64()
                    .unwrap_or_default())
        })?
    };
    let mut out = json!({
        "length":if length >= 0.0 && length.fract() == 0.0 {json!(length as u64)} else {json!(length)},
        "one_line":{"line1":line(&format!("{title} - {names}"))},
        "two_line":{"line1":line(title),"line2":line(&names)},
        "three_line":{"line1":line(title),"line2":line(&names),"line3":line(album_name)},
    });
    if now {
        out["title"] = json!(title);
        out["artist"] = json!(names);
        out["album"] = json!(album_name);
        out["duration_seconds"] = out["length"].clone();
        out["year"] = field(album, "Year").as_u64().into();
        out["label"] = field(album, "Label").as_str().into();
        out["genres"] = json!(items(g, field(album, "Genres"), 20)?
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>());
        let mut credits = Vec::new();
        for credit in items(g, field(t, "Credits"), 23)?.iter() {
            let c = fields(g, credit)?;
            let performer = field(c, "Performer");
            if performer.is_null() {
                continue;
            }
            if let Some(name) = field(fields(g, performer)?, "Name").as_str() {
                credits.push(json!({"name": name, "role": field(c, "Type").as_u64()}));
            }
        }
        out["credits"] = Value::Array(credits);
    }
    let image = field(album, "Image");
    if !image.is_null() {
        if let Some((key, _)) = field(fields(g, image)?, "Url")
            .as_str()
            .and_then(|url| url.strip_prefix("broker:///image/"))
            .and_then(|path| path.split_once('.'))
        {
            if !key.is_empty() {
                out["image_key"] = json!(key);
            }
        }
    }
    Ok(out)
}

pub(super) fn queue_row(g: &Graph, oid: u64) -> Result<Value> {
    let item = object(g, oid, "TransportItem")?;
    let mut out = row(g, &item.fields, false)?;
    out["queue_item_id"] = json!(queue::item_id(g, item)?);
    Ok(out)
}

// Native playback joins distinct names with " / ". A shared collaborator
// isn't enough: both lists must contain the same complete names.
#[cfg(feature = "standalone")]
fn same_artists(a: &str, b: &str) -> bool {
    let contains_all = |list: &str, names: &str| {
        names.split(" / ").all(|name| {
            list.split(" / ")
                .any(|other| name.trim().eq_ignore_ascii_case(other.trim()))
        })
    };
    contains_all(a, b) && contains_all(b, a)
}

#[cfg(feature = "standalone")]
pub(crate) fn matches_native(song: &crate::bus::NowPlaying, native: &Value) -> bool {
    // The extension reports display lines and integer seconds. Its cover keys
    // aren't broker image keys, so compare recording metadata, not artwork.
    let matches = |field: &str, line: &str, expected: &str| {
        [native.get(field), native["three_line"].get(line)]
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|s| s.trim().eq_ignore_ascii_case(expected.trim()))
    };
    let duration = song.duration.zip(native["duration_seconds"].as_f64());
    let enough_detail = match (song.artist.trim(), song.album.trim()) {
        ("", "") => false,
        ("", _) | (_, "") => duration.is_some_and(|(seconds, _)| seconds > 0.0),
        _ => true,
    };
    enough_detail
        && !song.title.trim().is_empty()
        && matches("title", "line1", &song.title)
        && matches("album", "line3", &song.album)
        && duration.is_none_or(|(expected, actual)| (expected - actual).abs() < 1.0)
        && (matches("artist", "line2", &song.artist)
            || native["artist"]
                .as_str()
                .is_some_and(|names| same_artists(&song.artist, names)))
}

pub(super) fn now_playing(g: &Graph, z: &Object) -> Result<Value> {
    ensure!(
        number(z, "Mode") == 0 && z.field("AudioInput").is_null(),
        "native track metadata unavailable for channel or audio input"
    );
    if z.field("NowPlaying").is_null() {
        return Ok(Value::Null);
    }
    let mut out = row(g, fields(g, z.field("NowPlaying"))?, true)?;
    out["seek_position"] = z
        .field("SeekPosition")
        .as_number()
        .cloned()
        .map_or(Value::Null, Value::Number);
    Ok(out)
}

pub(super) fn output(g: &Graph, ep: &Object) -> Result<Value> {
    let zone_id = ep
        .reference("Zone")
        .and_then(|oid| g.get(oid))
        .filter(|z| z.loaded && z.kind == "Zone")
        .and_then(|z| z.field("ZoneId").as_str());
    let candidates = members(g, ep.field("LinkCandidates"), "Endpoint")?;
    let ids: Vec<_> = candidates
        .iter()
        .filter_map(|e| e.field("EndpointId").as_str())
        .collect();
    let controls: Vec<_> = members(g, ep.field("SourceControls"), "SourceControl")?.into_iter().map(|c| json!({
        "control_key":c.field("ControlKey").as_str(),"display_name":c.field("Name").as_str(),
        "supports_standby":flag(c,"SupportsStandby"),"status":c.field("Status").as_str().map(str::to_ascii_lowercase),
    })).collect();
    let mut out = json!({
        "output_id":ep.field("EndpointId").as_str().context("missing output id")?,"zone_id":zone_id,
        "display_name":ep.field("Name").as_str().unwrap_or("Unnamed"),"is_available":flag(ep,"IsAvailable"),
        "is_standby":flag(ep,"IsStandby"),"is_muted":flag(ep,"IsMuted"),
        "can_group_with_output_ids":ids,"source_controls":controls,
    });
    let ty = number(ep, "VolumeControlType");
    if matches!(ty, 1..=3 | 5) {
        let mut v = json!({"type":match ty { 1 => "db", 5 => "incremental", _ => "number" }});
        let value = |key| ep.field(key).as_f64().unwrap_or_default();
        if ty != 5 {
            v["min"] = json!(value("MinVolumeDouble"));
            v["max"] = json!(value("MaxVolumeDouble"));
            v["value"] = json!(value("VolumeDouble"));
            v["step"] = json!(value("VolumeStepDouble"));
            v["is_muted"] = json!(flag(ep, "IsMuted"));
        }
        if flag(ep, "SupportsVolumeLimits") {
            v["hard_limit_min"] = json!(value("VolumeHardLimitMin"));
            v["hard_limit_max"] = json!(value("VolumeHardLimitMax"));
            v["soft_limit"] = json!(value("VolumeSoftLimit"));
        }
        out["volume"] = v;
    }
    Ok(out)
}

fn endpoints<'a>(s: &'a Session, z: &Object) -> Result<Vec<&'a Object>> {
    if z.field("Endpoints").is_null() {
        Ok(listed(s, "Endpoints", "Endpoint")?
            .into_iter()
            .filter(|e| e.reference("Zone") == Some(z.oid))
            .collect())
    } else {
        members(&s.graph, z.field("Endpoints"), "Endpoint")
    }
}

#[cfg(feature = "standalone")]
impl Session {
    /// Use Transport membership, not objects still loaded after a regroup.
    /// Read only the fields needed by the ordinary room projection.
    pub(in crate::adapters::roon) fn direct_rooms(
        &self,
    ) -> Result<std::collections::HashMap<String, crate::bus::Zone>> {
        use crate::bus::{NowPlaying, PlaybackState, VolumeControl, VolumeScale, Zone};
        let mut rooms = std::collections::HashMap::new();
        for z in listed(self, "Zones", "Zone")? {
            let id = z
                .field("ZoneId")
                .as_str()
                .filter(|v| !v.is_empty())
                .context("missing zone ID")?;
            let mut outputs = endpoints(self, z)?
                .into_iter()
                .filter(|ep| flag(ep, "IsAvailable"));
            let first = outputs.next();
            let mut name = z
                .field("Name")
                .as_str()
                .filter(|name| !name.is_empty())
                .or_else(|| first?.field("Name").as_str())
                .unwrap_or("Unnamed")
                .to_owned();
            let extra = outputs.count();
            if extra > 0 {
                name.push_str(&format!(" + {extra}"));
            }
            let volume_control = first.and_then(|ep| {
                let ty = number(ep, "VolumeControlType");
                if !matches!(ty, 1..=3) || ep.reference("Zone") != Some(z.oid) {
                    return None;
                }
                let read = |key| ep.field(key).as_f64().unwrap_or_default() as f32;
                let value = read("VolumeDouble");
                let step = read("VolumeStepDouble");
                let mut min = read("MinVolumeDouble");
                let mut max = read("MaxVolumeDouble");
                if flag(ep, "SupportsVolumeLimits") {
                    min = min.max(read("VolumeHardLimitMin"));
                    max = max
                        .min(read("VolumeHardLimitMax"))
                        .min(read("VolumeSoftLimit"));
                }
                if !(min < max && step > 0.0 && (min..=max).contains(&value)) {
                    return None;
                }
                Some(VolumeControl {
                    value,
                    min,
                    max,
                    step,
                    is_muted: flag(ep, "IsMuted"),
                    scale: if ty == 1 {
                        VolumeScale::Decibel
                    } else {
                        VolumeScale::Percentage
                    },
                    output_id: Some(format!("roon:{}", ep.field("EndpointId").as_str()?)),
                })
            });
            let now_playing = now_playing(&self.graph, z).ok().and_then(|song| {
                Some(NowPlaying {
                    title: song["title"].as_str()?.into(),
                    artist: song["artist"].as_str()?.into(),
                    album: song["album"].as_str()?.into(),
                    // Broker image keys cannot be fetched by an unapproved extension.
                    image_key: None,
                    duration: song["length"].as_f64(),
                    seek_position: song["seek_position"].as_f64(),
                    metadata: None,
                    shuffle: Some(flag(z, "Shuffle")),
                    repeat_mode: None,
                })
            });
            let zone = Zone {
                zone_id: format!("roon:{id}"),
                zone_name: name,
                source: "roon".into(),
                volume_control,
                is_seekable: flag(z, "IsSeekAllowed") && now_playing.is_some(),
                now_playing,
                state: PlaybackState::from(state_name(z)),
                is_controllable: true,
                is_pause_allowed: can_pause(z),
                is_play_allowed: flag(z, "IsPlayAllowed"),
                is_next_allowed: flag(z, "IsNextAllowed"),
                is_previous_allowed: flag(z, "IsPreviousAllowed"),
                last_updated: 0,
            };
            ensure!(rooms.insert(id.into(), zone).is_none(), "ambiguous zone id");
        }
        Ok(rooms)
    }
}

fn state_name(z: &Object) -> &'static str {
    match number(z, "State") {
        0 => "playing",
        1 => "loading",
        2 => "paused",
        3 => "stopped",
        _ => "unknown",
    }
}

pub(super) fn zone(s: &Session, z: &Object) -> Result<Value> {
    let g = &s.graph;
    let endpoints = endpoints(s, z)?;
    let mut outputs = Vec::new();
    let mut name = z.field("Name").as_str().filter(|n| !n.is_empty());
    for ep in endpoints.into_iter().filter(|ep| flag(ep, "IsAvailable")) {
        ensure!(
            ep.reference("Zone") == Some(z.oid),
            "inconsistent output membership"
        );
        name = name.or_else(|| ep.field("Name").as_str());
        outputs.push(output(g, ep)?);
    }
    let mut name = name.unwrap_or("Unnamed").to_owned();
    if outputs.len() > 1 {
        name.push_str(&format!(" + {}", outputs.len() - 1));
    }
    let state = state_name(z);
    let repeat = match number(z, "Loop") {
        0 => "disabled",
        1 => "loop",
        2 => "loop_one",
        _ => "unknown",
    };
    let mut out = json!({
        "zone_id":z.field("ZoneId").as_str().context("missing zone id")?,"display_name":name,"outputs":outputs,"state":state,
        "is_next_allowed":flag(z,"IsNextAllowed"),"is_previous_allowed":flag(z,"IsPreviousAllowed"),
        "is_pause_allowed":can_pause(z),"is_play_allowed":flag(z,"IsPlayAllowed"),"is_seek_allowed":flag(z,"IsSeekAllowed"),
        "settings":{"loop":repeat,"shuffle":flag(z,"Shuffle"),"auto_radio":flag(z,"AutoSwim")},
    });
    if let Some(q) = z
        .reference("Queue")
        .and_then(|oid| g.get(oid))
        .filter(|q| q.loaded && q.kind == "Queue")
    {
        let left = q
            .field("CurrentItemIndex")
            .as_u64()
            .map(|i| {
                q.field("Count")
                    .as_u64()
                    .unwrap_or_default()
                    .saturating_sub(i)
            })
            .unwrap_or_default();
        out["queue_items_remaining"] = json!(left);
        out["queue_time_remaining"] = json!(
            q.field("LengthSecondsRemaining")
                .as_f64()
                .unwrap_or_default()
                - z.field("SeekPosition").as_f64().unwrap_or_default()
        );
    }
    // Unread is distinct from an idle zone. Leave official metadata intact.
    match now_playing(g, z) {
        Ok(np) => out["now_playing"] = np,
        Err(reason) => out["now_playing_unavailable"] = json!(reason.to_string()),
    }
    Ok(out)
}

pub(super) fn zones(s: &Session) -> Result<Value> {
    let zones = listed(s, "Zones", "Zone")?
        .into_iter()
        .map(|z| zone(s, z))
        .collect::<Result<Vec<_>>>()?;
    Ok(json!({"zones":zones}))
}

pub(super) fn outputs(s: &Session) -> Result<Value> {
    let outputs = listed(s, "Endpoints", "Endpoint")?
        .into_iter()
        .map(|ep| output(&s.graph, ep))
        .collect::<Result<Vec<_>>>()?;
    Ok(json!({"outputs":outputs}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_work_and_current_movement_use_different_titles_and_lengths() {
        let g = Graph::default();
        let item = json!({"Tracks":[
            {"$type":"TransportTrack","Track":{"$type":"TrackLite","Title":"I", "LengthSeconds":300,
             "Performance":{"$type":"PerformanceLite","Work":{"$type":"WorkLite","Title":"Symphony"}},
             "Album":{"$type":"AlbumLite","Title":"Symphonies","Genres":["Classical"]},
             "Credits":[{"$type":"Credit","Type":1,"Performer":{"$type":"PerformerLite","Name":"Composer"}},
                        {"$type":"Credit","Type":2,"Performer":{"$type":"PerformerLite","Name":"Conductor"}}]}},
            {"$type":"TransportTrack","IsCurrent":true,"Track":{"$type":"TrackLite","Title":"II", "LengthSeconds":420,
             "Album":{"$type":"AlbumLite","Title":"Symphonies"}}}
        ]});
        let fields = item.as_object().unwrap();
        let work = row(&g, fields, false).unwrap();
        assert_eq!(
            work["three_line"],
            json!({"line1":"Symphony","line2":"Conductor / Composer","line3":"Symphonies"})
        );
        assert_eq!(work["length"], 720);
        #[cfg(feature = "standalone")]
        assert_eq!(
            past_item(&g, fields).unwrap(),
            json!({"title":"Symphony","artist":"Conductor / Composer",
                   "album":"Symphonies","genre":"Classical"})
        );
        let now = row(&g, fields, true).unwrap();
        assert_eq!(now["three_line"]["line1"], "II");
        assert_eq!(now["length"], 420);
    }

    #[test]
    fn partial_member_lists_do_not_authorize_controls() {
        let g = Graph::default();
        let partial = json!({"$count":2,"$items":[{"$ref":10}]});
        assert!(items(&g, &partial, 23).is_err());
    }
}
