use super::{handle, number, text};
use crate::adapters::roon::native::{
    playlists::{Action, Filter, Focus, Folder, ItemAt, Kind, Placement, SmartChange, Target},
    Handle, Request,
};
use anyhow::{bail, ensure, Context, Result};
use serde::de::DeserializeOwned;
use serde_json::Value;

pub(super) const READ: &[&str] = &[
    "list_playlists",
    "get_playlist",
    "list_playlist_items",
    "get_playlist_artists",
    "list_playlist_genres",
    "list_playlist_folders",
    "preview_smart_playlist",
    "preview_smart_playlist_update",
];

pub(super) const WRITE: &[&str] = &[
    "create_playlist",
    "rename_playlist",
    "delete_playlist",
    "append_playlist_tracks",
    "append_playlist_albums",
    "move_playlist_items",
    "remove_playlist_items",
    "create_smart_playlist",
    "import_smart_playlist",
    "update_smart_playlist",
];

pub(super) const HELP: &str = "\
Use opaque refs returned by earlier reads; refresh the playlist and affected rows before editing.
Page limits are 1..=100.
list_playlists(profile_id, optional kind=Plain|Smart|External, offset=0, limit=100);
get_playlist(playlist_ref); list_playlist_items(playlist_ref, optional offset=0, limit=100);
get_playlist_artists(playlist_ref, optional titles=[], max_tracks=100) samples tracks or aligns the supplied titles;
list_playlist_genres(profile_id, optional offset=0, limit=100); list_playlist_folders(profile_id).
create_playlist(profile_id, name); rename_playlist(playlist_ref, name) for plain lists;
delete_playlist(playlist_ref, kind=Plain|Smart).
append_playlist_tracks(playlist_ref, track_refs[]); append_playlist_albums(playlist_ref, album_refs[]).
move_playlist_items(playlist_ref, count, items[], placement=before|after, relative);
remove_playlist_items(playlist_ref, count, items[]).
count is the observed total. items and relative use {offset, item_ref} from playlist item rows,
not track refs. Supply items in ascending zero-based offset order and use a separate anchor.
preview_smart_playlist, create_smart_playlist, import_smart_playlist take (profile_id, name, focus).
Import reuses an exact match and rejects a namesake with different settings.
preview_smart_playlist_update and update_smart_playlist take (playlist_ref, change):
{kind:replace, name, focus}, {kind:order, order}, {kind:genres, genres, mode}, {kind:rename, name},
or {kind:move, folder}. folder is {kind:root}, {kind:existing, folder_ref}, or
{kind:same_as, playlist_ref} (a playlist already in the destination folder).
focus is an object; omitted fields keep defaults. genres, labels, formats, types, sources,
sample_rates (Hz), and bits are {require:[], exclude:[]} filters. genres takes genre refs;
labels takes strings. genres_mode, labels_mode, and change.mode are All|Any (Focus defaults Any).
formats: Flac|Aac|Alac|Mpeg|Wave|Ogg|Aiff|Wma|Tidal|Dsf|Dsdiff|Qobuz|Kkbox.
types: Album|Single|Live|Compilation|Other|Ep|Soundtrack; sources: Local|Tidal|Qobuz.
Required formats cannot be combined with streaming-only sources.
played and imported are {require?, exclude?} in positive days; decades is {first, last}, inclusive decade starts.
order is {sort, direction, seed?}; sort: Artist|Added|Year|Album|Random;
direction: Default|Ascending|Descending. seed is for Random only. Default order: Album, Ascending.";

pub(super) fn build(action: &str, _zone: &str, args: &Value) -> Result<Request> {
    let profile = || text(args, "profile_id");
    let name = || text(args, "name");
    let playlist = || target(args, "playlist_ref");
    let offset = || number(args, "offset", 0);
    let limit = || number(args, "limit", 100);
    Ok(Request::Playlists(match action {
        "list_playlists" => Action::List {
            profile: profile()?,
            kind: args
                .get("kind")
                .map(|value| parse(value, "kind"))
                .transpose()?,
            offset: offset()?,
            limit: limit()?,
        },
        "get_playlist" => Action::Detail {
            target: playlist()?,
        },
        "list_playlist_items" => Action::Items {
            target: playlist()?,
            offset: offset()?,
            limit: limit()?,
        },
        "get_playlist_artists" => Action::Artists {
            target: playlist()?,
            titles: args
                .get("titles")
                .map(|value| parse(value, "titles"))
                .transpose()?
                .unwrap_or_default(),
            max_tracks: number(args, "max_tracks", 100)?,
        },
        "list_playlist_genres" => Action::Genres {
            profile: profile()?,
            offset: offset()?,
            limit: limit()?,
        },
        "list_playlist_folders" => Action::Folders {
            profile: profile()?,
        },
        "create_playlist" => Action::Create {
            profile: profile()?,
            name: name()?,
        },
        "rename_playlist" => Action::Rename {
            target: playlist()?,
            name: name()?,
        },
        "delete_playlist" => {
            let kind = decode(args, "kind")?;
            ensure!(kind != Kind::External, "delete kind must be Plain or Smart");
            Action::Delete {
                target: playlist()?,
                kind,
            }
        }
        "append_playlist_tracks" => Action::AppendTracks {
            target: playlist()?,
            tracks: refs(field(args, "track_refs")?, "track_refs")?,
        },
        "append_playlist_albums" => Action::AppendAlbums {
            target: playlist()?,
            albums: refs(field(args, "album_refs")?, "album_refs")?,
        },
        "move_playlist_items" => Action::MoveItems {
            target: playlist()?,
            count: decode(args, "count")?,
            items: positions(args)?,
            placement: match field(args, "placement")?.as_str() {
                Some("before") => Placement::Before,
                Some("after") => Placement::After,
                _ => bail!("placement must be before or after"),
            },
            relative: position(field(args, "relative")?).context("invalid relative item")?,
        },
        "remove_playlist_items" => Action::RemoveItems {
            target: playlist()?,
            count: decode(args, "count")?,
            items: positions(args)?,
        },
        "preview_smart_playlist" | "create_smart_playlist" | "import_smart_playlist" => {
            let (profile, name, focus) = (profile()?, name()?, focus(field(args, "focus")?)?);
            match action {
                "preview_smart_playlist" => Action::PreviewSmart {
                    profile,
                    name,
                    focus,
                },
                "create_smart_playlist" => Action::CreateSmart {
                    profile,
                    name,
                    focus,
                },
                _ => Action::ImportSmart {
                    profile,
                    name,
                    focus,
                },
            }
        }
        "preview_smart_playlist_update" => Action::PreviewUpdate {
            target: playlist()?,
            change: smart_change(field(args, "change")?)?,
        },
        "update_smart_playlist" => Action::UpdateSmart {
            target: playlist()?,
            change: smart_change(field(args, "change")?)?,
        },
        _ => bail!("unknown playlist action: {action}"),
    }))
}

fn field<'a>(args: &'a Value, key: &str) -> Result<&'a Value> {
    args.get(key).with_context(|| format!("missing {key}"))
}

fn decode<T: DeserializeOwned>(args: &Value, key: &str) -> Result<T> {
    parse(field(args, key)?, key)
}

fn parse<T: DeserializeOwned>(value: &Value, key: &str) -> Result<T> {
    T::deserialize(value).with_context(|| format!("invalid {key}"))
}

fn target(args: &Value, key: &str) -> Result<Target> {
    let item = field(args, key)?;
    let target = item.get("target").unwrap_or(item);
    let decode_target = || -> Result<Target> {
        Ok(Target {
            profile: text(target, "profile")?,
            handle: Handle::from_item(target).context("missing playlist handle")?,
            revision: text(target, "revision")?,
        })
    };
    decode_target().with_context(|| format!("invalid playlist snapshot in {key}"))
}

fn array<'a>(value: &'a Value, key: &str) -> Result<&'a [Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .with_context(|| format!("{key} must be an array"))
}

fn refs(value: &Value, key: &str) -> Result<Vec<Handle>> {
    array(value, key)?
        .iter()
        .enumerate()
        .map(|(i, item)| {
            Handle::from_item(item).with_context(|| format!("invalid ref at {key}[{i}]"))
        })
        .collect()
}

fn position(value: &Value) -> Result<ItemAt> {
    Ok(ItemAt {
        offset: decode(value, "offset")?,
        handle: handle(value, "item_ref")?,
    })
}

fn positions(args: &Value) -> Result<Vec<ItemAt>> {
    array(field(args, "items")?, "items")?
        .iter()
        .enumerate()
        .map(|(i, item)| {
            position(item).with_context(|| format!("invalid playlist position at items[{i}]"))
        })
        .collect()
}

fn genre_filter(value: &Value) -> Result<Filter<Handle>> {
    let fields = value.as_object().context("genres must be an object")?;
    let mut filter = Filter::default();
    for (key, value) in fields {
        let list = match key.as_str() {
            "require" => &mut filter.require,
            "exclude" => &mut filter.exclude,
            _ => bail!("unknown genre filter field: {key}"),
        };
        *list = refs(value, key)?;
    }
    Ok(filter)
}

fn focus(value: &Value) -> Result<Box<Focus>> {
    let fields = value.as_object().context("focus must be an object")?;
    let mut focus = Focus::default();
    for (key, field) in fields {
        match key.as_str() {
            "order" => focus.order = parse(field, key)?,
            "genres" => focus.genres = genre_filter(field)?,
            "genres_mode" => focus.genres_mode = parse(field, key)?,
            "labels" => focus.labels = parse(field, key)?,
            "labels_mode" => focus.labels_mode = parse(field, key)?,
            "formats" => focus.formats = parse(field, key)?,
            "types" => focus.types = parse(field, key)?,
            "sample_rates" => focus.sample_rates = parse(field, key)?,
            "bits" => focus.bits = parse(field, key)?,
            "played" => focus.played = parse(field, key)?,
            "imported" => focus.imported = parse(field, key)?,
            "decades" => focus.decades = parse(field, key)?,
            "sources" => continue, // Applied after formats, regardless of object field order.
            _ => bail!("unknown Focus field: {key}"),
        }
    }
    if let Some(sources) = fields.get("sources") {
        focus.formats = focus.formats.with_sources(&parse(sources, "sources")?)?;
    }
    Ok(Box::new(focus))
}

fn smart_change(args: &Value) -> Result<SmartChange> {
    Ok(match field(args, "kind")?.as_str() {
        Some("replace") => SmartChange::Replace {
            name: text(args, "name")?,
            focus: focus(field(args, "focus")?)?,
        },
        Some("order") => SmartChange::Order(decode(args, "order")?),
        Some("genres") => SmartChange::Genres {
            genres: genre_filter(field(args, "genres")?)?,
            mode: decode(args, "mode")?,
        },
        Some("rename") => SmartChange::Rename(text(args, "name")?),
        Some("move") => SmartChange::Move(folder(field(args, "folder")?)?),
        _ => bail!("change kind must be replace, order, genres, rename, or move"),
    })
}

fn folder(args: &Value) -> Result<Folder> {
    Ok(match field(args, "kind")?.as_str() {
        Some("root") => Folder::Root,
        Some("existing") => Folder::Existing(handle(args, "folder_ref")?),
        Some("same_as") => Folder::SameAs(target(args, "playlist_ref")?),
        _ => bail!("folder kind must be root, existing, or same_as"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::roon::native::playlists::{self, Match, Order};
    use serde_json::json;

    #[test]
    fn playlist_move_keeps_the_revision_count_and_occurrence_identity() {
        let item = json!({"handle": {"epoch": 5, "oid": 12}});
        let anchor = json!({"handle": {"epoch": 5, "oid": 13}});
        let playlist =
            json!({"handle": {"epoch": 5, "oid": 2}, "profile": "a1", "revision": "snapshot"});
        let mut args = json!({
            "playlist_ref": {"target": &playlist}, "count": 10,
            "items": [{"offset": 0, "item_ref": &item}],
            "placement": "after", "relative": {"offset": 9, "item_ref": &anchor},
        });
        assert_eq!(
            build("move_playlist_items", "zone", &args).unwrap(),
            Request::Playlists(Action::MoveItems {
                target: Target {
                    handle: Handle::from_item(&playlist).unwrap(),
                    profile: "a1".into(),
                    revision: "snapshot".into(),
                },
                count: 10,
                items: vec![ItemAt {
                    offset: 0,
                    handle: Handle::from_item(&item).unwrap()
                }],
                placement: Placement::After,
                relative: ItemAt {
                    offset: 9,
                    handle: Handle::from_item(&anchor).unwrap()
                },
            }),
        );
        args["items"][0].as_object_mut().unwrap().remove("offset");
        assert!(build("move_playlist_items", "zone", &args).is_err());
        args["items"][0]["offset"] = json!(0);
        args["playlist_ref"]["target"]
            .as_object_mut()
            .unwrap()
            .remove("revision");
        assert!(build("move_playlist_items", "zone", &args).is_err());
    }

    #[test]
    fn smart_playlist_focus_resolves_genre_refs_without_dropping_other_filters() {
        let genre = json!({"handle": {"epoch": 5, "oid": 8}});
        let mut args = json!({
            "profile_id": "a1", "name": "Seventies jazz", "focus": {
                "genres": {"require": [&genre]}, "genres_mode": "All",
                "sources": {"require": ["Local"]},
                "formats": {"require": ["Flac"]},
                "decades": {"first": 1970, "last": 1970},
                "played": {"exclude": 30},
                "order": {"sort": "Year", "direction": "Descending"},
            }
        });
        let preview = build("preview_smart_playlist", "zone", &args).unwrap();
        assert!(!preview.is_write());
        assert_eq!(
            preview,
            Request::Playlists(Action::PreviewSmart {
                profile: "a1".into(),
                name: "Seventies jazz".into(),
                focus: Box::new(Focus {
                    genres: Filter {
                        require: vec![Handle::from_item(&genre).unwrap()],
                        exclude: vec![]
                    },
                    genres_mode: Match::All,
                    formats: Filter {
                        require: vec![playlists::FileFormat::Flac],
                        exclude: vec![
                            playlists::FileFormat::Qobuz,
                            playlists::FileFormat::Tidal,
                            playlists::FileFormat::Kkbox
                        ],
                    },
                    decades: Some(playlists::Decades {
                        first: 1970,
                        last: 1970
                    }),
                    played: playlists::Window {
                        require: None,
                        exclude: Some(30)
                    },
                    order: Order {
                        sort: playlists::Sort::Year,
                        direction: playlists::Direction::Descending,
                        seed: None
                    },
                    ..Focus::default()
                }),
            }),
        );
        args["focus"]["genre"] = json!({"require": [&genre]});
        assert!(build("create_smart_playlist", "zone", &args).is_err());
        args["focus"].as_object_mut().unwrap().remove("genre");
        args["focus"]["genres"]["require"] = json!(["unresolved-ref"]);
        assert!(build("create_smart_playlist", "zone", &args).is_err());
    }

    #[test]
    fn smart_folder_move_needs_an_explicit_destination() {
        let playlist =
            json!({"handle": {"epoch": 5, "oid": 2}, "profile": "a1", "revision": "snapshot"});
        let folder = json!({"handle": {"epoch": 5, "oid": 9}});
        let mut args = json!({
            "playlist_ref": &playlist,
            "change": {"kind": "move", "folder": {"kind": "existing", "folder_ref": &folder}},
        });
        assert_eq!(
            build("update_smart_playlist", "zone", &args).unwrap(),
            Request::Playlists(Action::UpdateSmart {
                target: Target {
                    handle: Handle::from_item(&playlist).unwrap(),
                    profile: "a1".into(),
                    revision: "snapshot".into(),
                },
                change: SmartChange::Move(Folder::Existing(Handle::from_item(&folder).unwrap())),
            }),
        );
        args["change"]["folder"]
            .as_object_mut()
            .unwrap()
            .remove("folder_ref");
        assert!(build("update_smart_playlist", "zone", &args).is_err());
        args["change"]["folder"]["kind"] = json!("root");
        assert!(matches!(
            build("preview_smart_playlist_update", "zone", &args),
            Ok(Request::Playlists(Action::PreviewUpdate {
                change: SmartChange::Move(Folder::Root),
                ..
            }))
        ));
    }
}
