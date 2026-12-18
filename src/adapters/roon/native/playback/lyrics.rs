use super::{super::graph::TypeDef, *};
use std::time::Duration;

const MAX_LYRICS_BYTES: usize = 64 * 1024;
const MAX_INLINE_REPLY: usize = MAX_LYRICS_BYTES + 4096;
const CALL_TIMEOUT: Duration = Duration::from_millis(750);
const OBJECT_CODEC: u8 = 23;

// The Library takes a TrackBase slot from this connection, not a TrackId.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Target {
    zone: u64,
    item: Option<u64>,
    item_id: Option<u64>,
    movement: usize,
    transport_track: Option<u64>,
    pub(super) track: u64,
}

fn typed_fields<'a>(g: &'a Graph, value: &'a Value, kinds: &[&str]) -> Option<&'a Fields> {
    if value.get("$ref").is_some() {
        let object = g.get(reference(value).ok()?)?;
        (object.loaded && kinds.contains(&object.kind.as_str())).then_some(&object.fields)
    } else {
        let fields = value.as_object()?;
        kinds
            .contains(&field(fields, "$type").as_str()?)
            .then_some(fields)
    }
}

fn target(g: &Graph, z: &Object) -> Option<Target> {
    let target = current(g, z)?;
    (g.get(target.track)?.field("HasLyrics") == true).then_some(target)
}

// Both lyrics and Favorites need the playing movement, not the first track of a work.
pub(super) fn current(g: &Graph, z: &Object) -> Option<Target> {
    if number(z, "Mode") != 0
        || !z.field("AudioInput").is_null()
        || !matches!(number(z, "State"), 0 | 2)
    {
        return None;
    }
    let item = z.field("NowPlaying");
    let item_fields = typed_fields(g, item, &["TransportItem"])?;
    let item_id = field(item_fields, "TransportItemId").as_u64();
    let item = reference(item).ok();

    if item.is_none() && item_id.is_none() {
        return None;
    }
    let tracks = items(g, field(item_fields, "Tracks"), OBJECT_CODEC).ok()?;
    let mut current = None;
    for (index, tt) in tracks.iter().enumerate() {
        let tt_fields = typed_fields(g, tt, &["TransportTrack"])?;
        let is_current = match field(tt_fields, "IsCurrent") {
            Value::Bool(value) => *value,
            Value::Null => false, // The Core omits false.
            _ => return None,
        };
        // The metadata projection can describe the first movement when the
        // marker is missing. Lyrics cannot safely assume it is playing.
        if is_current || tracks.len() == 1 {
            if current.is_some() {
                return None;
            }
            current = Some((index, tt, field(tt_fields, "Track")));
        }
    }
    let (movement, tt, track) = current?;
    let slot = reference(track).ok()?;
    typed_fields(g, track, &["Track", "TrackLite"])?;
    Some(Target {
        zone: z.oid,
        item,
        item_id,
        movement,
        transport_track: reference(tt).ok(),
        track: slot,
    })
}

enum Reply {
    Inline(Fields),
    Ref(u64),
}

const STRINGS: [(&str, &str); 4] = [
    ("Text", "text"),
    ("LRC", "lrc"),
    ("Author", "author"),
    ("Publisher", "publisher"),
];

fn lyrics_schema(schema: &TypeDef) -> bool {
    schema.name == "Sooloos.Broker.Api.Lyrics"
        && schema.members.iter().all(|(name, codec)| {
            let name = name.rsplit("::").next().unwrap_or(name);
            match name {
                "Text" | "LRC" | "Author" | "Publisher" => *codec == 20,
                "LyricsSooid" => *codec == 14,
                _ => true,
            }
        })
}

fn decode(g: &Graph, bytes: &[u8]) -> Option<Reply> {
    if bytes.len() > MAX_INLINE_REPLY {
        return None;
    }
    // Inspect the declared type (including field codecs) before asking the
    // graph to decode this one complete object. Never infer fields from bytes.
    let mut r = Reader::new(bytes);
    match r.long().ok()? {
        0 => None,
        1 => {
            if !lyrics_schema(g.types.get(&r.flex().ok()?)?) {
                return None;
            }
            let mut r = Reader::new(bytes);
            let Value::Object(fields) = g.read_value(&mut r, OBJECT_CODEC).ok()? else {
                return None;
            };
            (r.remaining() == 0).then_some(Reply::Inline(fields))
        }
        oid => (r.remaining() == 0).then_some(Reply::Ref(oid)),
    }
}

impl Reply {
    fn project(self, g: &Graph) -> Option<Value> {
        let mut fields = match self {
            Self::Inline(fields) => Cow::Owned(fields),
            Self::Ref(oid) => {
                let object = object(g, oid, "Lyrics").ok()?;
                if !lyrics_schema(g.types.get(&object.type_id)?) {
                    return None;
                }
                Cow::Borrowed(&object.fields)
            }
        };
        let mut remaining = MAX_LYRICS_BYTES;
        let mut present = [false; STRINGS.len()];
        for (index, (name, _)) in STRINGS.iter().enumerate() {
            let value = field(&fields, name);
            if !value.is_null() {
                let text = value.as_str()?;
                remaining = remaining.checked_sub(text.len())?;
                present[index] = !text.trim().is_empty();
            }
        }
        let [has_text, has_lrc, ..] = present;
        if !has_text && !has_lrc {
            return None;
        }
        let mut out = Map::new();
        for ((name, key), present) in STRINGS.into_iter().zip(present) {
            if present {
                let value = match &mut fields {
                    Cow::Owned(fields) => fields.remove(name)?,
                    Cow::Borrowed(fields) => field(fields, name).clone(),
                };
                out.insert(key.to_owned(), value);
            }
        }
        Some(Value::Object(out))
    }
}

fn project(g: &Graph, z: &Object, requested: Target, reply: Option<Reply>) -> Result<Value> {
    let mut out = status::now_playing(g, z)?;
    if let Some(lyrics) = reply
        .filter(|_| target(g, z) == Some(requested))
        .and_then(|reply| reply.project(g))
    {
        out["lyrics"] = lyrics;
    }
    Ok(out)
}

async fn fetch(s: &mut Session, library: u64, requested: Target) -> Option<Reply> {
    // Session::call marks the socket broken before sending and only clears it
    // after a complete response. On timeout the worker still retires it.
    let args = Writer::new().long(requested.track).finish();
    let bytes = tokio::time::timeout(CALL_TIMEOUT, s.call(library, Method::GetLyrics, args))
        .await
        .ok()?
        .ok()?;
    let reply = decode(&s.graph, &bytes)?;
    // Catch adjacent playback updates and allow a referenced result to load.
    let wait_ms = if matches!(reply, Reply::Ref(oid) if s.graph.get(oid).is_none_or(|o| !o.loaded))
    {
        75
    } else {
        25
    };
    s.settle(wait_ms).await.ok()?;
    Some(reply)
}

pub(super) async fn now_playing(s: &mut Session, id: &str) -> Result<Value> {
    let z = zone(s, id)?;
    let before = status::now_playing(&s.graph, z)?;
    let Some(requested) = target(&s.graph, z) else {
        return Ok(before);
    };
    let Ok(library) = s.root("Library") else {
        return Ok(before);
    };
    let reply = fetch(s, library, requested).await;
    // Re-resolve live Transport membership, not just the original zone slot.
    // If a partial update made the new metadata unreadable, keep the snapshot
    // we had before the optional read, with no lyrics.
    Ok(zone(s, id)
        .and_then(|z| project(&s.graph, z, requested, reply))
        .unwrap_or(before))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LYRICS_TYPE: u32 = 73;
    const FIELDS: &[(&str, u8)] = &[
        ("string Sooloos.Broker.Api.Lyrics::Publisher", 20),
        ("string Sooloos.Broker.Api.Lyrics::Text", 20),
        ("System.Sooid? Sooloos.Broker.Api.Lyrics::LyricsSooid", 14),
        ("string Sooloos.Broker.Api.Lyrics::LRC", 20),
        ("string Sooloos.Broker.Api.Lyrics::Author", 20),
    ];

    fn define(g: &mut Graph, id: u32, name: &str, fields: &[(&str, u8)]) {
        let mut w = Writer::new();
        w.flex(id).string(name).flex(fields.len() as u32);
        for &(name, codec) in fields {
            w.string(name).int(codec.into());
        }
        g.ingest(7, &w.finish()).unwrap();
    }

    fn lyrics_graph() -> Graph {
        let mut g = Graph::default();
        define(&mut g, LYRICS_TYPE, "Sooloos.Broker.Api.Lyrics", FIELDS);
        g
    }

    fn inline(id: u32, body: &[u8]) -> Vec<u8> {
        Writer::new().long(1).flex(id).blob(body).finish()
    }

    fn plain(text: &str) -> Vec<u8> {
        inline(
            LYRICS_TYPE,
            &Writer::new().flex(2).string(text).flex(0).finish(),
        )
    }

    fn result(g: &Graph, payload: &[u8]) -> Option<Value> {
        decode(g, payload)?.project(g)
    }

    #[test]
    fn decodes_named_native_fields_without_shifting_sparse_credits() {
        let g = lyrics_graph();
        let body = Writer::new()
            .flex(1)
            .string("出版社")
            .flex(3)
            .sooid(&[2, 5, 7])
            .flex(4)
            .string("[00:00.10] First line\n[00:02.00] Second line")
            .flex(5)
            .int(-1)
            .flex(0)
            .finish();
        assert_eq!(
            result(&g, &inline(LYRICS_TYPE, &body)),
            Some(
                json!({"lrc":"[00:00.10] First line\n[00:02.00] Second line", "publisher":"出版社"})
            )
        );
        assert_eq!(
            result(&g, &plain("Success")),
            Some(json!({"text":"Success"}))
        );
    }

    #[test]
    fn accepts_a_loaded_typed_reply_reference_but_not_a_stub() {
        let mut g = lyrics_graph();
        let reference = Writer::new().long(304).finish();
        g.ingest(4, &Writer::new().long(304).flex(LYRICS_TYPE).finish())
            .unwrap();
        assert_eq!(result(&g, &reference), None);
        g.ingest(
            3,
            &Writer::new()
                .long(304)
                .flex(LYRICS_TYPE)
                .flex(2)
                .string("Line")
                .flex(5)
                .string("Writer")
                .flex(0)
                .finish(),
        )
        .unwrap();
        assert_eq!(
            result(&g, &reference),
            Some(json!({"text":"Line", "author":"Writer"}))
        );
    }

    #[test]
    fn drops_missing_malformed_wrong_type_and_oversized_lyrics() {
        let mut g = lyrics_graph();
        define(
            &mut g,
            74,
            "Sooloos.Broker.Api.LocalizedDescriptionText",
            FIELDS,
        );
        let mut wrong_codec = FIELDS.to_vec();
        wrong_codec[0].1 = 21; // Bytes look like a string after generic graph decoding.
        define(&mut g, 75, "Sooloos.Broker.Api.Lyrics", &wrong_codec);
        let text = Writer::new().flex(2).string("Line").flex(0).finish();
        let mut trailing = plain("Line");
        trailing.push(0);
        for payload in [
            vec![],
            vec![0],
            vec![2],
            inline(LYRICS_TYPE, &[2, 1, 0xff, 0]),
            inline(LYRICS_TYPE, &[2, 4, b'a']),
            inline(LYRICS_TYPE, &[5, 1, b'A', 0]),
            inline(74, &text),
            inline(75, &[1, 1, 7, 2, 1, b'A', 0]),
            plain(" \n\t"),
            plain(&"a".repeat(MAX_LYRICS_BYTES + 1)),
            trailing,
        ] {
            assert_eq!(result(&g, &payload), None);
        }
    }

    fn node(oid: u64, kind: &str, value: Value) -> Object {
        let Value::Object(fields) = value else {
            unreachable!()
        };
        Object {
            oid,
            type_id: 1,
            kind: kind.into(),
            loaded: true,
            fields,
        }
    }

    fn playback() -> (Graph, Object) {
        let mut g = lyrics_graph();
        for (oid, title) in [(101, "I"), (102, "II")] {
            g.objects.insert(oid, node(oid, "TrackLite", json!({
                "HasLyrics":true, "Title":title,
                "Album":{"$type":"AlbumLite","Title":"Symphony"},
                "Performance":{"$type":"PerformanceLite","Work":{"$type":"WorkLite","Title":"Symphony"}}
            })));
        }
        g.objects.insert(
            21,
            node(
                21,
                "TransportItem",
                json!({"TransportItemId":600,"Tracks":[
                    {"$type":"TransportTrack","Track":{"$ref":101}},
                    {"$type":"TransportTrack","Track":{"$ref":102},"IsCurrent":true}
                ]}),
            ),
        );
        let zone = node(
            8,
            "Zone",
            json!({"NowPlaying":{"$ref":21},"SeekPosition":44}),
        );
        (g, zone)
    }

    #[test]
    fn sparse_first_queue_item_preserves_zero_identity_without_guessing_a_missing_schema() {
        let (mut g, _) = playback();
        g.objects
            .get_mut(&21)
            .unwrap()
            .fields
            .remove("TransportItemId");
        assert!(status::queue_row(&g, 21).is_err());
        g.types.insert(
            1,
            TypeDef {
                name: "TransportItem".into(),
                members: vec![(
                    "long Sooloos.Broker.Api.TransportItem::TransportItemId".into(),
                    1,
                )],
            },
        );
        assert_eq!(status::queue_row(&g, 21).unwrap()["queue_item_id"], 0);
        g.objects
            .get_mut(&21)
            .unwrap()
            .fields
            .insert("TransportItemId".into(), json!(-1));
        assert!(status::queue_row(&g, 21).is_err());
    }

    #[cfg(feature = "standalone")]
    #[test]
    fn favorites_target_the_current_movement_even_without_lyrics_and_never_guess_the_first() {
        let (mut g, z) = playback();
        g.objects.get_mut(&102).unwrap().fields.remove("HasLyrics");
        assert!(target(&g, &z).is_none());
        assert_eq!(current(&g, &z).unwrap().track, 102);
        g.objects.get_mut(&21).unwrap().fields["Tracks"][0]["IsCurrent"] = json!(true);
        assert!(current(&g, &z).is_none());
        let tracks = &mut g.objects.get_mut(&21).unwrap().fields["Tracks"];
        tracks[0]["IsCurrent"] = json!(false);
        tracks[1]["IsCurrent"] = json!(false);
        assert!(current(&g, &z).is_none());
    }

    #[test]
    fn only_explicit_read_projection_adds_lyrics_for_the_current_movement() {
        let (g, z) = playback();
        let expected = target(&g, &z).unwrap();
        assert_eq!(expected.track, 102);
        let reply = decode(&g, &plain("Words of II"));
        let enriched = project(&g, &z, expected, reply).unwrap();
        assert_eq!(enriched["three_line"]["line1"], "II");
        assert_eq!(enriched["lyrics"], json!({"text":"Words of II"}));
        assert!(status::now_playing(&g, &z).unwrap().get("lyrics").is_none());
        assert!(status::queue_row(&g, 21).unwrap().get("lyrics").is_none());
    }

    #[test]
    fn suppresses_stale_callback_after_movement_item_or_zone_change() {
        let (mut g, mut z) = playback();
        let expected = target(&g, &z).unwrap();
        let vocals = plain("Words of II");
        g.objects
            .get_mut(&21)
            .unwrap()
            .fields
            .get_mut("Tracks")
            .unwrap()[0]["IsCurrent"] = json!(true);
        g.objects
            .get_mut(&21)
            .unwrap()
            .fields
            .get_mut("Tracks")
            .unwrap()[1]["IsCurrent"] = json!(false);
        let next = project(&g, &z, expected, decode(&g, &vocals)).unwrap();
        assert_eq!(next["three_line"]["line1"], "I");
        assert!(next.get("lyrics").is_none());

        let expected = target(&g, &z).unwrap();
        g.objects
            .get_mut(&21)
            .unwrap()
            .fields
            .insert("TransportItemId".into(), json!(601));
        let repeated = project(&g, &z, expected, decode(&g, &plain("Words of I"))).unwrap();
        assert_eq!(repeated["three_line"]["line1"], "I");
        assert!(repeated.get("lyrics").is_none());

        let expected = target(&g, &z).unwrap();
        z.oid = 9;
        let regrouped = project(&g, &z, expected, decode(&g, &plain("Words of I"))).unwrap();
        assert_eq!(regrouped["three_line"]["line1"], "I");
        assert!(regrouped.get("lyrics").is_none());
    }

    #[test]
    fn position_update_keeps_lyrics_and_absent_reply_keeps_metadata() {
        let (g, mut z) = playback();
        let expected = target(&g, &z).unwrap();
        z.fields.insert("SeekPosition".into(), json!(45));
        z.fields.insert("State".into(), json!(2));
        let reply = decode(&g, &plain("Words of II"));
        let paused = project(&g, &z, expected, reply).unwrap();
        assert_eq!(paused["lyrics"], json!({"text":"Words of II"}));
        assert_eq!(paused["seek_position"], 45);
        assert_eq!(
            project(&g, &z, expected, None).unwrap(),
            status::now_playing(&g, &z).unwrap()
        );
    }

    #[test]
    fn refuses_ineligible_or_ambiguous_track_slots_without_changing_metadata() {
        let (mut g, mut z) = playback();
        for (name, value) in [
            ("Mode", json!(1)),
            ("AudioInput", json!({"$ref":27})),
            ("State", json!(3)),
        ] {
            z.fields.insert(name.into(), value);
            assert!(target(&g, &z).is_none());
            z.fields.remove(name);
        }
        let track = g.objects.get_mut(&102).unwrap();
        track.fields.remove("HasLyrics");
        assert!(target(&g, &z).is_none());
        assert_eq!(
            status::now_playing(&g, &z).unwrap()["three_line"]["line1"],
            "II"
        );
        g.objects
            .get_mut(&102)
            .unwrap()
            .fields
            .insert("HasLyrics".into(), json!(true));
        g.objects
            .get_mut(&21)
            .unwrap()
            .fields
            .get_mut("Tracks")
            .unwrap()[1]["IsCurrent"] = json!(false);
        assert!(target(&g, &z).is_none());
        assert_eq!(
            status::now_playing(&g, &z).unwrap()["three_line"]["line1"],
            "I"
        );
    }
}
