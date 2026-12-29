use super::{discovery::LibraryFilters, flag, handle, number, text};
use crate::adapters::roon::native::{
    library,
    playlists::FileFormat,
    streaming::{self, Level, Service},
    Request,
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;

pub(super) const READ: &[&str] = &[
    "catalog_search",
    "favorite_albums",
    "library_albums",
    "library_tracks",
    "library_tags",
    "library_genres",
    "find_album",
    "album_details",
    "album_versions",
    "album_credits",
    "album_tracks",
    "album_track_times",
    "album_review",
    "album_description",
    "artist_details",
    "artist_appearances",
    "streaming_services",
    "streaming_browse",
    "streaming_search",
    "streaming_album",
    "streaming_playlist",
    "streaming_artist_albums",
    "streaming_search_artist_albums",
];
pub(super) const WRITE: &[&str] = &[];

pub(super) const HELP: &str = "\
Read-only catalog actions; fields are required unless marked ?. Use returned opaque references as item_ref. Results carry artwork metadata where available.
catalog_search(profile_id, terms, count?=20 [1..50], include_hidden?=false): search the library and connected catalogs.
favorite_albums(profile_id), library_albums(profile_id, terms?, filters?, sort?), library_tracks(profile_id, title?, album?, album_artist?, filters?) accept offset and limit. library_tags(profile_id), library_genres() list metadata.
find_album(profile_id, title, service, artist?): find matching editions; prefer a library copy, then the named service.
album_details(item_ref): album metadata, release dates, discs and tracks.
album_versions(item_ref): library and streaming editions of an album.
album_credits(item_ref): album and track credits.
album_tracks(item_ref, include_hidden?=false): track metadata.
album_track_times(item_ref, include_hidden?=false): track durations.
album_review(item_ref): album review.
album_description(item_ref, language): localized album descriptions (e.g. language=en-US).
artist_details(item_ref): artist metadata and similar artists.
artist_appearances(profile_id, item_ref): albums the artist appears on.
streaming_services(): list signed-in services; service values are tidal or qobuz.
streaming_browse(service, section?=home, item_ref?, offset?=0, limit?=20): browse service menus and lists. Sections:
  Both: home, new_albums, top_albums, playlists, new_playlists, favorite_artists, favorite_albums, favorite_tracks.
  TIDAL: whats_new, albums, recommended_albums, high_resolution_albums, recommended_playlists, exclusive_playlists, tracks, new_tracks, recommended_tracks, top_tracks, rising, rising_albums, rising_tracks, moods, genres, favorites.
  TIDAL with a mood item_ref: mood_playlists. With a genre item_ref: genre, genre_playlists, genre_albums, genre_tracks.
  Qobuz: new_releases, still_trending_albums, press_awards_albums, focus_playlists, listening_with_playlists, label_stories_playlists, mood_playlists, event_playlists, editorial, ideal_discography_albums, awarded_albums, favorites, my_playlists.
streaming_search(profile_id, terms): grouped search of library and connected catalogs.
streaming_album(item_ref): open an album from streaming browse/search.
streaming_playlist(profile_id, item_ref, offset?=0, limit?=20): open a playlist and list its tracks.
streaming_artist_albums(service, item_ref): list albums for an artist from that service's browse results.
streaming_search_artist_albums(profile_id, item_ref, offset?=0, limit?=20): list albums for an artist from streaming search.";

fn history(filters: &LibraryFilters) -> impl Iterator<Item = library::History> {
    use library::History;
    [
        filters.played_within_days.map(History::PlayedWithin),
        filters.not_played_within_days.map(History::NotPlayedWithin),
        filters.added_within_days.map(History::ImportedWithin),
    ]
    .into_iter()
    .flatten()
}

fn format_code(name: &str) -> Result<u32> {
    let format = match name.to_ascii_lowercase().as_str() {
        "flac" => FileFormat::Flac,
        "aac" => FileFormat::Aac,
        "alac" => FileFormat::Alac,
        "mpeg" | "mp3" => FileFormat::Mpeg,
        "wave" | "wav" => FileFormat::Wave,
        "ogg" => FileFormat::Ogg,
        "aiff" => FileFormat::Aiff,
        "wma" => FileFormat::Wma,
        "tidal" => FileFormat::Tidal,
        "dsf" => FileFormat::Dsf,
        "dsdiff" => FileFormat::Dsdiff,
        "qobuz" => FileFormat::Qobuz,
        "kkbox" => FileFormat::Kkbox,
        _ => bail!("unsupported Roon album format: {name}"),
    };
    Ok(format as u32)
}

fn album_query(args: &Value, favorite: bool) -> Result<library::Albums> {
    use library::{AlbumFilter as Filter, AlbumOrder, Direction, Format};
    let filters = LibraryFilters::from_params(args)?;
    let mut query = library::Albums::default();
    if let Some(sort) = args.get("sort").filter(|v| !v.is_null()) {
        query.order = Some(match sort.as_str() {
            Some("artist") => (AlbumOrder::Artist, Direction::Ascending),
            Some("title") => (AlbumOrder::Title, Direction::Ascending),
            Some("year") => (AlbumOrder::Year, Direction::Ascending),
            Some("added") => (AlbumOrder::Added, Direction::Descending),
            Some("random") => (AlbumOrder::Random, Direction::Ascending),
            _ => bail!("unsupported Roon album sort"),
        });
    }
    ensure!(
        filters.favorite != Some(false),
        "Roon supports only favorite:true"
    );
    if favorite || filters.favorite == Some(true) {
        query.filters.push(Filter::Favorite);
    }
    if args.get("terms").is_some() {
        query.filters.push(Filter::Text(text(args, "terms")?));
    }
    query.filters.extend(history(&filters).map(Filter::History));
    if let Some(genres) = filters.genres {
        query.filters.push(Filter::GenreNames(genres));
    }
    if let Some(labels) = filters.labels {
        query.filters.push(Filter::Labels {
            exclude: false,
            labels,
        });
    }
    if let Some(formats) = filters.formats {
        let codes = formats
            .iter()
            .map(|name| format_code(name))
            .collect::<Result<_>>()?;
        query.filters.push(Filter::Formats {
            exclude: false,
            formats: Format::FileFormats(codes),
        });
    }
    if let Some(min) = filters.bit_depth_min {
        query.filters.push(Filter::BitDepthMin(min));
    }
    if let Some(min) = filters.sample_rate_min {
        query.filters.push(Filter::SampleRateMin(min));
    }
    if filters.year_min.is_some() || filters.year_max.is_some() {
        query.filters.push(Filter::Years {
            first: filters.year_min.unwrap_or(1).try_into()?,
            last: filters.year_max.unwrap_or(9999).try_into()?,
        });
    }
    Ok(query)
}

pub(super) fn build(action: &str, _zone: &str, args: &Value) -> Result<Request> {
    use library::Action as Library;
    use streaming::Action as Streaming;

    let profile = || text(args, "profile_id");
    let page = || -> Result<library::Page> {
        Ok(library::Page {
            offset: number(args, "offset", 0)?,
            limit: number(args, "limit", 25)?,
        })
    };
    let optional = |key: &str| args.get(key).map(|_| text(args, key)).transpose();
    match action {
        "favorite_albums" | "library_albums" => {
            return Ok(Request::Library(Library::Albums {
                profile: profile()?,
                query: album_query(args, action == "favorite_albums")?,
                page: page()?,
            }));
        }
        "library_tracks" => {
            let filters = LibraryFilters::from_params(args)?;
            return Ok(Request::Library(Library::Tracks {
                profile: profile()?,
                query: library::Tracks {
                    title: optional("title")?,
                    album: optional("album")?,
                    album_artist: optional("album_artist")?,
                    source: match filters.source.as_deref() {
                        None => None,
                        Some("local") => Some(library::Source::Local),
                        Some("tidal") => Some(library::Source::Tidal),
                        Some("qobuz") => Some(library::Source::Qobuz),
                        _ => bail!("unsupported Roon track source"),
                    },
                    history: history(&filters).collect(),
                    play_count_min: filters.play_count_min,
                    play_count_max: filters.play_count_max,
                    include_hidden: false,
                },
                page: page()?,
            }));
        }
        "library_tags" => {
            return Ok(Request::Library(Library::Tags {
                profile: profile()?,
            }))
        }
        "library_genres" => {
            return Ok(Request::Library(Library::Genres {
                include_hidden: false,
            }))
        }
        _ => {}
    }
    let item = || handle(args, "item_ref");
    let include_hidden = || -> Result<bool> {
        Ok(args.get("include_hidden").is_some() && flag(args, "include_hidden")?)
    };
    let offset = || number(args, "offset", 0);
    let limit = || number(args, "limit", 20);

    let request = match action {
        "catalog_search" => {
            let count = number(args, "count", 20)?;
            ensure!((1..=50).contains(&count), "count must be between 1 and 50");
            Request::Library(Library::Search {
                profile: profile()?,
                terms: text(args, "terms")?,
                count: count as u8,
                include_hidden: include_hidden()?,
            })
        }
        "find_album" => Request::Library(Library::FindAlbum {
            profile: profile()?,
            title: text(args, "title")?,
            artist: args
                .get("artist")
                .map(|_| text(args, "artist"))
                .transpose()?
                .unwrap_or_default(),
            service: match service(args)? {
                Service::Tidal => library::Service::Tidal,
                Service::Qobuz => library::Service::Qobuz,
            },
        }),
        "album_details" => Request::Library(Library::AlbumPage { album: item()? }),
        "album_versions" => Request::Library(Library::Versions { album: item()? }),
        "album_credits" => Request::Library(Library::Credits { album: item()? }),
        "album_tracks" => Request::Library(Library::AlbumTracks {
            album: item()?,
            include_hidden: include_hidden()?,
        }),
        "album_track_times" => Request::Library(Library::TrackTimes {
            album: item()?,
            include_hidden: include_hidden()?,
        }),
        "album_review" => Request::Library(Library::Review { album: item()? }),
        "album_description" => Request::Library(Library::LocalizedEntityText {
            album: item()?,
            language: text(args, "language")?,
        }),
        "artist_details" => Request::Library(Library::Performer { performer: item()? }),
        "artist_appearances" => Request::Library(Library::AppearsOn {
            profile: profile()?,
            performer: item()?,
        }),
        "streaming_services" => Request::Streaming(Streaming::Offered),
        "streaming_browse" => Request::Streaming(Streaming::Browse {
            level: browse_level(args)?,
            offset: offset()?,
            limit: limit()?,
        }),
        "streaming_search" => Request::Streaming(Streaming::Search {
            profile: streaming::Profile(profile()?),
            terms: text(args, "terms")?,
        }),
        "streaming_album" => Request::Streaming(Streaming::Album { lite: item()? }),
        "streaming_playlist" => Request::Streaming(Streaming::Playlist {
            profile: streaming::Profile(profile()?),
            playlist: item()?,
            offset: offset()?,
            limit: limit()?,
        }),
        "streaming_artist_albums" => Request::Streaming(Streaming::PerformerAlbums {
            service: service(args)?,
            artist: streaming_artist(args)?,
        }),
        "streaming_search_artist_albums" => Request::Streaming(Streaming::SearchArtist {
            profile: streaming::Profile(profile()?),
            performer: item()?,
            offset: offset()?,
            limit: limit()?,
        }),
        _ => bail!("unknown catalog action: {action}"),
    };
    Ok(request)
}

fn service(args: &Value) -> Result<Service> {
    match text(args, "service")?.as_str() {
        "tidal" => Ok(Service::Tidal),
        "qobuz" => Ok(Service::Qobuz),
        _ => bail!("service must be tidal or qobuz"),
    }
}

fn browse_level(args: &Value) -> Result<Level> {
    use Level::*;
    use Service::{Qobuz as Q, Tidal as T};

    let section = args
        .get("section")
        .map(|_| text(args, "section"))
        .transpose()?;
    let section = section.as_deref().unwrap_or("home");
    let item = || handle(args, "item_ref");
    let level = match (service(args)?, section) {
        (T, "home") => Tidal,
        (T, "whats_new") => TidalWhatsNew,
        (T, "albums") => TidalAlbums,
        (T, "new_albums") => TidalNewAlbums,
        (T, "recommended_albums") => TidalRecommendedAlbums,
        (T, "top_albums") => TidalTopAlbums,
        (T, "high_resolution_albums") => TidalMastersAlbums,
        (T, "playlists") => TidalPlaylists,
        (T, "new_playlists") => TidalNewPlaylists,
        (T, "recommended_playlists") => TidalRecommendedPlaylists,
        (T, "exclusive_playlists") => TidalExclusivePlaylists,
        (T, "tracks") => TidalTracks,
        (T, "new_tracks") => TidalNewTracks,
        (T, "recommended_tracks") => TidalRecommendedTracks,
        (T, "top_tracks") => TidalTopTracks,
        (T, "rising") => TidalRising,
        (T, "rising_albums") => TidalRisingAlbums,
        (T, "rising_tracks") => TidalRisingTracks,
        (T, "moods") => TidalMoods,
        (T, "mood_playlists") => TidalMoodPlaylists(item()?),
        (T, "genres") => TidalGenres,
        (T, "genre") => TidalGenre(item()?),
        (T, "genre_playlists") => TidalGenrePlaylists(item()?),
        (T, "genre_albums") => TidalGenreAlbums(item()?),
        (T, "genre_tracks") => TidalGenreTracks(item()?),
        (T, "favorites") => TidalFavorites,
        (T, "favorite_artists") => TidalFavoriteArtists,
        (T, "favorite_albums") => TidalFavoriteAlbums,
        (T, "favorite_tracks") => TidalFavoriteTracks,
        (Q, "home") => Qobuz,
        (Q, "new_releases") => QobuzNewReleases,
        (Q, "new_albums") => QobuzNewAlbums,
        (Q, "still_trending_albums") => QobuzStillTrendingAlbums,
        (Q, "press_awards_albums") => QobuzPressAwardsAlbums,
        (Q, "top_albums") => QobuzTopAlbums,
        (Q, "playlists") => QobuzPlaylists,
        (Q, "new_playlists") => QobuzNewPlaylists,
        (Q, "focus_playlists") => QobuzFocusPlaylists,
        (Q, "listening_with_playlists") => QobuzListeningWithPlaylists,
        (Q, "label_stories_playlists") => QobuzLabelStoriesPlaylists,
        (Q, "mood_playlists") => QobuzMoodPlaylists,
        (Q, "event_playlists") => QobuzEventPlaylists,
        (Q, "editorial") => QobuzTaste,
        (Q, "ideal_discography_albums") => QobuzIdealDiscographyAlbums,
        (Q, "awarded_albums") => QobuzQobuzissimesAlbums,
        (Q, "favorites") => QobuzMine,
        (Q, "my_playlists") => QobuzMyPlaylists,
        (Q, "favorite_artists") => QobuzFavoriteArtists,
        (Q, "favorite_albums") => QobuzFavoriteAlbums,
        (Q, "favorite_tracks") => QobuzFavoriteTracks,
        _ => bail!("section {section} is not available for this service"),
    };
    Ok(level)
}

fn streaming_artist(args: &Value) -> Result<streaming::Artist> {
    let handle = handle(args, "item_ref")?;
    let item = &args["item_ref"];
    // Inline favorites have an owner handle instead of an artist handle.
    // Read their position and ID only from the resolved reference.
    if item.get("position").is_some() || item.get("performer_id").is_some() {
        let position = item["position"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .context("invalid artist reference position")?;
        let performer_id = item["performer_id"]
            .as_u64()
            .context("invalid artist reference ID")?;
        Ok(streaming::Artist::InlineFavorite {
            owner: handle,
            position,
            performer_id,
        })
    } else {
        Ok(streaming::Artist::Performer(handle))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::roon::native::Handle;
    use serde_json::json;

    #[test]
    fn album_discovery_keeps_terms_facets_and_order_on_the_requested_page() {
        use library::{AlbumFilter as Filter, AlbumOrder, Direction, Format, History};
        let args = json!({
            "profile_id":"abcd", "terms":"Blue", "offset":7, "limit":3, "sort":"added",
            "filters":{
                "genres":["Jazz","Soul"], "labels":["Blue Note","ECM"],
                "formats":["FLAC","Alac","DSF"], "bit_depth_min":24, "sample_rate_min":48000,
                "year_min":1970, "year_max":1984, "favorite":true,
                "played_within_days":90, "not_played_within_days":7, "added_within_days":180
            }
        });
        let Request::Library(library::Action::Albums {
            profile,
            query,
            page,
        }) = build("library_albums", "zone", &args).unwrap()
        else {
            panic!("expected native album query")
        };
        assert_eq!(profile, "abcd");
        assert_eq!(
            page,
            library::Page {
                offset: 7,
                limit: 3
            }
        );
        assert_eq!(
            query.order,
            Some((AlbumOrder::Added, Direction::Descending))
        );
        for expected in [
            Filter::Text("Blue".into()),
            Filter::Favorite,
            Filter::GenreNames(vec!["Jazz".into(), "Soul".into()]),
            Filter::Labels {
                exclude: false,
                labels: vec!["Blue Note".into(), "ECM".into()],
            },
            Filter::Formats {
                exclude: false,
                formats: Format::FileFormats(vec![1, 3, 13]),
            },
            Filter::BitDepthMin(24),
            Filter::SampleRateMin(48000),
            Filter::Years {
                first: 1970,
                last: 1984,
            },
            Filter::History(History::PlayedWithin(90)),
            Filter::History(History::NotPlayedWithin(7)),
            Filter::History(History::ImportedWithin(180)),
        ] {
            assert!(query.filters.contains(&expected), "missing {expected:?}");
        }
    }

    #[test]
    fn album_order_and_one_sided_year_filters_reach_native_queries() {
        use library::{AlbumFilter, AlbumOrder, Direction};
        for (name, order) in [
            ("artist", AlbumOrder::Artist),
            ("title", AlbumOrder::Title),
            ("year", AlbumOrder::Year),
            ("random", AlbumOrder::Random),
        ] {
            let args = json!({"sort":name, "filters":{"year_max":1999}});
            let query = album_query(&args, false).unwrap();
            assert_eq!(query.order, Some((order, Direction::Ascending)));
            assert_eq!(
                query.filters,
                [AlbumFilter::Years {
                    first: 1,
                    last: 1999
                }]
            );
        }
    }

    #[test]
    fn album_discovery_rejects_unknown_formats_and_genre_handles() {
        for filters in [
            json!({"formats":["Flac","Unknown"]}),
            json!({"genres":[{"handle":{"epoch":1,"oid":2}}]}),
        ] {
            let args = json!({"profile_id":"abcd", "filters": filters});
            assert!(build("library_albums", "zone", &args).is_err());
        }
    }

    #[test]
    fn track_discovery_keeps_text_source_open_counts_and_all_history_clauses() {
        use library::{History, Source};
        let args = json!({
            "profile_id":"abcd", "title":"Blue", "album":"Sky", "album_artist":"A",
            "filters":{
                "source":"qobuz", "play_count_min":3, "played_within_days":60,
                "not_played_within_days":5, "added_within_days":90
            }
        });
        let Request::Library(library::Action::Tracks { query, .. }) =
            build("library_tracks", "zone", &args).unwrap()
        else {
            panic!("expected native track query")
        };
        assert_eq!(query.title.as_deref(), Some("Blue"));
        assert_eq!(query.album.as_deref(), Some("Sky"));
        assert_eq!(query.album_artist.as_deref(), Some("A"));
        assert_eq!(query.source, Some(Source::Qobuz));
        assert_eq!(query.play_count_min, Some(3));
        assert_eq!(query.play_count_max, None);
        assert_eq!(
            query.history,
            [
                History::PlayedWithin(60),
                History::NotPlayedWithin(5),
                History::ImportedWithin(90)
            ]
        );
    }

    #[test]
    fn catalog_search_keeps_options_and_rejects_counts_that_would_wrap() {
        let mut args = json!({
            "profile_id": "abcd",
            "terms": "Blue",
            "count": 50,
            "include_hidden": true,
        });
        assert_eq!(
            build("catalog_search", "zone", &args).unwrap(),
            Request::Library(library::Action::Search {
                profile: "abcd".into(),
                terms: "Blue".into(),
                count: 50,
                include_hidden: true,
            })
        );
        for invalid in [0, 51, 257] {
            args["count"] = json!(invalid);
            assert!(build("catalog_search", "zone", &args).is_err());
        }
        args.as_object_mut().unwrap().remove("profile_id");
        args["count"] = json!(20);
        assert!(build("catalog_search", "zone", &args).is_err());
    }

    #[test]
    fn browse_keeps_provider_specific_sections_in_the_right_tree() {
        let mut args = json!({"service":"qobuz","section":"new_albums","offset":4,"limit":6});
        assert_eq!(
            build("streaming_browse", "zone", &args).unwrap(),
            Request::Streaming(streaming::Action::Browse {
                level: Level::QobuzNewAlbums,
                offset: 4,
                limit: 6,
            })
        );
        args["service"] = json!("tidal");
        assert!(matches!(
            build("streaming_browse", "zone", &args).unwrap(),
            Request::Streaming(streaming::Action::Browse {
                level: Level::TidalNewAlbums,
                ..
            })
        ));

        args["section"] = json!("genre_tracks");
        assert!(build("streaming_browse", "zone", &args).is_err());
        args["item_ref"] = json!({"handle":{"epoch":7,"oid":41}});
        let genre = Handle::from_item(&args["item_ref"]).unwrap();
        assert!(matches!(
            build("streaming_browse", "zone", &args).unwrap(),
            Request::Streaming(streaming::Action::Browse {
                level: Level::TidalGenreTracks(actual),
                ..
            }) if actual == genre
        ));
        args["service"] = json!("qobuz");
        assert!(build("streaming_browse", "zone", &args).is_err());
    }

    #[test]
    fn inline_favorite_keeps_its_owner_position_and_full_artist_id() {
        let mut args = json!({
            "service": "qobuz",
            "item_ref": {
                "handle": {"epoch": 7, "oid": 41},
                "position": 3,
                "performer_id": 4_294_967_299_u64,
            },
        });
        let owner = Handle::from_item(&args["item_ref"]).unwrap();
        assert_eq!(
            build("streaming_artist_albums", "zone", &args).unwrap(),
            Request::Streaming(streaming::Action::PerformerAlbums {
                service: Service::Qobuz,
                artist: streaming::Artist::InlineFavorite {
                    owner,
                    position: 3,
                    performer_id: 4_294_967_299,
                },
            })
        );
        args["item_ref"].as_object_mut().unwrap().remove("position");
        assert!(build("streaming_artist_albums", "zone", &args).is_err());
    }
}
