//! Play whole objects, not names or unstable browse offsets. Library and
//! streaming pages both supply the same session-local album/track handles.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Media {
    Album(Handle),
    /// The full Album and a specific AlbumLite from its alternate versions.
    Version {
        album: Handle,
        version: Handle,
    },
    Track(Handle),
    /// Includes smart playlists and TIDAL/Qobuz playlists.
    Playlist(Handle),
    Artist(Handle),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayMode {
    Now,
    Next,
    Queue,
    Shuffle,
    Radio,
}

fn owned_by(o: &Object, profile: u64, id: &str) -> Result<()> {
    ensure!(
        o.field("Profile").is_null() || o.reference("Profile") == Some(profile),
        "media belongs to another profile"
    );
    ensure!(
        o.field("ProfileId").is_null()
            || o.field("ProfileId")
                .as_str()
                .is_some_and(|v| v.eq_ignore_ascii_case(id)),
        "media profile id does not match"
    );
    Ok(())
}

fn contains_version(g: &Graph, album: &Object, version: u64) -> Result<bool> {
    ensure!(
        !flag(album, "IsLoading") && album.field("AlternateVersionsReady") != false,
        "album versions still loading"
    );
    let versions = fields(g, album.field("AlternateAlbumVersions"))?;
    for group in [
        "LibraryGroupVersions",
        "LibraryOtherVersions",
        "StreamingVersions",
    ] {
        for entry in items(g, field(versions, group), 23)?.iter() {
            if reference(field(fields(g, entry)?, "Album"))? == version {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

impl Media {
    fn resolve(self, s: &Session, profile: u64, profile_id: &str) -> Result<u64> {
        let oid = match self {
            Self::Album(h) => s.resolve(h, &["AlbumLite", "Album"])?,
            Self::Version { album, version } => {
                let base = s.resolve(album, &["Album"])?;
                let copy = s.resolve(version, &["AlbumLite"])?;
                let parent = object(&s.graph, base, "Album")?;
                owned_by(parent, profile, profile_id)?;
                ensure!(
                    contains_version(&s.graph, parent, copy)?,
                    "version no longer belongs to this album"
                );
                copy
            }
            Self::Track(h) => s.resolve(h, &["Track", "TrackLite"])?,
            Self::Artist(h) => s.resolve(h, &["PerformerLite", "Performer"])?,
            Self::Playlist(h) => {
                let oid = s.resolve(h, &["Playlist"])?;
                let pl = object(&s.graph, oid, "Playlist")?;
                // Catalogue PlaylistType 10 and 12 are streaming pages; unlike
                // household/smart playlists they need not be in AllPlaylists.
                if !matches!(number(pl, "Type"), 10 | 12) {
                    let service = object(&s.graph, s.root("Playlists")?, "Playlists")?;
                    let all = items(&s.graph, service.field("AllPlaylists"), 23)?;
                    ensure!(
                        all.iter().any(|v| reference(v).ok() == Some(oid)),
                        "playlist no longer listed"
                    );
                }
                oid
            }
        };
        owned_by(
            s.graph.get(oid).context("media no longer available")?,
            profile,
            profile_id,
        )?;
        Ok(oid)
    }

    fn seed(self, mode: PlayMode) -> Result<Option<&'static str>> {
        Ok(match (self, mode) {
            (Self::Artist(_), PlayMode::Radio | PlayMode::Shuffle) => Some("Performers"),
            (Self::Artist(_), _) => bail!("artist playback supports shuffle or radio"),
            (Self::Album(_) | Self::Version { .. }, PlayMode::Radio) => Some("Albums"),
            (Self::Playlist(_), PlayMode::Radio) => Some("Playlists"),
            (Self::Track(_), PlayMode::Shuffle | PlayMode::Radio) => {
                bail!("native track playback supports now, next or queue")
            }
            _ => None,
        })
    }
}

// Rouen swim.js: the full type declaration is required even for one seed.
// The actual TypeDirectory uses LengthPrefixed (24) for these lists, not 23.
const SWIM: &[(&str, u8)] = &[
    ("System.Guid Sooloos.Broker.Api.SwimParameters::BrokerId", 3),
    ("Sooloos.Broker.Api.SwimPriority Sooloos.Broker.Api.SwimParameters::Priority", 9),
    ("System.Collections.Generic.IList<Sooloos.Broker.Api.TrackBase> Sooloos.Broker.Api.SwimParameters::Tracks", 24),
    ("System.Collections.Generic.IList<Sooloos.Broker.Api.AlbumBase> Sooloos.Broker.Api.SwimParameters::Albums", 24),
    ("System.Collections.Generic.IList<Sooloos.Broker.Api.PerformerBase> Sooloos.Broker.Api.SwimParameters::Composers", 24),
    ("System.Collections.Generic.IList<Sooloos.Broker.Api.PerformerBase> Sooloos.Broker.Api.SwimParameters::Performers", 24),
    ("System.Collections.Generic.IList<string> Sooloos.Broker.Api.SwimParameters::Genres", 24),
    ("System.Collections.Generic.IList<string> Sooloos.Broker.Api.SwimParameters::Labels", 24),
    ("System.Collections.Generic.IList<Sooloos.Broker.Api.TagBase> Sooloos.Broker.Api.SwimParameters::Tags", 24),
    ("System.Collections.Generic.IList<Sooloos.Broker.Api.PlaylistBase> Sooloos.Broker.Api.SwimParameters::Playlists", 24),
    ("System.Collections.Generic.IList<Sooloos.Broker.Api.MixBase> Sooloos.Broker.Api.SwimParameters::Mixes", 24),
    ("System.Collections.Generic.IList<Sooloos.Broker.Api.WorkBase> Sooloos.Broker.Api.SwimParameters::Works", 24),
    ("System.Collections.Generic.IList<Sooloos.Broker.Api.PerformanceBase> Sooloos.Broker.Api.SwimParameters::Performances", 24),
    ("System.Collections.Generic.IList<System.Sooid> Sooloos.Broker.Api.SwimParameters::Sooids", 24),
    ("bool Sooloos.Broker.Api.SwimParameters::LimitToSeed", 2),
    ("bool Sooloos.Broker.Api.SwimParameters::LimitToLibrary", 2),
    ("bool Sooloos.Broker.Api.SwimParameters::PreplayTrackFromSeed", 2),
    ("Sooloos.Broker.Api.AlbumQueryCriteria Sooloos.Broker.Api.SwimParameters::AlbumCriteria", 23),
    ("Sooloos.Broker.Api.PerformerQueryCriteria Sooloos.Broker.Api.SwimParameters::PerformerCriteria", 23),
    ("Sooloos.Broker.Api.PerformerQueryCriteria Sooloos.Broker.Api.SwimParameters::ComposerCriteria", 23),
    ("Sooloos.Broker.Api.WorkQueryCriteria Sooloos.Broker.Api.SwimParameters::WorkCriteria", 23),
    ("Sooloos.Broker.Api.TrackQueryCriteria Sooloos.Broker.Api.SwimParameters::TrackCriteria", 23),
    ("bool? Sooloos.Broker.Api.SwimParameters::UseLocalGenres", 12),
    ("bool? Sooloos.Broker.Api.SwimParameters::UseMetadataGenres", 12),
    ("bool? Sooloos.Broker.Api.SwimParameters::IncludeHidden", 12),
];

fn play_fields(mode: PlayMode) -> Vec<(&'static str, Vec<u8>)> {
    let mut args = Vec::with_capacity(2);
    if matches!(mode, PlayMode::Next | PlayMode::Queue) {
        args.push((
            "Priority",
            Writer::new()
                .int(if mode == PlayMode::Next { 3 } else { 4 })
                .finish(),
        ));
    }
    args.push((
        "Shuffle",
        Writer::new().bool(mode == PlayMode::Shuffle).finish(),
    ));
    args
}

fn args(
    s: &mut Session,
    zone: u64,
    pid: &[u8],
    media: Media,
    oid: u64,
    mode: PlayMode,
) -> Result<(Method, Vec<u8>)> {
    let mut w = Writer::new();
    w.long(zone).sooid(pid);
    if let Some(seed) = media.seed(mode)? {
        let mut values = Vec::with_capacity(3);
        values.push((seed, Writer::new().refs(&[oid]).finish()));
        if mode == PlayMode::Shuffle {
            values.push(("LimitToSeed", vec![1]));
        }
        values.push(("PreplayTrackFromSeed", vec![1]));
        let params = s.inline_type("Sooloos.Broker.Api.SwimParameters", SWIM, &values)?;
        return Ok((Method::PlaySwim, w.bytes(&params).finish()));
    }
    let params = s.inline(Schema::PlayParameters, &play_fields(mode))?;
    w.bytes(&params).long(oid);
    let method = match media {
        Media::Album(_) | Media::Version { .. } => {
            // Not favorites-only; include hidden tracks to play a duplicate whole.
            w.bool(false).bool(true);
            Method::PlayAlbum
        }
        Media::Playlist(_) => {
            w.long(0);
            Method::PlayPlaylist
        }
        Media::Track(_) => Method::PlayTrack,
        Media::Artist(_) => bail!("artist playback requires a swim seed"),
    };
    Ok((method, w.finish()))
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct PlaybackRefused(&'static str);

fn feedback(g: &Graph, bytes: &[u8], swim: bool) -> Result<()> {
    if !swim && bytes.is_empty() {
        return Ok(());
    }
    let mut r = Reader::new(bytes);
    let value = g.read_value(&mut r, 23)?;
    ensure!(
        r.remaining() == 0 && value["$type"] == "PlayFeedback",
        "invalid native PlayFeedback"
    );
    match value["Action"].as_i64().unwrap_or_default() {
        0 => bail!(PlaybackRefused("Core did not start playback")),
        6 => bail!(PlaybackRefused("Core is measuring a zone")),
        1 | 5 => Ok(()),
        2..=4 if !swim => Ok(()), // Placement still needs queue readback.
        _ => bail!("unexpected native playback action"),
    }
}

fn remaining(g: &Graph, z: &Object) -> Option<u64> {
    let q = g.get(z.reference("Queue")?)?;
    q.field("Count")
        .as_u64()?
        .checked_sub(q.field("CurrentItemIndex").as_u64()?)
}

pub(super) async fn start(
    s: &mut Session,
    id: &str,
    profile_id: &str,
    media: Media,
    mode: PlayMode,
) -> Result<Value> {
    let swim = media.seed(mode)?.is_some();
    let zone_oid = zone(s, id)?.oid;
    let (profile, pid) = s.profile(profile_id)?;
    let oid = media.resolve(s, profile, profile_id)?;
    let queued = matches!(mode, PlayMode::Next | PlayMode::Queue);
    let mark = if queued {
        queue::mark(s, id).await?
    } else {
        None
    };
    // A queue read processes pushes. Resolve again before using any retained
    // object, including the album-version relation and playlist membership.
    let z = zone(s, id)?;
    ensure!(z.oid == zone_oid, "zone replaced before playback");
    if queued {
        ensure!(
            s.profile(profile_id)?.0 == profile && media.resolve(s, profile, profile_id)? == oid,
            "play target changed"
        );
    }
    let before = number(z, "State");
    let item = z.reference("NowPlaying");
    let left = remaining(&s.graph, z);
    let transport = s.root("Transport")?;
    let (method, bytes) = args(s, zone_oid, &pid, media, oid, mode)?;
    let reply = s.call(transport, method, bytes).await?;
    feedback(&s.graph, &reply, swim).inspect_err(|error| {
        if error.is::<PlaybackRefused>() {
            if let Some(dispatch) = &s.queue_dispatch {
                dispatch.refused();
            }
        }
    })?;
    if queued {
        let placed = match mark {
            Some(mark) => queue::placement(s, id, &mark, mode == PlayMode::Next).await?,
            None => false,
        };
        return Ok(json!({"status":if placed {"confirmed"} else {"accepted"}}));
    }
    observe(s, true, |s| {
        let Ok(z) = zone(s, id) else {
            return false;
        };
        if z.oid != zone_oid || number(z, "State") != 0 {
            return false;
        }
        let counts = remaining(&s.graph, z).zip(left);
        // Smart and version plays: do not count natural progress by one.
        let changed = z
            .reference("NowPlaying")
            .is_some_and(|oid| Some(oid) != item);
        before != 0
            || counts.is_some_and(|(n, was)| n > was)
            || (changed && !counts.is_some_and(|(n, was)| was.checked_sub(1) == Some(n)))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_and_queue_are_not_interchangeable_and_now_omits_priority() {
        assert_eq!(
            play_fields(PlayMode::Next),
            [("Priority", vec![3]), ("Shuffle", vec![0])]
        );
        assert_eq!(
            play_fields(PlayMode::Queue),
            [("Priority", vec![4]), ("Shuffle", vec![0])]
        );
        assert_eq!(play_fields(PlayMode::Now), [("Shuffle", vec![0])]);
        assert_eq!(play_fields(PlayMode::Shuffle), [("Shuffle", vec![1])]);
    }

    #[test]
    fn reject_other_profiles_even_for_a_loaded_playlist() {
        let playlist = Object {
            oid: 900,
            type_id: 3,
            loaded: true,
            kind: "Playlist".into(),
            fields: json!({"Profile":{"$ref":71},"ProfileId":"abcd"})
                .as_object()
                .unwrap()
                .clone(),
        };
        assert!(owned_by(&playlist, 72, "abcd").is_err());
        assert!(owned_by(&playlist, 71, "9876").is_err());
        owned_by(&playlist, 71, "ABCD").unwrap();
    }

    #[test]
    fn successful_callback_alone_is_not_a_swim() {
        let mut g = Graph::default();
        // DEFTYPE in Rouen's swim fixture: inline PlayFeedback, Action enum.
        let mut ty = Writer::new();
        ty.flex(32)
            .string("Sooloos.Broker.Api.PlayFeedback")
            .flex(1)
            .string("Sooloos.Broker.Api.PlayAction Sooloos.Broker.Api.PlayFeedback::Action")
            .byte(9);
        let bytes = ty.finish();
        g.ingest(7, &bytes).unwrap();
        for action in [1, 5] {
            feedback(&g, &[1, 32, 3, 1, action, 0], true).unwrap();
        }
        for bytes in [
            &[][..],
            &[1, 32, 1, 0],
            &[1, 32, 3, 1, 6, 0],
            &[1, 32, 3, 1, 2, 0],
        ] {
            assert!(feedback(&g, bytes, true).is_err());
        }
    }
}
