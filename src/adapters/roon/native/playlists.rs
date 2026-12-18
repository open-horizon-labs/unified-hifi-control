//! Native library playlists. The catalogue, not an old graph object or a browse
//! title, is authoritative. A target is valid only for the profile and snapshot
//! returned by List. Item positions are checked separately against a fresh query.
use super::{Graph, Handle, Method, Object, Reader, Schema, Session, Writer};
use anyhow::{bail, ensure, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

mod focus;
mod items;
mod smart;
pub use focus::{
    AlbumType, Decades, Direction, FileFormat, Filter, Focus, Match, Order, Sort, Source, Window,
};
pub use smart::{Folder, SmartChange};

const PAGE: u32 = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
pub enum Kind {
    Plain,
    Smart,
    External,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Target {
    pub profile: String,
    pub handle: Handle,
    pub revision: String,
}

impl Target {
    /// From a List entry or a confirmed write's playlist. Validation against
    /// the live catalogue happens at execution, not at deserialization.
    pub fn from_item(item: &Value) -> Option<Self> {
        let t = item.get("target")?;
        Some(Self {
            profile: t.get("profile")?.as_str()?.into(),
            handle: Handle::from_item(t)?,
            revision: t.get("revision")?.as_str()?.into(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ItemAt {
    pub offset: u32,
    pub handle: Handle,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Placement {
    Before,
    After,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    List {
        profile: String,
        kind: Option<Kind>,
        offset: u32,
        limit: u32,
    },
    Detail {
        target: Target,
    },
    Items {
        target: Target,
        offset: u32,
        limit: u32,
    },
    /// Empty titles returns a native sample. Otherwise align official browse
    /// rows to the sample, without guessing at ambiguous out-of-order titles.
    Artists {
        target: Target,
        titles: Vec<String>,
        max_tracks: u32,
    },
    Genres {
        profile: String,
        offset: u32,
        limit: u32,
    },
    Folders {
        profile: String,
    },
    Create {
        profile: String,
        name: String,
    },
    Rename {
        target: Target,
        name: String,
    },
    Delete {
        target: Target,
        kind: Kind,
    },
    AppendTracks {
        target: Target,
        tracks: Vec<Handle>,
    },
    AppendAlbums {
        target: Target,
        albums: Vec<Handle>,
    },
    MoveItems {
        target: Target,
        count: u32,
        items: Vec<ItemAt>,
        placement: Placement,
        relative: ItemAt,
    },
    RemoveItems {
        target: Target,
        count: u32,
        items: Vec<ItemAt>,
    },
    PreviewSmart {
        profile: String,
        name: String,
        focus: Box<Focus>,
    },
    CreateSmart {
        profile: String,
        name: String,
        focus: Box<Focus>,
    },
    /// One migration unit: return an exact existing match, or create it. Never
    /// replace a namesake. The caller owns the original until confirmation.
    ImportSmart {
        profile: String,
        name: String,
        focus: Box<Focus>,
    },
    PreviewUpdate {
        target: Target,
        change: SmartChange,
    },
    UpdateSmart {
        target: Target,
        change: SmartChange,
    },
}

impl Action {
    pub(super) fn is_write(&self) -> bool {
        !matches!(
            self,
            Self::List { .. }
                | Self::Detail { .. }
                | Self::Items { .. }
                | Self::Artists { .. }
                | Self::Genres { .. }
                | Self::Folders { .. }
                | Self::PreviewSmart { .. }
                | Self::PreviewUpdate { .. }
        )
    }

    pub(super) async fn execute(&self, s: &mut Session) -> Result<Value> {
        use Action::*;
        let profile = match self {
            List { profile, .. }
            | Genres { profile, .. }
            | Folders { profile }
            | Create { profile, .. }
            | PreviewSmart { profile, .. }
            | CreateSmart { profile, .. }
            | ImportSmart { profile, .. } => profile,
            Detail { target }
            | Items { target, .. }
            | Artists { target, .. }
            | Rename { target, .. }
            | Delete { target, .. }
            | AppendTracks { target, .. }
            | AppendAlbums { target, .. }
            | MoveItems { target, .. }
            | RemoveItems { target, .. }
            | PreviewUpdate { target, .. }
            | UpdateSmart { target, .. } => &target.profile,
        };
        let (owner, pid) = s.profile(profile)?;
        if let Genres { offset, limit, .. } = self {
            return smart::genres(s, *offset, *limit);
        }
        // Drain pending pushes before comparing a revision, not after forming
        // the write. Child operations recheck if another read intervenes.
        s.settle(30).await?;
        let svc = s.root("Playlists")?;
        s.wait_for(3000, |g| catalogue(g, svc).ok().map(|_| ()))
            .await?;
        ensure!(s.profile(profile)?.0 == owner, "playlist profile changed");
        let ctx = ContextIds { owner, svc, pid };
        match self {
            List {
                kind,
                offset,
                limit,
                ..
            } => {
                check_limit(*limit)?;
                let mut total = 0;
                let mut playlists = Vec::new();
                for (at, p) in catalogue(&s.graph, svc)?.into_iter().enumerate() {
                    if !visible(p, owner) || kind.is_some_and(|k| k != classify(p)) {
                        continue;
                    }
                    if total >= *offset && playlists.len() < *limit as usize {
                        let mut row = summary(s, p, profile)?;
                        row["index"] = json!(at);
                        playlists.push(row);
                    }
                    total += 1;
                }
                Ok(json!({"total":total,"offset":offset,"playlists":playlists}))
            }
            Detail { target } => {
                let p = ctx.get(s, target, None)?;
                let mut value = summary(s, p, profile)?;
                value["description"] = p.field("Description").clone();
                if classify(p) == Kind::Smart {
                    value["criteria"] = smart::detail(s, p);
                }
                Ok(value)
            }
            Items {
                target,
                offset,
                limit,
            } => items::page(s, &ctx, target, *offset, *limit).await,
            Artists {
                target,
                titles,
                max_tracks,
            } => items::artists(s, &ctx, target, titles, *max_tracks).await,
            Genres { .. } => unreachable!("handled without the catalogue"),
            Folders { .. } => smart::folders(s, &ctx),
            Create { name, .. } => {
                check_name(s, svc, name, None)?;
                let args = Writer::new()
                    .long(owner)
                    .string(name)
                    .string("")
                    .bool(false)
                    .finish();
                let oid = s.object_call(svc, Method::CreatePlaylist, args).await?;
                s.wait_for(3000, |g| {
                    let p = by_oid(g, svc, oid)?;
                    (visible(p, owner)
                        && classify(p) == Kind::Plain
                        && p.field("Name") == name.as_str())
                    .then_some(())
                })
                .await
                .context(
                    "creation accepted but new playlist not observed; refresh before retrying",
                )?;
                confirmed(s, &ctx, oid, profile)
            }
            Rename { target, name } => {
                let p = ctx.get(s, target, Some(Kind::Plain))?;
                let oid = p.oid;
                let id = playlist_id(p)?.to_owned();
                check_name(s, svc, name, Some(oid))?;
                ensure!(
                    p.field("Name") != name.as_str(),
                    "playlist already has this name"
                );
                let args = Writer::new().long(oid).string(name).bool(false).finish();
                s.call(svc, Method::RenamePlaylist, args).await?;
                s.wait_for(3000, |g| {
                    let p = by_oid(g, svc, oid)?;
                    (visible(p, owner)
                        && playlist_id(p).ok()? == id
                        && classify(p) == Kind::Plain
                        && p.field("Name") == name.as_str())
                    .then_some(())
                })
                .await
                .context("rename accepted but not observed; refresh before retrying")?;
                confirmed(s, &ctx, oid, profile)
            }
            Delete { target, kind } => {
                let p = ctx.get(s, target, Some(*kind))?;
                ensure!(
                    p.field("IsReadOnly") != true,
                    "cannot delete a read-only playlist"
                );
                if *kind == Kind::Smart {
                    focus::read(s, p)?;
                }
                let id = playlist_id(p)?.to_owned();
                let oid = p.oid;
                s.call(
                    svc,
                    Method::DeletePlaylist,
                    Writer::new().long(oid).finish(),
                )
                .await?;
                s.wait_for(3000, |g| catalogue(g,svc).ok()?.iter().all(|p| p.oid != oid && p.field("PlaylistId") != id.as_str()).then_some(())).await
                    .context("delete accepted but playlist disappearance not observed; refresh before retrying")?;
                Ok(json!({"status":"confirmed","id":id}))
            }
            AppendTracks { target, tracks } => items::append(s, &ctx, target, tracks, false).await,
            AppendAlbums { target, albums } => items::append(s, &ctx, target, albums, true).await,
            MoveItems {
                target,
                count,
                items,
                placement,
                relative,
            } => {
                items::edit(
                    s,
                    &ctx,
                    target,
                    *count,
                    items,
                    Some((*placement, *relative)),
                )
                .await
            }
            RemoveItems {
                target,
                count,
                items,
            } => items::edit(s, &ctx, target, *count, items, None).await,
            PreviewSmart { name, focus, .. }
            | CreateSmart { name, focus, .. }
            | ImportSmart { name, focus, .. } => {
                smart::create(s, &ctx, profile, name, focus, self).await
            }
            PreviewUpdate { target, change } | UpdateSmart { target, change } => {
                smart::update(s, &ctx, target, change, self.is_write()).await
            }
        }
    }
}

struct ContextIds {
    owner: u64,
    svc: u64,
    pid: Vec<u8>,
}

impl ContextIds {
    fn get<'a>(&self, s: &'a Session, target: &Target, write: Option<Kind>) -> Result<&'a Object> {
        let oid = s.resolve(target.handle, &["Playlist"])?;
        ensure!(
            s.profile(&target.profile)?.0 == self.owner && s.root("Playlists")? == self.svc,
            "playlist service or profile changed"
        );
        let p = by_oid(&s.graph, self.svc, oid).context("playlist no longer listed")?;
        ensure!(
            visible(p, self.owner),
            "playlist belongs to a different profile"
        );
        ensure!(
            revision(&s.graph, p, &target.profile)? == target.revision,
            "playlist changed; reopen it"
        );
        if let Some(kind) = write {
            writable(&s.graph, p, self.owner, kind)?;
        }
        Ok(p)
    }
}

fn check_limit(limit: u32) -> Result<()> {
    ensure!(
        (1..=PAGE).contains(&limit),
        "playlist page size must be 1..={PAGE}"
    );
    Ok(())
}

fn classify(p: &Object) -> Kind {
    if p.field("Type") == 15
        || p.fields.contains_key("AlbumCriteria")
        || p.fields.contains_key("TrackCriteria")
    {
        Kind::Smart
    } else if p.field("Type") == 5 {
        Kind::Plain
    } else {
        Kind::External
    }
}

fn visible(p: &Object, owner: u64) -> bool {
    p.field("Profile").is_null() || p.reference("Profile") == Some(owner)
}

fn writable(graph: &Graph, p: &Object, owner: u64, kind: Kind) -> Result<()> {
    ensure!(visible(p, owner), "wrong playlist owner");
    if !p.field("ProfileId").is_null() {
        let expected = graph
            .get(owner)
            .context("missing playlist profile")?
            .field("ProfileId");
        ensure!(
            expected.is_string() && expected == p.field("ProfileId"),
            "wrong playlist profile ID"
        );
    }
    if p.field("Profile").is_null() {
        // Some Cores omit the profile. Never guess which member of a household
        // owns such a list when more than one profile exists.
        let mut profiles = graph.of_type("Profile");
        ensure!(
            profiles.next().is_some_and(|x| x.loaded && x.oid == owner)
                && profiles.next().is_none(),
            "ambiguous playlist owner"
        );
        for account in graph.of_type("Account") {
            if let Some(list) = account.reference("Profiles") {
                let profiles = graph
                    .get(list)
                    .filter(|x| x.loaded)
                    .context("playlist owner list not loaded")?;
                ensure!(
                    profiles.field("$count") == 1 && profiles.field("$items")[0]["$ref"] == owner,
                    "unknown playlist owner in household"
                );
            }
        }
    }
    ensure!(classify(p) == kind, "playlist kind changed");
    match kind {
        Kind::External => bail!("not a writable library playlist"),
        Kind::Plain => ensure!(
            p.field("IsReadOnly").is_null() || p.field("IsReadOnly") == false,
            "playlist is read-only"
        ),
        // Roon reports the generated items as read-only, including on the
        // owner's editable smart playlists. Only the parameters can change.
        Kind::Smart => ensure!(p.field("Type") == 15, "ambiguous smart playlist type"),
    }
    Ok(())
}

fn playlist_id(p: &Object) -> Result<&str> {
    let id = p
        .field("PlaylistId")
        .as_str()
        .context("missing playlist ID")?;
    ensure!(
        (2..=64).contains(&id.len())
            && id.len().is_multiple_of(2)
            && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid playlist ID"
    );
    Ok(id)
}

fn catalogue(g: &Graph, svc: u64) -> Result<Vec<&Object>> {
    let list = g
        .get(svc)
        .filter(|x| x.loaded && x.kind == "Playlists")
        .and_then(|x| x.reference("AllPlaylists"))
        .and_then(|id| g.get(id))
        .filter(|x| x.loaded)
        .context("playlist catalogue unavailable")?;
    let entries = list
        .field("$items")
        .as_array()
        .context("playlist list missing")?;
    ensure!(
        list.field("$count").as_u64() == Some(entries.len() as u64),
        "incomplete playlist catalogue"
    );
    let mut ids = HashSet::with_capacity(entries.len());
    entries
        .iter()
        .map(|entry| {
            let p = entry
                .get("$ref")
                .and_then(Value::as_u64)
                .and_then(|id| g.get(id))
                .filter(|p| p.loaded && p.kind == "Playlist" && p.field("Name").is_string())
                .context("playlist not loaded")?;
            ensure!(ids.insert(playlist_id(p)?), "duplicate playlist ID");
            Ok(p)
        })
        .collect()
}

fn by_oid(g: &Graph, svc: u64, oid: u64) -> Option<&Object> {
    catalogue(g, svc).ok()?.into_iter().find(|p| p.oid == oid)
}

fn check_name(s: &Session, svc: u64, name: &str, except: Option<u64>) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name.trim() == name
            && name.chars().count() <= 200
            && !name.chars().any(char::is_control),
        "invalid playlist name"
    );
    ensure!(
        !catalogue(&s.graph, svc)?
            .iter()
            .any(|p| Some(p.oid) != except && p.field("Name") == name),
        "playlist name already in use"
    );
    Ok(())
}

fn revision(g: &Graph, p: &Object, profile: &str) -> Result<String> {
    let mut hash = Sha256::new();
    // Hash the referenced content too: the Core can change criteria in place
    // without changing either the playlist or criteria object identity.
    hash.update(serde_json::to_vec(&(profile, p.oid, &p.fields))?);
    for key in ["AlbumCriteria", "TrackCriteria"] {
        let data = p.reference(key).and_then(|id| g.get(id)).map(|o| &o.fields);
        if let Some(fields) = data {
            hash.update(serde_json::to_vec(fields)?);
        }
        if let Some(order) = data
            .and_then(|f| f.get("Ordering"))
            .or_else(|| p.field(key).get("Ordering"))
            .and_then(|o| o.get("$ref"))
            .and_then(Value::as_u64)
            .and_then(|id| g.get(id))
        {
            hash.update(serde_json::to_vec(&order.fields)?);
        }
    }
    Ok(hex::encode(hash.finalize()))
}

fn summary(s: &Session, p: &Object, profile: &str) -> Result<Value> {
    let tracks = p
        .field("TrackCount")
        .as_u64()
        .or_else(|| p.field("ItemCount").as_u64());
    Ok(
        json!({"target": {"profile":profile,"handle":s.handle(p.oid),"revision":revision(&s.graph,p,profile)?},
        "id":playlist_id(p)?,"name":p.field("Name"),"kind":classify(p),"type":p.field("Type"),
        "tracks":tracks,"albums":p.field("AlbumCount"),"items":p.field("ItemCount"),
        "read_only":p.field("IsReadOnly"),"playable":p.field("IsPlayable"),
        "folder_id":p.field("PlaylistFolderId"),"images":items::images(&s.graph,p)}),
    )
}

fn confirmed(s: &Session, ctx: &ContextIds, oid: u64, profile: &str) -> Result<Value> {
    let p = by_oid(&s.graph, ctx.svc, oid).context("playlist no longer listed")?;
    ensure!(
        visible(p, ctx.owner) && s.profile(profile)?.0 == ctx.owner,
        "playlist owner changed"
    );
    Ok(json!({"status":"confirmed","playlist":summary(s,p,profile)?}))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn object(oid: u64, kind: &str, fields: Value) -> Object {
        Object {
            oid,
            type_id: 1,
            kind: kind.to_owned(),
            loaded: true,
            fields: fields.as_object().unwrap().clone(),
        }
    }
    #[test]
    fn ownership_and_kind_cannot_be_inferred_from_a_name() {
        let mut graph = Graph::default();
        let mut p = object(
            42,
            "Playlist",
            json!({"Name":"Folk","Profile":{"$ref":7},"Type":5}),
        );
        assert!(writable(&graph, &p, 8, Kind::Plain).is_err());
        assert!(writable(&graph, &p, 7, Kind::Plain).is_ok());
        p.fields.insert("AlbumCriteria".into(), json!({"$ref":9}));
        assert!(writable(&graph, &p, 7, Kind::Plain).is_err());
        assert!(writable(&graph, &p, 7, Kind::Smart).is_err());
        p.fields.insert("Type".into(), json!(15));
        assert!(writable(&graph, &p, 7, Kind::Plain).is_err());
        p.fields.remove("Profile");
        for id in [7, 8] {
            graph.objects.insert(id, object(id, "Profile", json!({})));
        }
        assert!(writable(&graph, &p, 7, Kind::Smart).is_err());
    }
    #[test]
    fn in_place_criteria_edit_invalidates_the_open_target() {
        let mut graph = Graph::default();
        let p = object(
            42,
            "Playlist",
            json!({"Name":"Folk","AlbumCriteria":{"$ref":9}}),
        );
        graph
            .objects
            .insert(9, object(9, "AlbumQueryCriteria", json!({"GenresMode":1})));
        let before = revision(&graph, &p, "ab").unwrap();
        graph
            .objects
            .get_mut(&9)
            .unwrap()
            .fields
            .insert("GenresMode".into(), json!(0));
        assert_ne!(before, revision(&graph, &p, "ab").unwrap());
    }
}
