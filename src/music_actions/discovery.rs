//! The same provider/entity vocabulary drives MCP preflight and discovery.
use crate::mcp::{envelope::Refusal, routing::ZoneTarget};
use rust_mcp_sdk::macros::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LibraryFilters {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub genres: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub formats: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year_min: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year_max: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample_rate_min: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bit_depth_min: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub played_within_days: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_played_within_days: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub added_within_days: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub play_count_min: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub play_count_max: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub favorite: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

impl LibraryFilters {
    pub(crate) fn from_params(params: &Value) -> anyhow::Result<Self> {
        match &params["filters"] {
            Value::Null => Ok(Self::default()),
            filters => Ok(Self::deserialize(filters)?),
        }
    }
}

type Names = &'static [&'static str];
#[derive(Debug, Serialize)]
pub struct ByKind {
    albums: Names,
    tracks: Names,
}

#[derive(Debug, Serialize)]
pub struct LibraryOptions {
    pub library_filters: ByKind,
    pub library_sorts: ByKind,
}

const ROON: LibraryOptions = LibraryOptions {
    library_filters: ByKind {
        albums: &[
            "genres",
            "labels",
            "year_min",
            "year_max",
            "formats",
            "sample_rate_min",
            "bit_depth_min",
            "played_within_days",
            "not_played_within_days",
            "added_within_days",
            "favorite",
        ],
        tracks: &[
            "source",
            "play_count_min",
            "play_count_max",
            "played_within_days",
            "not_played_within_days",
            "added_within_days",
        ],
    },
    library_sorts: ByKind {
        albums: &["artist", "title", "year", "added", "random"],
        tracks: &[],
    },
};
const LMS: LibraryOptions = LibraryOptions {
    library_filters: ByKind {
        albums: &["genres", "year_min", "year_max"],
        tracks: &[
            "genres",
            "year_min",
            "year_max",
            "formats",
            "sample_rate_min",
            "bit_depth_min",
            "play_count_min",
            "play_count_max",
            "source",
            "added_within_days",
            "played_within_days",
            "not_played_within_days",
        ],
    },
    library_sorts: ByKind {
        albums: SORTS,
        tracks: SORTS,
    },
};
const SORTS: Names = &[
    "artist",
    "title",
    "year",
    "added",
    "random",
    "play_count",
    "last_played",
];

// Without statistics, LMS silently orders album history requests by file
// timestamp. Don't advertise that fallback as play count or listening time.
const LMS_NO_STATS: LibraryOptions = LibraryOptions {
    library_filters: ByKind {
        albums: LMS.library_filters.albums,
        tracks: &[
            "genres",
            "year_min",
            "year_max",
            "formats",
            "sample_rate_min",
            "bit_depth_min",
            "source",
            "added_within_days",
        ],
    },
    library_sorts: ByKind {
        albums: &["artist", "title", "year", "random"],
        tracks: &["artist", "title", "year", "added", "random"],
    },
};

pub(super) fn lyrion(statistics: bool) -> &'static LibraryOptions {
    if statistics {
        &LMS
    } else {
        &LMS_NO_STATS
    }
}

pub(crate) fn options(target: ZoneTarget) -> Option<&'static LibraryOptions> {
    match target {
        ZoneTarget::Roon => Some(&ROON),
        ZoneTarget::Lms => Some(&LMS),
        _ => None,
    }
}

/// Called on the serialized, deny-unknown-fields tool input, before routing. In
/// particular never let a query modifier turn into an unfiltered library write.
pub(super) fn validate(target: ZoneTarget, action: &str, args: &Value) -> Result<(), Refusal> {
    let filters = args["filters"].as_object();
    let sort = args["sort"].as_str();
    if filters.is_none() && sort.is_none() {
        return Ok(());
    }
    let invalid =
        |detail: &str| Refusal::invalid_parameter("filters", &["see hifi_capabilities"], detail);
    let unsupported = |field: &str| Refusal::ProviderLimitation {
        operation: action.into(),
        alternatives: vec!["hifi_capabilities".into()],
        detail: format!("{field} is unavailable for {action} on this zone. See hifi_capabilities."),
    };
    if !matches!(action, "albums" | "tracks") {
        return Err(Refusal::invalid_parameter(
            if filters.is_some() { "filters" } else { "sort" },
            &[],
            "Only albums and tracks accept filters or sort.",
        ));
    }
    let choices = options(target).ok_or_else(|| unsupported("Library discovery"))?;
    let select = |k: &ByKind| {
        if action == "albums" {
            k.albums
        } else {
            k.tracks
        }
    };
    if let Some(sort) = sort {
        if !SORTS.contains(&sort) {
            return Err(Refusal::invalid_parameter(
                "sort",
                select(&choices.library_sorts),
                "Unknown library sort.",
            ));
        }
        if !select(&choices.library_sorts).contains(&sort) {
            return Err(unsupported(&format!("sort={sort}")));
        }
    }
    let Some(fields) = filters else { return Ok(()) };
    let supported = select(&choices.library_filters);
    for (key, value) in fields {
        if !supported.contains(&key.as_str()) {
            return Err(unsupported(key));
        }
        match key.as_str() {
            "genres" | "labels" | "formats" => {
                let valid_name = |s: &str| {
                    !s.trim().is_empty() && s.len() <= 256 && !s.chars().any(char::is_control)
                };
                if !value.as_array().is_some_and(|names| {
                    (1..=100).contains(&names.len())
                        && names
                            .iter()
                            .all(|name| name.as_str().is_some_and(valid_name))
                }) {
                    return Err(invalid(
                        "Supply 1–100 nonempty names of at most 256 bytes per list.",
                    ));
                }
            }
            "source" => match value.as_str() {
                Some("local") => (),
                Some("remote") if target == ZoneTarget::Lms => (),
                Some("tidal" | "qobuz") if target == ZoneTarget::Roon => (),
                Some("remote" | "tidal" | "qobuz") => return Err(unsupported("source value")),
                _ => {
                    return Err(invalid(
                        "Use local, tidal or qobuz on Roon; local or remote on LMS.",
                    ))
                }
            },
            "favorite" if value != true => return Err(unsupported("favorite=false")),
            "favorite" => (),
            _ => {
                let range = match key.as_str() {
                    "year_min" | "year_max" => 1..=9999,
                    "play_count_min" | "play_count_max" => 0..=i32::MAX as u64,
                    "bit_depth_min" | "sample_rate_min" => 1..=i32::MAX as u64,
                    _ => 1..=36500,
                };
                if !value.as_u64().is_some_and(|n| range.contains(&n)) {
                    return Err(invalid(&format!("{key} must be in {range:?}.")));
                }
            }
        }
    }
    let pair = |a: &str, b: &str| fields.get(a)?.as_u64().zip(fields.get(b)?.as_u64());
    if pair("year_min", "year_max").is_some_and(|(a, b)| a > b)
        || pair("play_count_min", "play_count_max").is_some_and(|(a, b)| a > b)
        || pair("not_played_within_days", "played_within_days").is_some_and(|(a, b)| a >= b)
    {
        return Err(invalid("The filter bounds exclude every possible match."));
    }
    Ok(())
}
