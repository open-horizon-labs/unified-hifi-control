//! Profile-scoped native operations. Profile references and ProfileId (Sooid)
//! are different wire arguments. Never substitute a household/default profile.

use super::{Graph, Handle, Method, Object, Reader, Schema, Session, Writer};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Map, Value};

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Profiles,
    CreateProfile {
        name: String,
    },
    RenameProfile {
        profile_id: String,
        name: String,
    },
    /// A native Album/AlbumLite or Track/TrackLite, not a title or query position.
    Marks {
        profile_id: String,
        item: Handle,
    },
    SetMark {
        profile_id: String,
        item: Handle,
        state: Mark,
    },
    LibraryStatus {
        profile_id: String,
        album: Handle,
    },
    AddToLibrary {
        profile_id: String,
        album: Handle,
    },
    ListenLater {
        profile_id: String,
        languages: Vec<String>,
        filter: LaterFilter,
        offset: u32,
        limit: u32,
    },
    ListenLaterState {
        profile_id: String,
        album: Handle,
    },
    SetListenLater {
        profile_id: String,
        album: Handle,
        state: LaterState,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Mark {
    Clear = 0,
    Favorite = 1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum LaterState {
    Removed = 0,
    Pending = 1,
    Played = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaterFilter {
    All,
    Pending,
    Played,
}

impl Action {
    pub(super) fn is_write(&self) -> bool {
        !matches!(
            self,
            Self::Profiles
                | Self::Marks { .. }
                | Self::LibraryStatus { .. }
                | Self::ListenLater { .. }
                | Self::ListenLaterState { .. }
        )
    }

    pub(super) async fn execute(&self, s: &mut Session) -> Result<Value> {
        match self {
            Self::Profiles => {
                let rows = profiles(&s.graph)?
                    .into_iter()
                    .map(profile_view)
                    .collect::<Result<Vec<_>>>()?;
                Ok(json!({"profiles":rows}))
            }
            Self::CreateProfile { name } => change_profile(s, None, name).await,
            Self::RenameProfile { profile_id, name } => {
                change_profile(s, Some(profile_id), name).await
            }
            Self::Marks { profile_id, item } => marks(s, profile_id, *item, None).await,
            Self::SetMark {
                profile_id,
                item,
                state,
            } => marks(s, profile_id, *item, Some(*state)).await,
            Self::LibraryStatus { profile_id, album } => {
                library(s, profile_id, *album, false).await
            }
            Self::AddToLibrary { profile_id, album } => library(s, profile_id, *album, true).await,
            Self::ListenLater {
                profile_id,
                languages,
                filter,
                offset,
                limit,
            } => {
                ensure!(
                    (1..=1000).contains(limit),
                    "Listen Later limit must be 1–1000"
                );
                let list = read_later(s, profile_id, languages).await?;
                let mut rows = list.entries(&s.graph, profile_id)?;
                rows.retain(|row| match filter {
                    LaterFilter::All => true,
                    LaterFilter::Pending => row.state == LaterState::Pending,
                    LaterFilter::Played => row.state == LaterState::Played,
                });
                // The raw read preserves Core order; the pending and played
                // shelves are newest first, stable within a timestamp.
                if *filter != LaterFilter::All {
                    rows.sort_by_key(|row| {
                        std::cmp::Reverse(row.timestamp.unwrap_or(0) & TICKS_MASK)
                    });
                }
                let count = rows.len();
                let items: Vec<_> = rows
                    .into_iter()
                    .skip(*offset as usize)
                    .take(*limit as usize)
                    .map(|row| row.view(s))
                    .collect();
                Ok(json!({"profile_id":profile_id,"count":count,"offset":offset,"items":items}))
            }
            Self::ListenLaterState { profile_id, album } => {
                later_state(s, profile_id, *album, None).await
            }
            Self::SetListenLater {
                profile_id,
                album,
                state,
            } => later_state(s, profile_id, *album, Some(*state)).await,
        }
    }
}

fn complete_items(list: &Object) -> Result<&[Value]> {
    let rows = list
        .field("$items")
        .as_array()
        .context("Expected a native list")?;
    ensure!(
        list.loaded && list.field("$count").as_u64() == Some(rows.len() as u64),
        "Incomplete native list"
    );
    Ok(rows)
}

fn reference(value: &Value) -> Result<u64> {
    value
        .get("$ref")
        .and_then(Value::as_u64)
        .filter(|id| *id >= 2)
        .context("Expected a native object reference")
}

fn loaded<'a>(g: &'a Graph, oid: u64, allowed: &[&str]) -> Result<&'a Object> {
    let obj = g.get(oid).context("Native object missing")?;
    ensure!(
        obj.loaded && allowed.contains(&obj.kind.as_str()),
        "Wrong or incomplete native object"
    );
    Ok(obj)
}

// Account.Profiles supersedes the initial root snapshot, including when empty.
// A stale object retained elsewhere in the graph is not evidence of membership.
fn profiles(g: &Graph) -> Result<Vec<&Object>> {
    let mut accounts = g.of_type("Account");
    if let Some(account) = accounts.next() {
        ensure!(
            account.loaded && accounts.next().is_none(),
            "No unique loaded account"
        );
        if let Some(value) = account.fields.get("Profiles") {
            let list = g
                .get(reference(value)?)
                .context("Profile list not loaded")?;
            return complete_items(list)?
                .iter()
                .map(|v| loaded(g, reference(v)?, &["Profile"]))
                .collect();
        }
    }
    Ok(g.of_type("Profile").filter(|p| p.loaded).collect())
}

fn profile_view(p: &Object) -> Result<Value> {
    let id = p.field("ProfileId").as_str().context("Missing ProfileId")?;
    ensure!(
        !id.is_empty() && id.len() % 2 == 0 && id.bytes().all(|c| c.is_ascii_hexdigit()),
        "Invalid ProfileId"
    );
    Ok(json!({"id":id,"name":p.field("Name").as_str()}))
}

pub(super) fn profile(s: &Session, id: &str) -> Result<(u64, Vec<u8>)> {
    let (oid, pid) = s.profile(id)?;
    ensure!(
        !pid.is_empty()
            && profiles(&s.graph)?
                .iter()
                .any(|p| p.oid == oid && p.field("ProfileId").as_str() == Some(id)),
        "Profile is no longer on this account"
    );
    Ok((oid, pid))
}

fn name_arg(name: &str) -> Result<Vec<u8>> {
    ensure!(
        !name.trim().is_empty() && name.len() <= 256 && !name.chars().any(char::is_control),
        "Invalid profile name"
    );
    Ok(Writer::new().string(name).finish())
}

async fn change_profile(s: &mut Session, id: Option<&str>, name: &str) -> Result<Value> {
    let field = [("Name", name_arg(name)?)];
    let oid = if let Some(id) = id {
        let (oid, _) = profile(s, id)?;
        if loaded(&s.graph, oid, &["Profile"])?.field("Name") != name {
            let args = s.inline(Schema::ProfileEdit, &field)?;
            s.call(oid, Method::EditProfile, args).await?;
        }
        oid
    } else {
        let account = s.root("Account")?;
        let previous: Vec<_> = profiles(&s.graph)?.iter().map(|p| p.oid).collect();
        let args = s.inline(Schema::ProfileCreate, &field)?;
        let oid = s.object_call(account, Method::CreateProfile, args).await?;
        ensure!(
            !previous.contains(&oid),
            "CreateProfile returned an existing profile"
        );
        oid
    };
    let shown = s
        .wait_for(5000, |g| {
            let p = g.get(oid)?;
            if p.field("Name") != name || id.is_some_and(|id| p.field("ProfileId") != id) {
                return None;
            }
            if !profiles(g).ok()?.iter().any(|p| p.oid == oid) {
                return None;
            }
            profile_view(p).ok()
        })
        .await
        .context("Profile change not observed on the account")?;
    Ok(json!({"status":"confirmed", "profile":shown}))
}

const ALBUM: &[&str] = &["Album", "AlbumLite"];
const TRACK: &[&str] = &["Track", "TrackLite"];

fn album_id(album: &Object) -> Result<u64> {
    album
        .field("AlbumId")
        .as_u64()
        .filter(|&id| id != 0)
        .context("Album has no native AlbumId")
}

fn resolve_album(s: &Session, handle: Handle) -> Result<&Object> {
    let oid = s.resolve(handle, ALBUM)?;
    loaded(&s.graph, oid, ALBUM)
}

// ProfileData<bool> is the body of a LengthPrefixed member. An absent profile
// is false only after the entire map, including other profiles, parses exactly.
fn profile_bool(body: &[u8], profile_id: &[u8]) -> Result<bool> {
    let mut r = Reader::new(body);
    let count = r.flex()?;
    ensure!(
        count as usize <= r.remaining() / 2,
        "Invalid ProfileData count"
    );
    let mut found = None;
    for _ in 0..count {
        let key = r.sooid()?;
        let value = match r.byte()? {
            0 => false,
            1 => true,
            _ => bail!("Invalid ProfileData flag"),
        };
        if key == profile_id && found.is_none() {
            found = Some(value);
        }
    }
    ensure!(r.remaining() == 0, "Trailing ProfileData");
    Ok(found.unwrap_or(false))
}

fn flag(g: &Graph, obj: &Object, member: &str, pid: &[u8]) -> Result<Option<bool>> {
    if let Some(value) = obj.fields.get(member) {
        let body = hex::decode(value.as_str().context("Expected profile data")?)?;
        return profile_bool(&body, pid).map(Some);
    }
    // The Core omits default values in sparse structs. Missing *schema*
    // is different: e.g. some TrackLite types don't declare IsBanned.
    let declared = g.types.get(&obj.type_id).is_some_and(|ty| {
        ty.members
            .iter()
            .any(|(name, code)| *code == 24 && name.rsplit("::").next() == Some(member))
    });
    Ok(declared.then_some(false))
}

#[derive(PartialEq)]
struct Flags {
    favorite: Option<bool>,
    banned: Option<bool>,
}

impl Flags {
    fn read(g: &Graph, obj: &Object, pid: &[u8]) -> Result<Self> {
        Ok(Self {
            favorite: flag(g, obj, "IsFavorite", pid)?,
            banned: flag(g, obj, "IsBanned", pid)?,
        })
    }

    fn shows(&self, state: Mark) -> bool {
        match state {
            Mark::Clear => self.favorite == Some(false) && self.banned == Some(false),
            Mark::Favorite => self.favorite == Some(true) && self.banned != Some(true),
        }
    }

    #[cfg(feature = "standalone")]
    fn current_change(&self, enabled: bool) -> Result<Option<Mark>> {
        ensure!(self.banned != Some(true), "This track is banned in Roon.");
        let liked = self
            .favorite
            .context("Roon didn’t report this track’s favorite status.")?;
        Ok((liked != enabled).then_some(if enabled { Mark::Favorite } else { Mark::Clear }))
    }

    fn confirms(&self, before: &Self, state: Mark) -> bool {
        if state == Mark::Clear && self.banned.is_none() {
            // TrackLite may not declare IsBanned. Only a positive transition
            // of the favorite flag itself proves removal in that schema.
            return before.banned.is_none()
                && before.favorite == Some(true)
                && self.favorite == Some(false);
        }
        self != before && self.shows(state)
    }
}

fn track_args(pid: &[u8], oid: u64, state: Mark) -> Vec<u8> {
    Writer::new()
        .sooid(pid)
        .long(oid)
        .flex(state as u32)
        .finish()
}

fn album_state_args(pid: &[u8], links: &[u8], state: u32) -> Vec<u8> {
    Writer::new().sooid(pid).bytes(links).flex(state).finish()
}

#[cfg(feature = "standalone")]
fn current_listener<'a>(g: &'a Graph, selected: &str) -> Result<&'a str> {
    let listeners = profiles(g)?;
    let choice = if selected.is_empty() {
        match listeners.as_slice() {
            [only] => Some(*only),
            _ => None,
        }
    } else {
        listeners
            .into_iter()
            .find(|p| p.field("ProfileId") == selected)
    };
    choice
        .and_then(|p| p.field("ProfileId").as_str())
        .context("Choose a Roon profile in Library.")
}

#[cfg(feature = "standalone")]
pub(super) async fn current_favorite(
    s: &mut Session,
    selected: &str,
    track: u64,
    enabled: Option<bool>,
) -> Result<Value> {
    let id = current_listener(&s.graph, selected)?.to_owned();
    let (_, pid) = profile(s, &id)?;
    let obj = loaded(&s.graph, track, TRACK)?;
    let flags = Flags::read(&s.graph, obj, &pid)?;
    if let Some(want) = enabled {
        if let Some(change) = flags.current_change(want)? {
            let item = s.handle(track);
            return marks(s, &id, item, Some(change)).await;
        }
    }
    // An already-satisfied explicit add/remove needs no write or transition.
    Ok(
        json!({"status": if enabled.is_some() { "confirmed" } else { "observed" },
              "profile_id":id, "favorite":flags.favorite, "banned":flags.banned}),
    )
}

async fn marks(s: &mut Session, id: &str, item: Handle, state: Option<Mark>) -> Result<Value> {
    let (owner, pid) = profile(s, id)?;
    let oid = s.resolve(item, &["Album", "AlbumLite", "Track", "TrackLite"])?;
    let obj = s.graph.get(oid).context("Missing mark target")?;
    let album = if ALBUM.contains(&obj.kind.as_str()) {
        Some(album_id(obj)?)
    } else {
        None
    };
    let mut observed = Flags::read(&s.graph, obj, &pid)?;
    let mut status = "observed";
    if let Some(state) = state {
        let library = s.root("Library")?;
        let (method, args) = match album {
            Some(aid) => (
                Method::FavoriteAlbums,
                album_state_args(&pid, &s.album_links(&[aid])?, state as u32),
            ),
            None => (Method::FavoriteTrack, track_args(&pid, oid, state)),
        };
        s.call(library, method, args).await?;
        // A push may precede the callback. Albums in particular may not be
        // pushed at all: never write our desired state into the object graph.
        let read = |s: &Session| -> Result<Flags> {
            let target = loaded(&s.graph, oid, if album.is_some() { ALBUM } else { TRACK })?;
            if let Some(aid) = album {
                ensure!(album_id(target)? == aid, "Mark target changed");
            }
            Flags::read(&s.graph, target, &pid)
        };
        let mut after = read(s)?;
        if !after.confirms(&observed, state) {
            s.settle(1000).await?;
            after = read(s)?;
        }
        ensure!(profile(s, id)?.0 == owner, "Profile changed during mark");
        status = if after.confirms(&observed, state) {
            "confirmed"
        } else {
            "accepted"
        };
        observed = after;
    }
    Ok(
        json!({"status":status, "profile_id":id, "handle":item, "favorite":observed.favorite, "banned":observed.banned}),
    )
}

fn add_args(profile_oid: u64, links: &[u8]) -> Vec<u8> {
    Writer::new().long(profile_oid).bytes(links).finish()
}

// A catalogue add can acquire a different library AlbumId. A library row
// must match the original AlbumId or the same release on the same service.
// Title is only a query filter, never identity or confirmation.
async fn in_library(s: &mut Session, pid: &[u8], item: Handle) -> Result<bool> {
    let album = resolve_album(s, item)?;
    if has_library_id(album) {
        return Ok(true);
    }
    let title = album
        .field("Title")
        .as_str()
        .filter(|t| !t.is_empty() && t.len() <= 4096)
        .context("No usable title for the library check")?;
    let aid = album_id(album)?;
    let release = album.field("RoonReleaseId").as_u64().filter(|&id| id > 0);
    let source = album.field("ContentSource").as_u64();
    let fields = [
        ("TextFilter", Writer::new().string(title).finish()),
        ("IncludeHidden", Writer::new().bool(true).finish()),
    ];
    let criteria = s.inline(Schema::AlbumQueryCriteria, &fields)?;
    let library = s.root("Library")?;
    let page = s
        .page(library, Method::AlbumQuery, pid, criteria, 0, 100)
        .await?;
    library_match(&page, aid, release, source)
}

fn library_match(
    page: &Value,
    aid: u64,
    release: Option<u64>,
    source: Option<u64>,
) -> Result<bool> {
    let items = page
        .get("items")
        .and_then(Value::as_array)
        .context("Missing library page")?;
    for row in items {
        let album_id = row["AlbumId"]
            .as_u64()
            .filter(|v| *v > 0)
            .context("Unidentified library album")?;
        if album_id == aid
            || (release.is_some()
                && source.is_some()
                && row["RoonReleaseId"].as_u64() == release
                && row["ContentSource"].as_u64() == source)
        {
            return Ok(true);
        }
    }
    ensure!(
        page["total"].as_u64() == Some(items.len() as u64),
        "Library lookup incomplete"
    );
    Ok(false)
}

fn has_library_id(album: &Object) -> bool {
    album
        .field("LibraryAlbumId")
        .as_u64()
        .is_some_and(|id| id > 0)
}

async fn library(s: &mut Session, id: &str, item: Handle, add: bool) -> Result<Value> {
    let (owner, pid) = profile(s, id)?;
    let aid = album_id(resolve_album(s, item)?)?;
    let mut present = in_library(s, &pid, item).await?;
    ensure!(profile(s, id)?.0 == owner, "Library profile changed");
    let mut sent = false;
    if add && !present {
        let album = resolve_album(s, item)?;
        ensure!(album_id(album)? == aid, "Library target changed");
        ensure!(
            matches!(album.field("ContentSource").as_u64(), Some(128 | 256)),
            "Expected a TIDAL or Qobuz album"
        );
        let library = s.root("Library")?;
        let args = add_args(owner, &s.album_links(&[aid])?);
        s.send(library, Method::AddToLibrary, args).await?;
        sent = true;
        // No callback, and import can take minutes. LibraryStatus permits
        // checking again without submitting the add a second time.
        s.settle(500).await?;
        ensure!(
            profile(s, id)?.0 == owner && album_id(resolve_album(s, item)?)? == aid,
            "Library target changed after add"
        );
        present = in_library(s, &pid, item)
            .await
            .context("Add submitted; library readback failed")?;
        ensure!(
            profile(s, id)?.0 == owner,
            "Profile changed during library readback"
        );
    }
    let status = if !add {
        "observed"
    } else if present {
        "confirmed"
    } else {
        "submitted"
    };
    Ok(json!({"status":status,"profile_id":id,"album_id":aid,"in_library":present,"sent":sent}))
}

fn later_args(owner: u64, languages: &[String]) -> Result<Vec<u8>> {
    ensure!(languages.len() <= 16, "Too many languages");
    let mut body = Writer::new();
    body.flex(languages.len() as u32);
    for language in languages {
        ensure!(
            (1..=35).contains(&language.len())
                && language
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "Invalid language"
        );
        body.string(language);
    }
    Ok(Writer::new().long(owner).blob(&body.finish()).finish())
}

type Fields = Map<String, Value>;

fn check_owner(fields: &Fields, owner: u64, id: &str) -> Result<()> {
    if let Some(v) = fields.get("Profile") {
        ensure!(reference(v)? == owner, "Listen Later profile mismatch");
    }
    if let Some(v) = fields.get("ProfileId") {
        ensure!(v.as_str() == Some(id), "Listen Later ProfileId mismatch");
    }
    Ok(())
}

fn later_fields<'a>(g: &'a Graph, value: &'a Value) -> Result<&'a Fields> {
    if value.get("$ref").is_some() {
        return Ok(&loaded(g, reference(value)?, &["ListenLaterItem"])?.fields);
    }
    ensure!(
        value["$type"] == "ListenLaterItem",
        "Not a Listen Later item"
    );
    value.as_object().context("Invalid Listen Later item")
}

fn named<'a>(
    g: &'a Graph,
    fields: &Fields,
    key: &str,
    allowed: &[&str],
) -> Result<Option<&'a Object>> {
    fields
        .get(key)
        .filter(|v| !v.is_null())
        .map(|v| loaded(g, reference(v)?, allowed))
        .transpose()
}

struct LaterList {
    oid: u64,
    owner: u64,
}

impl LaterList {
    fn row<'a>(&self, g: &'a Graph, index: usize) -> Result<&'a Value> {
        let list = g.get(self.oid).context("Missing Listen Later list")?;
        complete_items(list)?
            .get(index)
            .context("Listen Later changed during read")
    }

    fn entries<'a>(&self, g: &'a Graph, id: &str) -> Result<Vec<LaterEntry<'a>>> {
        let list = g.get(self.oid).context("Missing Listen Later list")?;
        check_owner(&list.fields, self.owner, id)?;
        complete_items(list)?
            .iter()
            .map(|v| later_entry(g, v, self.owner, id))
            .collect()
    }
}

async fn read_later(s: &mut Session, id: &str, languages: &[String]) -> Result<LaterList> {
    let (owner, _) = profile(s, id)?;
    let library = s.root("Library")?;
    let oid = s
        .object_call(
            library,
            Method::GetListenLater,
            later_args(owner, languages)?,
        )
        .await?;
    let list = s.graph.get(oid).context("Missing Listen Later list")?;
    // The complete list matters even for an empty result: a missing album
    // in a truncated or unrelated list is never evidence of removal.
    let ty = &s
        .graph
        .types
        .get(&list.type_id)
        .context("Missing list type")?
        .name;
    let item = short_type(ty)
        .strip_prefix("DataList<")
        .and_then(|s| s.strip_suffix('>'));
    ensure!(
        item.map(short_type) == Some("ListenLaterItem"),
        "Wrong Listen Later list type"
    );
    check_owner(&list.fields, owner, id)?;
    let count = complete_items(list)?.len();
    let result = LaterList { oid, owner };
    for index in 0..count {
        // A callback can arrive before referenced items and their media.
        let value = result.row(&s.graph, index)?;
        if value.get("$ref").is_some() {
            let item = reference(value)?;
            s.loaded(item).await?;
        }
        let fields = later_fields(&s.graph, result.row(&s.graph, index)?)?;
        check_owner(fields, owner, id)?;
        let targets = ["Album", "Track", "Performer"]
            .map(|key| fields.get(key).filter(|v| !v.is_null()).map(reference));
        for target in targets.into_iter().flatten() {
            s.loaded(target?).await?;
        }
    }
    ensure!(profile(s, id)?.0 == owner, "Listen Later owner changed");
    Ok(result)
}

fn short_type(name: &str) -> &str {
    name.strip_prefix("Sooloos.Broker.Api.")
        .or_else(|| name.strip_prefix("Roon.Broker.Api."))
        .unwrap_or(name)
}

struct LaterEntry<'a> {
    data_type: &'a str,
    state: LaterState,
    timestamp: Option<u64>,
    text: Option<&'a str>,
    album: Option<&'a Object>,
    track: Option<&'a Object>,
    artist: Option<&'a Object>,
}

fn later_entry<'a>(g: &'a Graph, value: &'a Value, owner: u64, id: &str) -> Result<LaterEntry<'a>> {
    let fields = later_fields(g, value)?;
    check_owner(fields, owner, id)?;
    let data_type = fields
        .get("DataType")
        .and_then(Value::as_str)
        .context("Missing Listen Later item type")?;
    let state = match fields.get("State").map(Value::as_u64) {
        None | Some(Some(0)) => LaterState::Removed,
        Some(Some(1)) => LaterState::Pending,
        Some(Some(2)) => LaterState::Played,
        _ => bail!("Unknown Listen Later state"),
    };
    let album = named(g, fields, "Album", ALBUM)?;
    if data_type.eq_ignore_ascii_case("album") {
        ensure!(album.is_some(), "Missing Listen Later album");
    }
    Ok(LaterEntry {
        data_type,
        state,
        album,
        timestamp: fields.get("Timestamp").and_then(Value::as_u64),
        text: fields.get("Text").and_then(Value::as_str),
        track: named(g, fields, "Track", TRACK)?,
        artist: named(g, fields, "Performer", &["Performer", "PerformerLite"])?,
    })
}

const TICKS_MASK: u64 = (1 << 62) - 1;
const EPOCH_TICKS: u64 = 621_355_968_000_000_000;

fn image_key<'a>(g: &'a Graph, album: &'a Object) -> Option<&'a str> {
    let image = album.field("Image");
    let url = if let Some(oid) = album.reference("Image") {
        g.get(oid)?.field("Url")
    } else {
        image.get("Url")?
    };
    let (key, _) = url
        .as_str()?
        .strip_prefix("broker:///image/")?
        .split_once('.')?;
    Some(key)
}

impl LaterEntry<'_> {
    fn view(&self, s: &Session) -> Value {
        let album = self.album.map(|a| json!({
            "handle":s.handle(a.oid), "album_id":a.field("AlbumId").as_u64(),
            "title":a.field("Title").as_str(), "artist":a.field("PerformedBy").as_str(),
            "content_source":a.field("ContentSource").as_u64(), "image_key":image_key(&s.graph, a),
            "in_library":if has_library_id(a) { Some(true) } else { None }
        }));
        let track = self
            .track
            .map(|t| json!({"handle":s.handle(t.oid),"title":t.field("Title").as_str()}));
        let artist = self
            .artist
            .map(|p| json!({"handle":s.handle(p.oid),"name":p.field("Name").as_str()}));
        let at_ms = self
            .timestamp
            .and_then(|t| (t & TICKS_MASK).checked_sub(EPOCH_TICKS))
            .map(|ticks| ticks / 10_000);
        json!({"type":self.data_type,"state":self.state as u32,"at_ms":at_ms,
            "local_time":self.timestamp.is_some_and(|t| t >> 62 >= 2),
            "text":self.text,"album":album,"track":track,"artist":artist})
    }
}

fn album_state(rows: &[LaterEntry<'_>], aid: u64) -> Result<LaterState> {
    let mut found = None;
    for row in rows
        .iter()
        .filter(|r| r.data_type.eq_ignore_ascii_case("album"))
    {
        if album_id(row.album.context("Missing album")?)? == aid {
            ensure!(found.is_none(), "Ambiguous Listen Later album");
            found = Some(row.state);
        }
    }
    Ok(found.unwrap_or(LaterState::Removed))
}

async fn later_state(
    s: &mut Session,
    id: &str,
    item: Handle,
    state: Option<LaterState>,
) -> Result<Value> {
    let aid = album_id(resolve_album(s, item)?)?;
    let list = read_later(s, id, &[]).await?;
    let mut observed = album_state(&list.entries(&s.graph, id)?, aid)?;
    let mut status = "observed";
    if let Some(want) = state {
        if observed != want {
            let (owner, pid) = profile(s, id)?;
            ensure!(
                owner == list.owner && album_id(resolve_album(s, item)?)? == aid,
                "Listen Later target changed"
            );
            let args = album_state_args(&pid, &s.album_links(&[aid])?, want as u32);
            let library = s.root("Library")?;
            s.call(library, Method::SetListenLater, args).await?;
            s.settle(500).await?;
            ensure!(profile(s, id)?.0 == owner, "Listen Later owner changed");
            let after = read_later(s, id, &[])
                .await
                .context("Listen Later change accepted; readback failed")?;
            observed = album_state(&after.entries(&s.graph, id)?, aid)?;
        }
        status = if observed == want {
            "confirmed"
        } else {
            "accepted"
        };
    }
    Ok(json!({"profile_id":id,"album_id":aid,"status":status,"state":observed as u32}))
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
    fn profile_data_is_not_a_global_flag() {
        let body = [2, 1, 0xaa, 1, 1, 0xbb, 0];
        assert!(profile_bool(&body, &[0xaa]).unwrap());
        assert!(!profile_bool(&body, &[0xbb]).unwrap());
        assert!(!profile_bool(&body, &[0xcc]).unwrap());
        assert!(!profile_bool(&[0], &[0xaa]).unwrap());
        // Rouen keeps the first value, but validates even unrelated trailing entries.
        assert!(profile_bool(&[2, 1, 5, 1, 1, 5, 0], &[5]).unwrap());
        for bad in [
            &body[..6],
            &[2, 1, 0xaa, 1, 1, 0xbb, 2],
            &[0, 1],
            &[100, 1, 1],
        ] {
            assert!(profile_bool(bad, &[0xaa]).is_err());
        }
        let track = object(
            7,
            "TrackLite",
            json!({"IsFavorite":"0101aa01","IsBanned":"0101bb01"}),
        );
        let g = Graph::default();
        assert_eq!(Flags::read(&g, &track, &[0xbb]).unwrap().banned, Some(true));
        assert!(Flags::read(&g, &track, &[0xaa])
            .unwrap()
            .shows(Mark::Favorite));
        assert!(Flags::read(&g, &track, &[0xcc]).unwrap().shows(Mark::Clear));
    }

    #[test]
    fn clearing_a_tracklite_favorite_requires_an_observed_change_not_a_ban_field() {
        let g = Graph::default();
        let flags = |fields| Flags::read(&g, &object(7, "TrackLite", fields), &[0xaa]).unwrap();
        let before = flags(json!({"IsFavorite":"0101aa01"}));
        let after = flags(json!({"IsFavorite":"00"}));
        let unknown = flags(json!({}));
        let banned = flags(json!({"IsFavorite":"00","IsBanned":"0101aa01"}));
        assert!(after.confirms(&before, Mark::Clear));
        assert!(!after.confirms(&after, Mark::Clear));
        assert!(!after.confirms(&unknown, Mark::Clear));
        assert!(!unknown.confirms(&before, Mark::Clear));
        assert!(!banned.confirms(&before, Mark::Clear));
    }

    #[cfg(feature = "standalone")]
    #[test]
    fn current_favorites_do_not_guess_a_listener_or_clear_a_ban() {
        let mut g = Graph::default();
        assert!(current_listener(&g, "").is_err());
        g.objects
            .insert(2, object(2, "Profile", json!({"ProfileId":"aa"})));
        assert_eq!(current_listener(&g, "").unwrap(), "aa");
        g.objects
            .insert(3, object(3, "Profile", json!({"ProfileId":"bb"})));
        assert!(current_listener(&g, "").is_err());
        assert!(current_listener(&g, "cc").is_err());
        assert_eq!(current_listener(&g, "bb").unwrap(), "bb");

        let banned = Flags {
            favorite: Some(false),
            banned: Some(true),
        };
        assert!(banned.current_change(true).is_err());
        assert!(banned.current_change(false).is_err());
        let track = Flags {
            favorite: Some(true),
            banned: None,
        };
        assert_eq!(track.current_change(true).unwrap(), None);
        assert_eq!(track.current_change(false).unwrap(), Some(Mark::Clear));
        let unknown = Flags {
            favorite: None,
            banned: None,
        };
        assert!(unknown.current_change(true).is_err());
    }

    #[test]
    fn account_roster_excludes_stale_profiles_and_private_fields() {
        let mut g = Graph::default();
        g.objects.insert(2, object(2, "Profile", json!({"ProfileId":"aa", "Name":"A", "ScrobblerToken":"private", "BirthDate":"private"})));
        g.objects.insert(
            3,
            object(3, "Profile", json!({"ProfileId":"bb", "Name":"A"})),
        );
        g.objects
            .insert(4, object(4, "Account", json!({"Profiles":{"$ref":5}})));
        g.objects.insert(
            5,
            object(
                5,
                "DataList<Profile>",
                json!({"$items":[{"$ref":2}],"$count":1}),
            ),
        );
        let rows = profiles(&g)
            .unwrap()
            .into_iter()
            .map(profile_view)
            .collect::<Result<Vec<_>>>()
            .unwrap();
        assert_eq!(rows, [json!({"id":"aa", "name":"A"})]);
        assert!(name_arg(" \n").is_err());
        assert!(name_arg("a\0b").is_err());
        assert_eq!(name_arg("Zoë").unwrap(), [4, b'Z', b'o', 0xc3, 0xab]);
    }

    #[test]
    fn native_argument_forms_are_distinct() {
        assert_eq!(later_args(12, &[]).unwrap(), [12, 1, 0]);
        assert_eq!(
            later_args(12, &["en".into(), "fr".into()]).unwrap(),
            [12, 7, 2, 2, b'e', b'n', 2, b'f', b'r']
        );
        assert_eq!(
            track_args(&[0xaa, 0xbb], 128, Mark::Favorite),
            [2, 0xaa, 0xbb, 0x81, 0, 1]
        );
        // One inline AlbumLink, type 3, AlbumId 42, Broker 9. Includes list byte length.
        let links = [9, 1, 1, 3, 5, 1, 42, 2, 9, 0];
        assert_eq!(
            album_state_args(&[0xaa], &links, LaterState::Played as u32),
            [1, 0xaa, 9, 1, 1, 3, 5, 1, 42, 2, 9, 0, 2]
        );
        assert_eq!(add_args(12, &links), [12, 9, 1, 1, 3, 5, 1, 42, 2, 9, 0]);
    }

    #[test]
    fn library_match_requires_identity_and_a_complete_negative() {
        let mut page =
            json!({"total":1,"items":[{"AlbumId":4,"RoonReleaseId":7,"ContentSource":128}]});
        assert!(library_match(&page, 4, None, None).unwrap());
        assert!(library_match(&page, 5, Some(7), Some(128)).unwrap());
        assert!(!library_match(&page, 5, Some(7), Some(256)).unwrap());
        page["total"] = json!(42);
        assert!(library_match(&page, 5, None, None).is_err());
    }

    #[test]
    fn absence_does_not_prove_played_and_truncation_does_not_prove_removal() {
        assert_eq!(album_state(&[], 22).unwrap(), LaterState::Removed);
        for count in [-1, 1] {
            let list = object(
                5,
                "DataList<ListenLaterItem>",
                json!({"$items":[],"$count":count}),
            );
            assert!(complete_items(&list).is_err());
        }
    }

    #[test]
    fn listen_later_keeps_identity_and_owner() {
        let mut g = Graph::default();
        g.objects.insert(
            5,
            object(
                5,
                "AlbumLite",
                json!({"AlbumId":9007199254740993_u64,"Title":"Blue", "ContentSource":128}),
            ),
        );
        let mut row = json!({"$type":"ListenLaterItem","Profile":{"$ref":12},"DataType":"album","State":2,"Album":{"$ref":5}});
        assert!(later_entry(&g, &row, 2, "aa").is_err());
        let item = later_entry(&g, &row, 12, "bb").unwrap();
        assert_eq!(
            album_state(&[item], 9007199254740993).unwrap(),
            LaterState::Played
        );
        row["Album"] = json!({"$ref":6});
        assert!(later_entry(&g, &row, 12, "bb").is_err());
        row["Album"] = Value::Null;
        assert!(later_entry(&g, &row, 12, "bb").is_err());
    }
}
