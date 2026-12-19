//! Roon's native streaming browser (Rouen `streaming-*.js`). A row names an
//! object on this connection, never a title to look up again on a later one.
//! Search is Roon's unified search, not a search RPC on either provider.

use super::{library, playback, Graph, Handle, Method, Object, Reader, Schema, Session, Writer};
use anyhow::{bail, ensure, Context, Result};
use regex::Regex;
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::{borrow::Cow, collections::HashSet, fmt, sync::LazyLock};

const OBJECT: u8 = 23;
const EDITORIAL: usize = 50;
const FAVORITES: usize = 4700;
const ARTIST_ALBUMS: usize = 500;
const WAIT_MS: u64 = 8000;

#[derive(Clone, PartialEq)]
pub struct Profile(pub String);

impl fmt::Debug for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Profile([redacted])")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Service {
    Tidal,
    Qobuz,
}

/// The provider is part of each level: there is no Qobuz genre object,
/// TIDAL My Playlists call, or user-supplied genre filter on editorial lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Level {
    Tidal,
    TidalWhatsNew,
    TidalAlbums,
    TidalNewAlbums,
    TidalRecommendedAlbums,
    TidalTopAlbums,
    TidalMastersAlbums,
    TidalPlaylists,
    TidalNewPlaylists,
    TidalRecommendedPlaylists,
    TidalExclusivePlaylists,
    TidalTracks,
    TidalNewTracks,
    TidalRecommendedTracks,
    TidalTopTracks,
    TidalRising,
    TidalRisingAlbums,
    TidalRisingTracks,
    TidalMoods,
    TidalMoodPlaylists(Handle),
    TidalGenres,
    TidalGenre(Handle),
    TidalGenrePlaylists(Handle),
    TidalGenreAlbums(Handle),
    TidalGenreTracks(Handle),
    TidalFavorites,
    TidalFavoriteArtists,
    TidalFavoriteAlbums,
    TidalFavoriteTracks,
    Qobuz,
    QobuzNewReleases,
    QobuzNewAlbums,
    QobuzStillTrendingAlbums,
    QobuzPressAwardsAlbums,
    QobuzTopAlbums,
    QobuzPlaylists,
    QobuzNewPlaylists,
    QobuzFocusPlaylists,
    QobuzListeningWithPlaylists,
    QobuzLabelStoriesPlaylists,
    QobuzMoodPlaylists,
    QobuzEventPlaylists,
    QobuzTaste,
    QobuzIdealDiscographyAlbums,
    QobuzQobuzissimesAlbums,
    QobuzMine,
    QobuzMyPlaylists,
    QobuzFavoriteArtists,
    QobuzFavoriteAlbums,
    QobuzFavoriteTracks,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Artist {
    Performer(Handle),
    /// An inline favorite has no object id. Verify the original service,
    /// position and identity again before using the server's PerformerId.
    InlineFavorite {
        owner: Handle,
        position: u32,
        performer_id: u64,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Offered,
    Browse {
        level: Level,
        offset: u32,
        limit: u32,
    },
    PerformerAlbums {
        service: Service,
        artist: Artist,
    },
    Album {
        lite: Handle,
    },
    Playlist {
        profile: Profile,
        playlist: Handle,
        offset: u32,
        limit: u32,
    },
    Search {
        profile: Profile,
        terms: String,
    },
    SearchArtist {
        profile: Profile,
        performer: Handle,
        offset: u32,
        limit: u32,
    },
    Play {
        profile: Profile,
        zone: String,
        selection: Play,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    Now,
    Next,
    Queue,
}

/// Exactly the combinations in streaming-play and streaming-search-open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Play {
    Track(Handle, Placement),
    Album(Handle, Placement),
    Playlist(Handle, Placement),
    ShufflePlaylist(Handle),
    ShuffleArtist(Handle),
    ArtistRadio(Handle),
    AlbumRadio(Handle),
    PlaylistRadio(Handle),
}

impl Action {
    pub(super) fn is_write(&self) -> bool {
        matches!(self, Self::Play { .. })
    }

    pub(super) async fn execute(&self, s: &mut Session) -> Result<Value> {
        match self {
            Self::Offered => offered(s),
            Self::Browse {
                level,
                offset,
                limit,
            } => browse(s, *level, *offset, *limit).await,
            Self::PerformerAlbums { service, artist } => {
                performer_albums(s, *service, *artist).await
            }
            Self::Album { lite } => album(s, *lite).await,
            Self::Playlist {
                profile,
                playlist,
                offset,
                limit,
            } => {
                let oid = s.resolve(*playlist, &["Playlist"])?;
                let (owner, pid) = s.profile(&profile.0)?;
                check_playlist(&s.graph, oid, owner)?;
                ensure!(
                    (1..=100).contains(limit) && *offset <= 10_000 - *limit,
                    "invalid streaming playlist page"
                );
                let criteria = s.inline(Schema::PlaylistItemQueryCriteria, &[language()])?;
                let page = s
                    .page(oid, Method::PlaylistItems, &pid, criteria, *offset, *limit)
                    .await?;
                check_playlist(&s.graph, oid, owner)?;
                let mut result = json!({"kind":"playlist", "handle":playlist, "title":name(s,oid)?, "menu":"Play Playlist",
                    "actions":["play_now","shuffle","play_next","queue","radio"]});
                fill_page(s, &mut result, &page, *offset, *limit, Kind::Track).await?;
                Ok(result)
            }
            Self::Search { profile, terms } => search(s, profile, terms).await,
            Self::SearchArtist {
                profile,
                performer,
                offset,
                limit,
            } => {
                let oid = s.resolve(*performer, &["PerformerLite"])?;
                let library = s.root("Library")?;
                let (_, pid) = s.profile(&profile.0)?;
                ensure!(
                    (1..=100).contains(limit) && offset.checked_add(*limit).is_some(),
                    "invalid artist page"
                );
                // Search artists use the library's main-performer criterion, not
                // the provider's numeric PerformerId. Title, ascending.
                let order = s.inline(
                    Schema::AlbumQueryOrdering,
                    &[
                        ("Ordering", Writer::new().int(4).finish()),
                        ("Direction", Writer::new().int(1).finish()),
                    ],
                )?;
                let criteria = s.inline(
                    Schema::AlbumQueryCriteria,
                    &[
                        ("Ordering", order),
                        language(),
                        ("RequireMainPerformers", Writer::new().refs(&[oid]).finish()),
                    ],
                )?;
                let page = s
                    .page(library, Method::AlbumQuery, &pid, criteria, *offset, *limit)
                    .await?;
                let mut result = json!({"kind":"artist", "handle":performer, "title":name(s,oid)?, "menu":"Play Artist", "actions":["shuffle","radio"]});
                fill_page(s, &mut result, &page, *offset, *limit, Kind::Album).await?;
                Ok(result)
            }
            Self::Play {
                profile,
                zone,
                selection,
            } => play(s, profile, zone, *selection).await,
        }
    }
}

fn language() -> (&'static str, Vec<u8>) {
    ("UiLanguage", Writer::new().string("en").finish())
}

impl Service {
    fn member(self) -> &'static str {
        match self {
            Self::Tidal => "Tidal",
            Self::Qobuz => "Qobuz",
        }
    }

    fn object(self, s: &Session) -> Result<&Object> {
        let broker = s.root("Broker")?;
        let id = s
            .graph
            .get(broker)
            .and_then(|b| b.reference(self.member()))
            .context("missing streaming service reference")?;
        s.graph
            .get(id)
            .filter(|o| o.loaded && o.kind == self.member())
            .context("streaming service not loaded")
    }

    fn target(self, s: &Session) -> Result<u64> {
        let obj = self.object(s)?;
        ensure!(signed_in(obj), "streaming service is not signed in");
        Ok(obj.oid)
    }
}

fn signed_in(service: &Object) -> bool {
    service.field("LoginStatus").as_i64() == Some(4)
}

fn offered(s: &Session) -> Result<Value> {
    // A missing service means the Broker isn't complete, not 'signed out'.
    let mut services = Vec::new();
    for service in [Service::Tidal, Service::Qobuz] {
        if signed_in(service.object(s)?) {
            services.push(service);
        }
    }
    Ok(json!({"services":services}))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Album,
    Artist,
    Playlist,
    Track,
    Mood,
    Genre,
}

#[derive(Clone, Copy)]
enum Args {
    Page,
    Favorite,
    Editorial,
    Directory,
    Child(u64),
    Performer(u64),
}

impl Args {
    fn max(self) -> usize {
        match self {
            Self::Performer(_) => ARTIST_ALBUMS,
            Self::Favorite | Self::Directory => FAVORITES,
            _ => EDITORIAL,
        }
    }

    fn encode(self) -> Vec<u8> {
        let mut w = Writer::new();
        match self {
            Self::Directory => return Vec::new(),
            Self::Performer(id) => return w.long(id).finish(),
            Self::Child(oid) => {
                w.long(oid);
            }
            _ => {}
        }
        w.int(0).int(self.max() as i32);
        if matches!(self, Self::Editorial) {
            // Byte length 1, then zero strings. Not a null list.
            w.flex(1).flex(0);
        }
        w.finish()
    }
}

enum Node {
    Menu(&'static [Level]),
    GenreMenu(Handle),
    Read(Method, Kind, Args),
}

struct Spec<'a> {
    service: Service,
    title: &'a str,
    node: Node,
}

impl Level {
    fn spec(self, s: &Session) -> Result<Spec<'_>> {
        use Args::{Child, Directory, Editorial, Favorite, Page};
        use Kind::{Album, Artist, Genre, Mood, Playlist, Track};
        use Level::*;
        use Node::{GenreMenu, Menu, Read};
        let t = |title, node| Spec {
            service: Service::Tidal,
            title,
            node,
        };
        let q = |title, node| Spec {
            service: Service::Qobuz,
            title,
            node,
        };
        Ok(match self {
            Tidal => t(
                "TIDAL",
                Menu(&[
                    TidalWhatsNew,
                    TidalRising,
                    TidalMoods,
                    TidalGenres,
                    TidalFavorites,
                ]),
            ),
            TidalWhatsNew => t(
                "What's New",
                Menu(&[TidalAlbums, TidalPlaylists, TidalTracks]),
            ),
            TidalAlbums => t(
                "Albums",
                Menu(&[
                    TidalNewAlbums,
                    TidalRecommendedAlbums,
                    TidalTopAlbums,
                    TidalMastersAlbums,
                ]),
            ),
            TidalNewAlbums => t("New", Read(Method::TidalNewAlbums, Album, Page)),
            TidalRecommendedAlbums => t(
                "Recommended",
                Read(Method::TidalRecommendedAlbums, Album, Page),
            ),
            TidalTopAlbums => t("Top 20", Read(Method::TidalTopAlbums, Album, Page)),
            TidalMastersAlbums => t("Masters", Read(Method::TidalMastersAlbums, Album, Page)),
            TidalPlaylists => t(
                "Playlists",
                Menu(&[
                    TidalNewPlaylists,
                    TidalRecommendedPlaylists,
                    TidalExclusivePlaylists,
                ]),
            ),
            TidalNewPlaylists => t("New", Read(Method::TidalNewPlaylists, Playlist, Page)),
            TidalRecommendedPlaylists => t(
                "Recommended",
                Read(Method::TidalRecommendedPlaylists, Playlist, Page),
            ),
            TidalExclusivePlaylists => t(
                "Exclusive",
                Read(Method::TidalExclusivePlaylists, Playlist, Page),
            ),
            TidalTracks => t(
                "Tracks",
                Menu(&[TidalNewTracks, TidalRecommendedTracks, TidalTopTracks]),
            ),
            TidalNewTracks => t("New", Read(Method::TidalNewTracks, Track, Page)),
            TidalRecommendedTracks => t(
                "Recommended",
                Read(Method::TidalRecommendedTracks, Track, Page),
            ),
            TidalTopTracks => t("Top20", Read(Method::TidalTopTracks, Track, Page)),
            TidalRising => t(
                "TIDAL Rising",
                Menu(&[TidalRisingAlbums, TidalRisingTracks]),
            ),
            TidalRisingAlbums => t("Albums", Read(Method::TidalRisingAlbums, Album, Page)),
            TidalRisingTracks => t("Tracks", Read(Method::TidalRisingTracks, Track, Page)),
            TidalMoods => t("Playlists", Read(Method::TidalMoods, Mood, Directory)),
            TidalGenres => t("Genres", Read(Method::TidalGenres, Genre, Directory)),
            TidalMoodPlaylists(h) => {
                let id = s.resolve(h, &["TidalMood"])?;
                t(
                    name(s, id)?,
                    Read(Method::TidalMoodPlaylists, Playlist, Child(id)),
                )
            }
            TidalGenre(h) => t(name(s, s.resolve(h, &["TidalGenre"])?)?, GenreMenu(h)),
            TidalGenrePlaylists(h) => t(
                "New Playlists",
                Read(
                    Method::TidalGenrePlaylists,
                    Playlist,
                    Child(s.resolve(h, &["TidalGenre"])?),
                ),
            ),
            TidalGenreAlbums(h) => t(
                "New Albums",
                Read(
                    Method::TidalGenreAlbums,
                    Album,
                    Child(s.resolve(h, &["TidalGenre"])?),
                ),
            ),
            TidalGenreTracks(h) => t(
                "New Tracks",
                Read(
                    Method::TidalGenreTracks,
                    Track,
                    Child(s.resolve(h, &["TidalGenre"])?),
                ),
            ),
            TidalFavorites => t(
                "Your Favorites",
                Menu(&[
                    TidalFavoriteArtists,
                    TidalFavoriteAlbums,
                    TidalFavoriteTracks,
                ]),
            ),
            TidalFavoriteArtists => t(
                "Artists",
                Read(Method::TidalFavoriteArtists, Artist, Favorite),
            ),
            TidalFavoriteAlbums => t("Albums", Read(Method::TidalFavoriteAlbums, Album, Favorite)),
            TidalFavoriteTracks => t("Tracks", Read(Method::TidalFavoriteTracks, Track, Favorite)),
            Qobuz => q(
                "Qobuz",
                Menu(&[QobuzNewReleases, QobuzPlaylists, QobuzTaste, QobuzMine]),
            ),
            QobuzNewReleases => q(
                "New Releases",
                Menu(&[
                    QobuzNewAlbums,
                    QobuzStillTrendingAlbums,
                    QobuzPressAwardsAlbums,
                    QobuzTopAlbums,
                ]),
            ),
            QobuzNewAlbums => q(
                "Qobuz grand selection",
                Read(Method::QobuzNewAlbums, Album, Editorial),
            ),
            QobuzStillTrendingAlbums => q(
                "Still Trending",
                Read(Method::QobuzStillTrendingAlbums, Album, Editorial),
            ),
            QobuzPressAwardsAlbums => q(
                "Press Awards",
                Read(Method::QobuzPressAwardsAlbums, Album, Editorial),
            ),
            QobuzTopAlbums => q(
                "Top albums on Qobuz",
                Read(Method::QobuzTopAlbums, Album, Editorial),
            ),
            QobuzPlaylists => q(
                "Playlists",
                Menu(&[
                    QobuzNewPlaylists,
                    QobuzFocusPlaylists,
                    QobuzListeningWithPlaylists,
                    QobuzLabelStoriesPlaylists,
                    QobuzMoodPlaylists,
                    QobuzEventPlaylists,
                ]),
            ),
            QobuzNewPlaylists => q(
                "New Releases",
                Read(Method::QobuzNewPlaylists, Playlist, Editorial),
            ),
            QobuzFocusPlaylists => q(
                "Focus",
                Read(Method::QobuzFocusPlaylists, Playlist, Editorial),
            ),
            QobuzListeningWithPlaylists => q(
                "Listening With",
                Read(Method::QobuzListeningWithPlaylists, Playlist, Editorial),
            ),
            QobuzLabelStoriesPlaylists => q(
                "Label Stories",
                Read(Method::QobuzLabelStoriesPlaylists, Playlist, Editorial),
            ),
            QobuzMoodPlaylists => q(
                "Moods",
                Read(Method::QobuzMoodPlaylists, Playlist, Editorial),
            ),
            QobuzEventPlaylists => q(
                "Events and Media",
                Read(Method::QobuzEventPlaylists, Playlist, Editorial),
            ),
            QobuzTaste => q(
                "Taste of Qobuz",
                Menu(&[QobuzIdealDiscographyAlbums, QobuzQobuzissimesAlbums]),
            ),
            QobuzIdealDiscographyAlbums => q(
                "Ideal Discography",
                Read(Method::QobuzIdealDiscographyAlbums, Album, Editorial),
            ),
            QobuzQobuzissimesAlbums => q(
                "Qobuzzissimes",
                Read(Method::QobuzQobuzissimesAlbums, Album, Editorial),
            ),
            QobuzMine => q(
                "My Qobuz",
                Menu(&[
                    QobuzMyPlaylists,
                    QobuzFavoriteArtists,
                    QobuzFavoriteAlbums,
                    QobuzFavoriteTracks,
                ]),
            ),
            QobuzMyPlaylists => q(
                "My Playlists",
                Read(Method::QobuzMyPlaylists, Playlist, Page),
            ),
            QobuzFavoriteArtists => q(
                "Favorite Artists",
                Read(Method::QobuzFavoriteArtists, Artist, Favorite),
            ),
            QobuzFavoriteAlbums => q(
                "Favorite Albums",
                Read(Method::QobuzFavoriteAlbums, Album, Favorite),
            ),
            QobuzFavoriteTracks => q(
                "Favorite Tracks",
                Read(Method::QobuzFavoriteTracks, Track, Favorite),
            ),
        })
    }
}

fn name(s: &Session, id: u64) -> Result<&str> {
    s.graph
        .get(id)
        .and_then(|o| o.field("Name").as_str())
        .context("streaming item has no name")
}

fn raw_list(graph: &Graph, encoded: &str, max: usize) -> Result<Vec<Value>> {
    // Items is already length-delimited. Its body MUST be count-first;
    // interpreting the count a second time as a byte length loses rows.
    let bytes = hex::decode(encoded).context("invalid native collection")?;
    let mut r = Reader::new(&bytes);
    let n = usize::try_from(r.int()?).context("negative streaming count")?;
    ensure!(n <= max && n <= r.remaining(), "invalid streaming count");
    let items = (0..n)
        .map(|_| graph.read_value(&mut r, OBJECT))
        .collect::<Result<Vec<_>>>()?;
    ensure!(r.remaining() == 0, "trailing streaming items");
    Ok(items)
}

fn partial(graph: &Graph, payload: &[u8], max: usize) -> Result<Vec<Value>> {
    let mut r = Reader::new(payload);
    let answer = graph.read_value(&mut r, OBJECT)?;
    ensure!(r.remaining() == 0, "trailing streaming response");
    let ty = answer["$type"]
        .as_str()
        .context("expected inline PartialList")?;
    ensure!(
        ty == "PartialList" || ty.starts_with("PartialList<"),
        "wrong streaming result type"
    );
    raw_list(
        graph,
        answer["Items"]
            .as_str()
            .context("missing PartialList items")?,
        max,
    )
}

async fn read(
    s: &mut Session,
    provider: Service,
    method: Method,
    args: Args,
) -> Result<Vec<Value>> {
    let target = provider.target(s)?;
    let items = match args {
        Args::Directory | Args::Performer(_) => s.list_call(target, method, args.encode()).await?,
        _ => {
            let bytes = s.call(target, method, args.encode()).await?;
            partial(&s.graph, &bytes, args.max())?
        }
    };
    ensure!(items.len() <= args.max(), "oversized streaming list");
    ensure!(target == provider.target(s)?, "streaming service changed");
    Ok(items)
}

async fn browse(s: &mut Session, level: Level, offset: u32, limit: u32) -> Result<Value> {
    ensure!(
        (1..=FAVORITES as u32).contains(&limit) && offset.checked_add(limit).is_some(),
        "invalid streaming page"
    );
    let Spec {
        service,
        title,
        node,
    } = level.spec(s)?;
    let target = service.target(s)?;
    let title = title.to_owned();
    let window = |count: usize| (offset as usize)..count.min((offset + limit) as usize);
    let menu = |s: &Session, children: &[Level]| -> Result<_> {
        let items = window(children.len())
            .map(|pos| {
                let child = children[pos];
                Ok(json!({"pos":pos,"title":child.spec(s)?.title,"hint":"list","level":child}))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok((children.len(), items))
    };
    let (count, items) = match node {
        Node::Menu(children) => menu(s, children)?,
        Node::GenreMenu(h) => menu(
            s,
            &[
                Level::TidalGenrePlaylists(h),
                Level::TidalGenreAlbums(h),
                Level::TidalGenreTracks(h),
            ],
        )?,
        Node::Read(method, kind, args) => {
            let values = read(s, service, method, args).await?;
            let mut items = Vec::with_capacity(window(values.len()).len());
            for pos in window(values.len()) {
                let value = &values[pos];
                let mut row = item(s, value, kind, pos, false).await?;
                if kind == Kind::Artist && row.get("handle").is_none() {
                    if let Some(id) = performer_id(&value["PerformerId"]) {
                        row["inline_favorite"] =
                            json!({"handle":s.handle(target),"position":pos,"performer_id":id});
                    }
                }
                items.push(row);
            }
            (values.len(), items)
        }
    };
    ensure!(target == service.target(s)?, "streaming service changed");
    let mut result = json!({"service":service,"title":title,"offset":offset,"count":count});
    result["items"] = Value::Array(items);
    Ok(result)
}

fn performer_id(v: &Value) -> Option<u64> {
    v.as_u64().filter(|n| (1..=i64::MAX as u64).contains(n))
}

async fn performer_albums(s: &mut Session, service: Service, artist: Artist) -> Result<Value> {
    let target = service.target(s)?;
    let (id, title, handle) = match artist {
        Artist::Performer(h) => {
            let oid = s.resolve(h, &["PerformerLite"])?;
            let performer = s.graph.get(oid).context("artist no longer present")?;
            let id = performer_id(performer.field("PerformerId"))
                .context("missing service PerformerId")?;
            (id, name(s, oid)?.to_owned(), Some(h))
        }
        Artist::InlineFavorite {
            owner,
            position,
            performer_id: expected,
        } => {
            ensure!(
                s.resolve(owner, &[service.member()])? == target && position < FAVORITES as u32,
                "invalid favorite owner or position"
            );
            let method = match service {
                Service::Tidal => Method::TidalFavoriteArtists,
                Service::Qobuz => Method::QobuzFavoriteArtists,
            };
            let favorites = read(s, service, method, Args::Favorite).await?;
            let entry = favorites.get(position as usize).context("artist moved")?;
            ensure!(
                entry["$type"] == "PerformerLite"
                    && performer_id(&entry["PerformerId"]) == Some(expected),
                "artist changed"
            );
            (
                expected,
                entry["Name"]
                    .as_str()
                    .context("missing artist name")?
                    .to_owned(),
                None,
            )
        }
    };
    let method = match service {
        Service::Tidal => Method::TidalPerformerAlbums,
        Service::Qobuz => Method::QobuzPerformerAlbums,
    };
    let albums = read(s, service, method, Args::Performer(id)).await?;
    ensure!(!albums.is_empty(), "service returned no artist albums");
    let mut items = Vec::with_capacity(albums.len());
    for (index, v) in albums.iter().enumerate() {
        items.push(item(s, v, Kind::Album, index + 1, false).await?);
    }
    ensure!(target == service.target(s)?, "streaming service changed");
    let actions: &[&str] = if handle.is_some() {
        &["shuffle", "radio"]
    } else {
        &[]
    };
    let mut result = json!({"service":service,"title":title,"kind":"artist","handle":handle,"menu":"Play Artist","actions":actions,"count":items.len()+1});
    result["items"] = Value::Array(items);
    Ok(result)
}

fn check_playlist(graph: &Graph, oid: u64, owner: u64) -> Result<()> {
    let p = graph
        .get(oid)
        .filter(|p| p.loaded && p.kind == "Playlist")
        .context("playlist no longer available")?;
    ensure!(
        p.field("Profile").is_null() || p.reference("Profile") == Some(owner),
        "playlist belongs to another profile"
    );
    Ok(())
}

// Object pushes may arrive after a successful callback. Retry only the local
// projection on missing pushes, never the RPC or a structurally invalid item.
#[derive(Debug, thiserror::Error)]
#[error("streaming object not yet loaded")]
struct Pending;

async fn project<T>(s: &mut Session, f: impl Fn(&Graph) -> Result<T>) -> Result<T> {
    s.wait_for(WAIT_MS, |g| match f(g) {
        Err(e) if e.is::<Pending>() => None,
        result => Some(result),
    })
    .await?
}

type Fields = Map<String, Value>;

fn field<'a>(fields: &'a Fields, key: &str) -> &'a Value {
    fields.get(key).unwrap_or(&Value::Null)
}

fn reference(v: &Value) -> Option<u64> {
    v.get("$ref").and_then(Value::as_u64)
}

// Accept both graph values and the native query/search projections. Only
// selected display fields and session handles leave this module.
fn fields<'a>(g: &'a Graph, v: &'a Value) -> Result<(&'a str, &'a Fields)> {
    if let Some(oid) = reference(v) {
        ensure!(oid > 1, "invalid streaming reference");
        let obj = g.get(oid).filter(|o| o.loaded).context(Pending)?;
        Ok((&obj.kind, &obj.fields))
    } else {
        let map = v.as_object().context("invalid streaming item")?;
        let ty = map
            .get("$type")
            .or_else(|| map.get("kind"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        Ok((ty, map))
    }
}

fn collection<'a>(g: &'a Graph, v: &'a Value, max: usize) -> Result<Cow<'a, [Value]>> {
    let values = match v {
        Value::Null => &[][..],
        Value::Array(a) => a.as_slice(),
        Value::String(raw) => return Ok(Cow::Owned(raw_list(g, raw, max)?)),
        _ => {
            let (_, data) = fields(g, v)?;
            let items = data
                .get("$items")
                .or_else(|| data.get("items"))
                .and_then(Value::as_array)
                .context("missing streaming collection")?;
            if let Some(n) = data.get("$count").or_else(|| data.get("count")) {
                ensure!(
                    n.as_u64() == Some(items.len() as u64),
                    "incomplete streaming collection"
                );
            }
            items.as_slice()
        }
    };
    ensure!(values.len() <= max, "oversized streaming collection");
    Ok(Cow::Borrowed(values))
}

fn image<'a>(g: &'a Graph, v: &'a Value) -> Result<Option<&'a str>> {
    if v.is_null() {
        return Ok(None);
    }
    let (_, img) = fields(g, v)?;
    Ok(field(img, "Url")
        .as_str()
        .and_then(|s| s.strip_prefix("broker:///image/"))
        .and_then(|s| s.split_once('.'))
        .map(|(key, _)| key)
        .filter(|key| {
            !key.is_empty()
                && key.len() <= 256
                && key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        }))
}

fn plain(text: &str) -> Cow<'_, str> {
    super::plain_credit(text)
}

// Roon's DefaultMergeKey folding runs below U+0300 (Rouen merge-key.js).
fn merge_key(name: &str) -> String {
    static PUNCT: LazyLock<Result<Regex, regex::Error>> =
        LazyLock::new(|| Regex::new(r"[\p{P}\p{S}]"));
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        // Roon operates on individual UTF-16 units: a surrogate pair is
        // neither a BMP symbol nor a letter to case-fold.
        if ch.len_utf16() == 2 {
            out.push(ch);
            continue;
        }
        if ch.is_whitespace()
            || PUNCT
                .as_ref()
                .is_ok_and(|re| re.is_match(ch.encode_utf8(&mut [0; 4])))
        {
            continue;
        }
        let lower = ch.to_lowercase().next().unwrap_or(ch);
        let key = match lower as u32 {
            0 => "",
            0xb5 => "mu",
            0xba | 0xf2..=0xf6 | 0xf8 | 0x14c..=0x151 | 0x1d1..=0x1d2 | 0x1ea..=0x1eb => "o",
            0xe0..=0xe5
            | 0x100..=0x105
            | 0x181
            | 0x186
            | 0x189..=0x18a
            | 0x18e..=0x190
            | 0x193..=0x194
            | 0x196..=0x197
            | 0x19c..=0x19d
            | 0x19f
            | 0x1a6
            | 0x1a9
            | 0x1ae
            | 0x1b1..=0x1b2
            | 0x1b7
            | 0x1cd..=0x1ce
            | 0x1d3..=0x1e1
            | 0x1fa..=0x1fb
            | 0x1fe..=0x21f
            | 0x221..=0x239
            | 0x23b..=0x23c
            | 0x23f..=0x242
            | 0x244..=0x2c1
            | 0x2c6..=0x2d1
            | 0x2e0..=0x2e4
            | 0x2ec
            | 0x2ee => "a",
            0xe6 | 0x1fc..=0x1fd => "ae",
            0xe7 | 0x106..=0x10d => "c",
            0x10e..=0x111 => "d",
            0xe8..=0xeb | 0x112..=0x11b => "e",
            0x11c..=0x123 => "g",
            0x124..=0x127 => "h",
            0xec..=0xef | 0x128..=0x12f | 0x131 | 0x1cf..=0x1d0 => "i",
            0x132..=0x133 => "ij",
            0x134..=0x135 => "j",
            0x136..=0x138 => "k",
            0x139..=0x142 => "l",
            0xf1 | 0x143..=0x14b => "n",
            0x152..=0x153 => "oe",
            0x154..=0x159 => "r",
            0x15a..=0x161 => "s",
            0xdf => "ss",
            0x162..=0x167 => "t",
            0xf9..=0xfc | 0x168..=0x173 => "u",
            0x174..=0x175 => "w",
            0x176..=0x177 => "y",
            0x179..=0x17f => "z",
            _ => {
                out.push(lower);
                continue;
            }
        };
        out.push_str(key);
    }
    out
}

fn track_info<'a>(
    g: &'a Graph,
    track: &'a Fields,
    album_page: bool,
) -> Result<(String, Option<&'a str>)> {
    let credits = collection(g, field(track, "Credits"), 4096)?;
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    for entry in credits.iter() {
        let (_, credit) = fields(g, entry)?;
        let performer = field(credit, "Performer");
        if !matches!(field(credit, "Type").as_i64(), Some(1 | 2 | 3 | 5)) || performer.is_null() {
            continue;
        }
        let (ty, artist) = fields(g, performer)?;
        ensure!(
            matches!(ty, "PerformerLite" | "Performer"),
            "unexpected track credit owner"
        );
        if field(artist, "IsVariousArtists") == true || field(artist, "IsUnknownComposer") == true {
            continue;
        }
        let name = field(artist, "Name")
            .as_str()
            .context("track credit missing artist")?;
        ensure!(name.len() <= 4096, "oversized credit");
        if seen.insert(merge_key(name)) {
            names.push(name);
        }
    }
    let mut picture = None;
    let album = field(track, "Album");
    if !album_page && !album.is_null() {
        let (ty, data) = fields(g, album)?;
        ensure!(
            matches!(ty, "AlbumLite" | "Album"),
            "unexpected track album"
        );
        if let Some(by) = field(data, "PerformedBy").as_str() {
            ensure!(by.len() <= 4096, "oversized album artist");
            // MakeTrackItem appends the album credit only if its key was seen.
            if field(data, "IsVariousArtists") != true
                && seen.contains(&merge_key(by))
                && !names.contains(&by)
            {
                names.push(by);
            }
        }
        picture = image(g, field(data, "Image"))?;
    }
    ensure!(
        names.iter().map(|n| n.len() + 2).sum::<usize>() <= 16_384,
        "oversized track credits"
    );
    Ok((
        if names.is_empty() {
            "Various Artists".to_owned()
        } else {
            names.join(", ")
        },
        picture,
    ))
}

fn counted(n: u64, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

fn display(g: &Graph, value: &Value, kind: Kind, pos: usize, album_page: bool) -> Result<Value> {
    let (ty, obj) = fields(g, value)?;
    let valid = match kind {
        Kind::Artist => ty == "PerformerLite",
        Kind::Playlist => ty == "Playlist",
        Kind::Album => ty == "AlbumLite",
        Kind::Track => matches!(ty, "Track" | "TrackLite"),
        Kind::Mood => ty == "TidalMood",
        Kind::Genre => ty == "TidalGenre",
    };
    ensure!(valid, "wrong streaming row type");
    let title = field(
        obj,
        if matches!(kind, Kind::Album | Kind::Track) {
            "Title"
        } else {
            "Name"
        },
    )
    .as_str()
    .context("streaming row without title")?;
    ensure!(title.len() <= 4096, "oversized streaming title");
    if let Some(by) = field(obj, "PerformedBy").as_str() {
        ensure!(by.len() <= 4096, "oversized streaming credit");
    }
    let (subtitle, picture) = match kind {
        Kind::Track => {
            ensure!(reference(value).is_some(), "track must be by reference");
            ensure!(
                !album_page || field(obj, "IsHidden") != true,
                "hidden track on streaming album"
            );
            let (text, pic) = track_info(g, obj, album_page)?;
            (Some(Cow::Owned(text)), pic)
        }
        Kind::Playlist => (
            Some(Cow::Owned(counted(
                field(obj, "TrackCount").as_u64().unwrap_or(0),
                "Track",
            ))),
            None,
        ),
        Kind::Album => (
            field(obj, "PerformedBy")
                .as_str()
                .filter(|s| !s.is_empty())
                .map(plain),
            image(g, field(obj, "Image"))?,
        ),
        Kind::Artist => (None, image(g, field(obj, "Avatar"))?),
        Kind::Mood | Kind::Genre => (None, image(g, field(obj, "Image"))?),
    };
    let mut row = json!({"kind":kind,"title":title,"pos":pos,"subtitle":subtitle,"image_key":picture,
        "hint":if kind==Kind::Track {"action_list"} else {"list"}});
    if kind == Kind::Track {
        row["actions"] = json!(["play_now", "play_next", "queue"]);
    }
    if album_page {
        row["medium"] = json!(field(obj, "MediaNumber").as_u64().unwrap_or(1).max(1));
        row["number"] = json!(field(obj, "TrackNumber").as_u64().unwrap_or(0));
    }
    Ok(row)
}

async fn item(
    s: &mut Session,
    value: &Value,
    kind: Kind,
    pos: usize,
    album_page: bool,
) -> Result<Value> {
    let mut row = project(s, |g| display(g, value, kind, pos, album_page)).await?;
    if let Some(id) = reference(value) {
        let h = s.handle(id);
        row["handle"] = json!(h);
        match kind {
            Kind::Mood => row["level"] = json!(Level::TidalMoodPlaylists(h)),
            Kind::Genre => row["level"] = json!(Level::TidalGenre(h)),
            _ => {}
        }
    }
    Ok(row)
}

async fn album(s: &mut Session, lite: Handle) -> Result<Value> {
    let oid = s.resolve(lite, &["AlbumLite"])?;
    let library = s.root("Library")?;
    let album = s
        .object_call(library, Method::GetAlbum, Writer::new().long(oid).finish())
        .await?;
    let handle = s.handle(album);
    s.resolve(handle, &["Album"])?;
    let tracks = project(s, |g| {
        let a = g.get(album).context("album expired")?;
        let tracks = collection(g, a.field("Tracks"), 10_000)?;
        ensure!(!tracks.is_empty(), "streaming album has no tracks");
        tracks
            .iter()
            .map(|v| reference(v).context("expected album track reference"))
            .collect::<Result<Vec<_>>>()
    })
    .await?;
    let mut rows = Vec::with_capacity(tracks.len());
    for (i, id) in tracks.iter().enumerate() {
        rows.push(item(s, &json!({"$ref":id}), Kind::Track, i + 1, true).await?);
    }
    let multi = rows.iter().any(|v| v["medium"] != 1);
    for row in &mut rows {
        let title = row["title"].as_str().context("missing track title")?;
        row["title"] = if multi {
            format!("{}-{} {title}", row["medium"], row["number"])
        } else {
            format!("{}. {title}", row["number"])
        }
        .into();
    }
    s.resolve(handle, &["Album"])?;
    let source = s
        .graph
        .get(s.resolve(lite, &["AlbumLite"])?)
        .context("album source expired")?;
    let title = source
        .field("Title")
        .as_str()
        .context("album title missing")?;
    let mut result = json!({"kind":"album","title":title,"handle":handle,"menu":"Play Album",
        "actions":["play_now","play_next","queue","radio"],"count":rows.len()+1});
    result["tracks"] = Value::Array(rows);
    Ok(result)
}

// Session::page and library::Search return projections. Recover the scoped
// reference instead of depending on the depth of their nested projections.
async fn projected_item(s: &mut Session, v: &Value, kind: Kind, pos: usize) -> Result<Value> {
    if let Some(h) = Handle::from_item(v) {
        let types: &[&str] = match kind {
            Kind::Artist => &["PerformerLite"],
            Kind::Album => &["AlbumLite"],
            Kind::Track => &["TrackLite", "Track"],
            Kind::Playlist => &["Playlist"],
            _ => bail!("unexpected streaming query item"),
        };
        let id = s.resolve(h, types)?;
        item(s, &json!({"$ref":id}), kind, pos, false).await
    } else {
        item(s, v, kind, pos, false).await
    }
}

async fn fill_page(
    s: &mut Session,
    result: &mut Value,
    page: &Value,
    offset: u32,
    limit: u32,
    kind: Kind,
) -> Result<()> {
    let total = page["total"]
        .as_u64()
        .context("unknown streaming page count")?;
    let entries = page["items"].as_array().context("missing streaming page")?;
    ensure!(
        page["offset"] == offset
            && entries.len() as u64 == total.saturating_sub(offset.into()).min(limit.into()),
        "incomplete streaming page"
    );
    let playlist = kind == Kind::Track;
    ensure!(!playlist || total <= 10_000, "oversized streaming playlist");
    let mut rows = Vec::with_capacity(entries.len());
    for (index, v) in entries.iter().enumerate() {
        let value = if playlist {
            ensure!(v["kind"] == "PlaylistItem", "expected a playlist item");
            &v["Track"]
        } else {
            v
        };
        let row = projected_item(s, value, kind, offset as usize + index + 1).await?;
        ensure!(
            row.get("handle").is_some(),
            "missing streaming page reference"
        );
        rows.push(row);
    }
    result["count"] = json!(total
        .checked_add(1)
        .context("invalid streaming page total")?);
    result["offset"] = json!(offset);
    result[if playlist { "tracks" } else { "items" }] = Value::Array(rows);
    Ok(())
}

// Search list and top-hit order are independent. The last populated top
// member wins, even if its title is also the name of a result group.
const TOPS: &[(&str, Option<Kind>)] = &[
    ("TopPerformer", Some(Kind::Artist)),
    ("TopComposer", None),
    ("TopAlbum", Some(Kind::Album)),
    ("TopTrack", Some(Kind::Track)),
    ("TopWork", None),
    ("TopLibraryPerformer", Some(Kind::Artist)),
    ("TopLibraryComposer", None),
    ("TopLibraryAlbum", Some(Kind::Album)),
    ("TopLibraryTrack", Some(Kind::Track)),
    ("TopLibraryWork", None),
];

const GROUPS: &[(&str, &str, Option<Kind>)] = &[
    ("Performers", "Artists", Some(Kind::Artist)),
    ("Albums", "Albums", Some(Kind::Album)),
    ("Composers", "Composers", None),
    ("Playlists", "Playlists", Some(Kind::Playlist)),
    ("Tags", "Tags", None),
    ("Tracks", "Tracks", Some(Kind::Track)),
    ("Works", "Works", None),
];

fn top(result: &Value) -> Result<Option<(Kind, &Value)>> {
    for &(key, kind) in TOPS.iter().rev() {
        if !result[key].is_null() {
            return Ok(Some((
                kind.context("search top hit requires the official browse")?,
                &result[key],
            )));
        }
    }
    Ok(None)
}

async fn hit(s: &mut Session, value: &Value, kind: Kind, pos: usize) -> Result<Value> {
    match kind {
        Kind::Album | Kind::Track => {
            let key = if kind == Kind::Album {
                "Albums"
            } else {
                "Tracks"
            };
            let versions = value[key].as_array().context("missing search versions")?;
            let first = versions.first().context("empty search versions")?;
            let mut row = projected_item(s, first, kind, pos).await?;
            // A track's menu operates on its first version. Albums can be
            // opened individually, including two versions of the same title.
            if kind == Kind::Album && versions.len() > 1 {
                ensure!(
                    versions.len() <= ARTIST_ALBUMS,
                    "oversized album versions list"
                );
                let mut copies = Vec::with_capacity(versions.len());
                let mut one = row.clone();
                one["pos"] = json!(0);
                copies.push(one);
                for (index, version) in versions.iter().enumerate().skip(1) {
                    copies.push(projected_item(s, version, kind, index).await?);
                }
                row["versions"] = Value::Array(copies);
            }
            Ok(row)
        }
        Kind::Artist => {
            let mut row = projected_item(s, value, kind, pos).await?;
            row["subtitle"] = counted(
                value["MainPerformerAlbumCount"]
                    .as_u64()
                    .unwrap_or_default(),
                "Album",
            )
            .into();
            Ok(row)
        }
        Kind::Playlist => projected_item(s, value, kind, pos).await,
        _ => bail!("invalid streaming search group"),
    }
}

async fn search(s: &mut Session, profile: &Profile, terms: &str) -> Result<Value> {
    // One UnifiedSearch for the complete level and its lists. The shared
    // library search owns the result lifetime and no-reply SearchDispose.
    let result = library::Action::Search {
        profile: profile.0.clone(),
        terms: terms.to_owned(),
        count: 50,
        include_hidden: false,
    }
    .execute(s)
    .await?;
    let mut rows = Vec::new();
    let mut remaining = FAVORITES;
    if let Some((kind, value)) = top(&result)? {
        let mut row = hit(s, value, kind, 0).await?;
        row["top"] = true.into();
        rows.push(row);
    }
    for &(key, title, kind) in GROUPS {
        let Some(group) = result[key].as_array().filter(|a| !a.is_empty()) else {
            continue;
        };
        ensure!(group.len() <= EDITORIAL, "oversized search group");
        let mut row = json!({"title":title,"pos":rows.len(),"subtitle":counted(group.len() as u64,"Result"),
            "count":group.len(),"hint":if key=="Tags" {None} else {Some("list")}});
        if let Some(kind) = kind {
            let mut items = Vec::with_capacity(group.len());
            for (index, v) in group.iter().enumerate() {
                let copies = v["Albums"].as_array().map_or(1, Vec::len);
                remaining = remaining
                    .checked_sub(copies)
                    .context("too many streaming search results")?;
                items.push(hit(s, v, kind, index).await?);
            }
            row["items"] = Value::Array(items);
        } else {
            // Rouen defers Composers, Tags and Works to the extension.
            row["official_only"] = true.into();
        }
        rows.push(row);
    }
    if rows.is_empty() {
        rows.push(json!({"title":"No Results","pos":0,"hint":null}));
    }
    let mut level = json!({"title":"Search","offset":0,"count":rows.len()});
    level["items"] = Value::Array(rows);
    Ok(level)
}

impl From<Placement> for playback::PlayMode {
    fn from(value: Placement) -> Self {
        match value {
            Placement::Now => Self::Now,
            Placement::Next => Self::Next,
            Placement::Queue => Self::Queue,
        }
    }
}

async fn play(s: &mut Session, profile: &Profile, zone: &str, selection: Play) -> Result<Value> {
    use playback::{Media, PlayMode};
    let (media, mode) = match selection {
        Play::Album(h, placement) => (Media::Album(h), placement.into()),
        Play::AlbumRadio(h) => (Media::Album(h), PlayMode::Radio),
        Play::Track(h, placement) => (Media::Track(h), placement.into()),
        Play::Playlist(h, placement) => (Media::Playlist(h), placement.into()),
        Play::ShufflePlaylist(h) => (Media::Playlist(h), PlayMode::Shuffle),
        Play::PlaylistRadio(h) => (Media::Playlist(h), PlayMode::Radio),
        Play::ArtistRadio(h) => (Media::Artist(h), PlayMode::Radio),
        Play::ShuffleArtist(h) => (Media::Artist(h), PlayMode::Shuffle),
    };
    // Streaming album play requires GetAlbum's Album, not the list's lite.
    // The common playback path rechecks handles, profile and zone after
    // processing pushes, checks PlayFeedback, and observes queue placement.
    match media {
        Media::Album(h) => {
            s.resolve(h, &["Album"])?;
        }
        Media::Artist(h) => {
            s.resolve(h, &["PerformerLite"])?;
        }
        _ => {}
    }
    playback::Action::Play {
        profile_id: profile.0.clone(),
        zone_id: zone.to_owned(),
        media,
        mode,
    }
    .execute(s)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_distinguishes_genres_favorites_and_long_performer_ids() {
        assert_eq!(Args::Page.encode(), [0, 50]);
        assert_eq!(Args::Editorial.encode(), [0, 50, 1, 0]);
        assert_eq!(Args::Favorite.encode(), [0, 0xa4, 0x5c]);
        assert!(Args::Directory.encode().is_empty());
        assert_eq!(Args::Child(802).encode(), [0x86, 0x22, 0, 50]);
        assert_eq!(
            Args::Performer(5_000_000_042).encode(),
            [0x92, 0xd0, 0x97, 0xe4, 0x2a]
        );
        assert_eq!(performer_id(&json!(0)), None);
        assert_eq!(performer_id(&json!(u64::MAX)), None);
    }

    #[test]
    fn partial_list_has_one_length_prefix_and_no_trailing_bytes() {
        use super::super::graph::TypeDef;
        let mut g = Graph::default();
        g.types.insert(
            9,
            TypeDef {
                name: "Sooloos.Broker.Api.PartialList<Sooloos.Broker.Api.AlbumLite>".into(),
                members: vec![("PartialList::Items".into(), 24)],
            },
        );
        let body = [1, 9, 6, 1, 3, 2, 101, 102, 0];
        assert_eq!(
            partial(&g, &body, 2).unwrap(),
            [json!({"$ref":101}), json!({"$ref":102})]
        );
        assert!(partial(&g, &body, 1).is_err());
        assert!(partial(&g, &body[..8], 2).is_err());
        assert!(partial(&g, &[1, 9, 6, 1, 3, 1, 101, 102, 0], 2).is_err());
        assert!(partial(&g, &[1, 9, 6, 1, 3, 3, 101, 102, 0], 3).is_err());
    }

    #[test]
    fn only_login_succeeded_is_offered_and_private_playlists_require_the_owner() {
        let mut g = Graph::default();
        let mut service = Object {
            oid: 3,
            type_id: 1,
            kind: "Tidal".into(),
            loaded: true,
            fields: Fields::new(),
        };
        assert!(!signed_in(&service));
        for status in 0..=8 {
            service.fields.insert("LoginStatus".into(), json!(status));
            assert_eq!(signed_in(&service), status == 4);
        }
        let mut playlist = Object {
            oid: 4,
            type_id: 2,
            kind: "Playlist".into(),
            loaded: true,
            fields: Fields::new(),
        };
        playlist.fields.insert("Profile".into(), json!({"$ref":20}));
        g.objects.insert(4, playlist);
        assert!(check_playlist(&g, 4, 20).is_ok());
        assert!(check_playlist(&g, 4, 21).is_err());
        g.objects.get_mut(&4).unwrap().loaded = false;
        assert!(check_playlist(&g, 4, 20).is_err());
    }

    #[test]
    fn search_prefers_the_last_top_and_never_substitutes_a_group() {
        let mut result =
            json!({"TopAlbum":{"Title":"Albums"},"Albums":[],"TopLibraryTrack":{"Title":"Tracks"}});
        let (kind, hit) = top(&result).unwrap().unwrap();
        assert_eq!(kind, Kind::Track);
        assert_eq!(hit["Title"], "Tracks");
        result["TopLibraryWork"] = json!({});
        assert!(top(&result).is_err());
    }

    #[test]
    fn rows_do_not_copy_account_data_or_turn_an_inline_track_into_a_target() {
        let g = Graph::default();
        let v = json!({"$type":"AlbumLite","Title":"Blue","PerformedBy":"[[77|Joni Mitchell]]",
            "Profile":{"Name":"private"},"Username":"login","Token":"secret",
            "Image":{"Url":"broker:///image/cover1.jpg"}});
        let row = display(&g, &v, Kind::Album, 2, false).unwrap();
        assert_eq!(
            row,
            json!({"kind":"album","title":"Blue","subtitle":"Joni Mitchell","image_key":"cover1","pos":2,"hint":"list"})
        );
        assert!(display(&g, &v, Kind::Genre, 2, false).is_err());
        assert!(display(
            &g,
            &json!({"$type":"TrackLite","Title":"Blue"}),
            Kind::Track,
            0,
            false
        )
        .is_err());
        assert!(!format!("{:?}", Profile("private".into())).contains("private"));
    }

    #[test]
    fn credits_merge_and_hidden_album_tracks_are_refused() {
        let mut g = Graph::default();
        let fields = json!({"Title":"One","Credits":[
            {"Type":1,"Performer":{"$type":"PerformerLite","Name":"Renée"}},
            {"Type":3,"Performer":{"$type":"PerformerLite","Name":"REN-EE"}},
            {"Type":4,"Performer":{"$type":"PerformerLite","Name":"Other"}}]});
        g.objects.insert(
            2,
            Object {
                oid: 2,
                type_id: 1,
                kind: "Track".into(),
                loaded: true,
                fields: fields.as_object().unwrap().clone(),
            },
        );
        let track = json!({"$ref":2});
        assert_eq!(
            display(&g, &track, Kind::Track, 1, true).unwrap()["subtitle"],
            "Renée"
        );
        g.objects
            .get_mut(&2)
            .unwrap()
            .fields
            .insert("IsHidden".into(), true.into());
        assert!(display(&g, &track, Kind::Track, 1, true).is_err());
    }
}
