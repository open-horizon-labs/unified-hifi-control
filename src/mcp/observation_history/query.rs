//! Read-only projection of an already authorized listening snapshot.

use super::{ListeningPlay, ListeningSnapshot};
use crate::mcp::tools::listening_history::HifiListeningHistoryTool;
use chrono::{DateTime, Datelike, NaiveDate, NaiveTime, Timelike, Utc};
use chrono_tz::Tz;
use serde_json::{json, Value};
use std::cmp::{Ordering, Reverse};
use std::collections::HashMap;

type Invalid = (&'static str, String);
const WEEKDAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

struct Calendar {
    timezone: Tz,
    start: Option<NaiveDate>,
    end: Option<NaiveDate>,
    times: Option<(NaiveTime, NaiveTime)>,
    weekdays: [bool; 7],
}

fn date(field: &'static str, input: Option<&str>) -> Result<Option<NaiveDate>, Invalid> {
    input
        .map(|text| {
            NaiveDate::parse_from_str(text, "%Y-%m-%d")
                .ok()
                .filter(|_| {
                    text.len() == 10
                        && text.as_bytes()[0].is_ascii_digit()
                        && text.bytes().all(|c| c.is_ascii_digit() || c == b'-')
                })
                .ok_or_else(|| (field, "Expected a date in YYYY-MM-DD format".into()))
        })
        .transpose()
}

fn time(field: &'static str, input: &str) -> Result<NaiveTime, Invalid> {
    NaiveTime::parse_from_str(input, "%H:%M")
        .ok()
        .filter(|_| input.len() == 5 && input.bytes().all(|c| c.is_ascii_digit() || c == b':'))
        .ok_or_else(|| {
            (
                field,
                "Expected a time in HH:MM format (00:00–23:59)".into(),
            )
        })
}

impl Calendar {
    fn parse(args: &HifiListeningHistoryTool) -> Result<Self, Invalid> {
        let timezone = args
            .timezone
            .as_deref()
            .unwrap_or("UTC")
            .parse()
            .map_err(|_| {
                (
                    "timezone",
                    "Expected an IANA time zone such as America/New_York".into(),
                )
            })?;
        let start = date("start_date", args.start_date.as_deref())?;
        let end = date("end_date", args.end_date.as_deref())?;
        if start.zip(end).is_some_and(|(a, b)| a > b) {
            return Err(("end_date", "Must be on or after start_date".into()));
        }
        let times = match (args.start_time.as_deref(), args.end_time.as_deref()) {
            (None, None) => None,
            (None, Some(_)) => return Err(("start_time", "Required with end_time".into())),
            (Some(_), None) => return Err(("end_time", "Required with start_time".into())),
            (Some(a), Some(b)) => {
                let start = time("start_time", a)?;
                let end = time("end_time", b)?;
                if start == end {
                    return Err(("end_time", "Must differ from start_time".into()));
                }
                Some((start, end))
            }
        };
        let mut weekdays = [args.weekdays.is_none(); 7];
        if let Some(days) = &args.weekdays {
            if days.is_empty() {
                return Err(("weekdays", "Select at least one weekday".into()));
            }
            for day in days {
                let index = WEEKDAYS
                    .iter()
                    .position(|&name| name == day)
                    .ok_or_else(|| {
                        (
                            "weekdays",
                            "Expected mon, tue, wed, thu, fri, sat or sun".into(),
                        )
                    })?;
                weekdays[index] = true;
            }
        }
        Ok(Self {
            timezone,
            start,
            end,
            times,
            weekdays,
        })
    }

    // Convert instants to wall time, never the reverse: both occurrences of a
    // fall-back hour are real plays, and no play can fall in a spring gap.
    fn matches(&self, local: DateTime<Tz>) -> bool {
        let mut date = local.date_naive();
        if let Some((start, end)) = self.times {
            let time = local.time();
            if start < end {
                if !(start..end).contains(&time) {
                    return false;
                }
            } else if time < end {
                // The after-midnight tail belongs to the previous night's window.
                let Some(previous) = date.pred_opt() else {
                    return false;
                };
                date = previous;
            } else if time < start {
                return false;
            }
        }
        self.start.is_none_or(|start| date >= start)
            && self.end.is_none_or(|end| date <= end)
            && self.weekdays[date.weekday().num_days_from_monday() as usize]
    }
}

fn same_text(value: &str, wanted: &str) -> bool {
    if value.is_ascii() && wanted.is_ascii() {
        value.eq_ignore_ascii_case(wanted)
    } else {
        value
            .chars()
            .flat_map(char::to_lowercase)
            .eq(wanted.chars().flat_map(char::to_lowercase))
    }
}

fn matches_metadata(play: &ListeningPlay, args: &HifiListeningHistoryTool) -> bool {
    let matches = |value: Option<&str>, filter: Option<&str>| {
        filter.is_none_or(|wanted| value.is_some_and(|text| same_text(text, wanted)))
    };
    args.zone_id
        .as_ref()
        .is_none_or(|zone| play.zone_id.as_ref() == Some(zone))
        && args
            .provider
            .as_ref()
            .is_none_or(|provider| &play.provider == provider)
        && matches(play.artist.as_deref(), args.artist.as_deref())
        && matches(play.album.as_deref(), args.album.as_deref())
        && args.recording.as_deref().is_none_or(|wanted| {
            play.recording_id.as_deref() == Some(wanted) || same_text(&play.title, wanted)
        })
        && args
            .genre
            .as_deref()
            .is_none_or(|wanted| play.genres.iter().any(|genre| same_text(genre, wanted)))
}

// Borrow the metadata; only render labels for groups that make the cut.
// A descriptive grouping never becomes an opaque recording identity.
#[derive(Clone, Copy, Eq, PartialEq, Hash, Ord, PartialOrd)]
enum Bucket<'a> {
    Label(Option<&'a str>),
    Day(NaiveDate),
    Hour(u32),
    Album(Option<&'a str>, Option<&'a str>),
    RecordingId(&'a str, Option<&'a str>),
    Recording(&'a str, Option<&'a str>, Option<&'a str>),
}

struct Summary<'a> {
    latest: &'a ListeningPlay,
    count: usize,
    seconds: Option<u64>,
}

impl Summary<'_> {
    fn render(&self, bucket: Bucket<'_>) -> Value {
        let mut group = json!({
            "play_count": self.count,
            "observed_seconds": self.seconds,
            "last_played_at": self.latest.started_at
        });
        group["label"] = match bucket {
            Bucket::Label(label) => json!(label),
            Bucket::Day(date) => json!(date),
            Bucket::Hour(hour) => Value::String(format!("{hour:02}")),
            Bucket::Album(album, artist) => {
                group["artist"] = json!(artist);
                json!(album)
            }
            Bucket::RecordingId(..) | Bucket::Recording(..) => {
                group["artist"] = json!(self.latest.artist);
                group["album"] = json!(self.latest.album);
                group["recording_id"] = json!(self.latest.recording_id);
                json!(self.latest.title)
            }
        };
        group
    }
}

fn play_order(play: &ListeningPlay) -> impl Ord + '_ {
    (
        Reverse(play.started_at),
        &play.zone_id,
        &play.provider,
        &play.title,
        &play.artist,
        &play.album,
        &play.recording_id,
        &play.source,
        &play.genres,
        &play.genre_source,
        play.observed_seconds,
        play.completion_pct.map(f64::to_bits),
    )
}

// Select the top N in linear time, then sort just those rows.
fn top<T>(rows: &mut Vec<T>, limit: usize, compare: impl Fn(&T, &T) -> Ordering) -> bool {
    let truncated = rows.len() > limit;
    if truncated {
        rows.select_nth_unstable_by(limit, &compare);
        rows.truncate(limit);
    }
    rows.sort_unstable_by(compare);
    truncated
}

pub(crate) fn query(
    snapshot: &ListeningSnapshot,
    args: &HifiListeningHistoryTool,
) -> Result<Value, Invalid> {
    let limit = args.limit.unwrap_or(25) as usize;
    if !(1..=100).contains(&limit) {
        return Err(("limit", "Expected an integer from 1 to 100".into()));
    }
    for (name, input) in [
        ("zone_id", &args.zone_id),
        ("provider", &args.provider),
        ("genre", &args.genre),
        ("album", &args.album),
        ("artist", &args.artist),
        ("recording", &args.recording),
    ] {
        if input.as_deref().is_some_and(|text| text.trim().is_empty()) {
            return Err((name, "Must not be blank".into()));
        }
    }
    let group_by = args.group_by.as_deref();
    let calendar_group = match group_by {
        Some("day" | "weekday" | "hour") => true,
        Some("zone" | "provider" | "genre" | "album" | "artist" | "recording") | None => false,
        Some(_) => {
            return Err((
                "group_by",
                "Expected zone, provider, day, weekday, hour, genre, album, artist or recording"
                    .into(),
            ));
        }
    };
    let calendar = Calendar::parse(args)?;
    let needs_local = calendar_group
        || calendar.start.is_some()
        || calendar.end.is_some()
        || calendar.times.is_some()
        || args.weekdays.is_some();

    let mut plays = Vec::new();
    let mut groups = HashMap::new();
    let mut matched = 0;
    for play in snapshot.plays.iter().map(AsRef::as_ref) {
        if !matches_metadata(play, args) {
            continue;
        }
        let local = if needs_local {
            let Some(utc) = i64::try_from(play.started_at)
                .ok()
                .and_then(|seconds| DateTime::<Utc>::from_timestamp(seconds, 0))
            else {
                continue;
            };
            let local = utc.with_timezone(&calendar.timezone);
            if !calendar.matches(local) {
                continue;
            }
            Some(local)
        } else {
            None
        };
        matched += 1;
        let mut add = |bucket| {
            let summary = groups.entry(bucket).or_insert(Summary {
                latest: play,
                count: 0,
                seconds: None,
            });
            summary.count += 1;
            if let Some(seconds) = play.observed_seconds {
                summary.seconds = Some(summary.seconds.unwrap_or(0).saturating_add(seconds));
            }
            if play_order(play) < play_order(summary.latest) {
                summary.latest = play;
            }
        };
        let artist = play.artist.as_deref();
        let album = play.album.as_deref();
        match (group_by, local) {
            (None, _) => plays.push(play),
            (Some("zone"), _) => add(Bucket::Label(play.zone_id.as_deref())),
            (Some("provider"), _) => add(Bucket::Label(Some(&play.provider))),
            (Some("day"), Some(at)) => add(Bucket::Day(at.date_naive())),
            (Some("weekday"), Some(at)) => {
                add(Bucket::Label(Some(
                    WEEKDAYS[at.weekday().num_days_from_monday() as usize],
                )));
            }
            (Some("hour"), Some(at)) => add(Bucket::Hour(at.hour())),
            (Some("genre"), _) if play.genres.is_empty() => add(Bucket::Label(None)),
            (Some("genre"), _) => {
                for (i, genre) in play.genres.iter().enumerate() {
                    if !play.genres[..i].contains(genre) {
                        add(Bucket::Label(Some(genre)));
                    }
                }
            }
            (Some("album"), _) => add(Bucket::Album(album, artist)),
            (Some("artist"), _) => add(Bucket::Label(artist)),
            (Some("recording"), _) => add(match play.recording_id.as_deref() {
                Some(id) => Bucket::RecordingId(id, artist),
                None => Bucket::Recording(&play.title, artist, album),
            }),
            _ => unreachable!("validated group_by and local calendar"),
        }
    }

    let mut result = json!({"coverage": snapshot.coverage, "matched_plays": matched});
    let truncated = if group_by.is_some() {
        let mut rows: Vec<_> = groups.into_iter().collect();
        let truncated = top(&mut rows, limit, |(ka, a), (kb, b)| {
            b.count
                .cmp(&a.count)
                .then_with(|| b.latest.started_at.cmp(&a.latest.started_at))
                .then_with(|| ka.cmp(kb))
        });
        result["groups"] = rows
            .into_iter()
            .map(|(key, stats)| stats.render(key))
            .collect();
        truncated
    } else {
        let truncated = top(&mut plays, limit, |a, b| play_order(a).cmp(&play_order(b)));
        result["plays"] = json!(plays);
        truncated
    };
    result["truncated"] = Value::Bool(truncated);
    Ok(result)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn play(utc: &str) -> ListeningPlay {
        ListeningPlay {
            zone_id: Some("roon:den".into()),
            provider: "roon".into(),
            started_at: utc.parse::<DateTime<Utc>>().unwrap().timestamp() as u64,
            title: "Blue".into(),
            artist: Some("Joni Mitchell".into()),
            album: Some("Blue".into()),
            genres: vec!["Folk".into(), "Rock".into()],
            genre_source: Some("provider".into()),
            observed_seconds: Some(40),
            completion_pct: None,
            source: "observed".into(),
            recording_id: None,
        }
    }

    fn history(plays: impl IntoIterator<Item = ListeningPlay>) -> ListeningSnapshot {
        ListeningSnapshot {
            plays: plays.into_iter().map(Arc::new).collect(),
            coverage: json!({"complete": false}),
        }
    }

    fn ask(snapshot: &ListeningSnapshot, params: Value) -> Value {
        query(snapshot, &serde_json::from_value(params).unwrap()).unwrap()
    }

    #[test]
    fn scope_and_metadata_intersect_before_limiting_newest_first() {
        let first = play("2025-01-06T00:00:00Z");
        let last = play("2025-01-06T01:00:00Z");
        let mut plays = vec![first, last.clone()];
        for field in ["zone", "provider", "artist", "album", "recording", "genre"] {
            let mut excluded = play("2025-01-06T02:00:00Z");
            match field {
                "zone" => excluded.zone_id = None,
                "provider" => excluded.provider = "lms".into(),
                "artist" => excluded.artist = None,
                "album" => excluded.album = Some("Blue Train".into()),
                "recording" => excluded.title = "Blue Moon".into(),
                "genre" => excluded.genres.clear(),
                _ => unreachable!(),
            }
            plays.push(excluded);
        }
        let snapshot = history(plays);
        let mut params = json!({
            "zone_id": "roon:den", "provider": "roon", "artist": "joni mitchell",
            "album": "BLUE", "recording": "blue", "genre": "rock", "limit": 1
        });
        let result = ask(&snapshot, params.clone());
        assert_eq!(result["plays"], json!([last]));
        assert_eq!(result["matched_plays"], 2);
        assert_eq!(result["truncated"], true);
        assert_eq!(result["coverage"], snapshot.coverage);
        params["group_by"] = json!("artist");
        let summary = ask(&snapshot, params);
        assert_eq!(summary["truncated"], false);
        assert_eq!(summary["groups"][0]["play_count"], 2);
        assert_eq!(summary["groups"][0]["observed_seconds"], 80);
    }

    #[test]
    fn equal_timestamps_have_a_deterministic_cutoff_independent_of_zone_iteration() {
        let mut den = play("2025-01-06T01:00:00Z");
        let mut loft = den.clone();
        loft.zone_id = Some("roon:loft".into());
        den.observed_seconds = Some(55);
        let mut shorter = den.clone();
        shorter.observed_seconds = Some(5);
        let params = json!({"limit": 2});
        let a = history([den.clone(), loft.clone(), shorter.clone()]);
        let b = history([shorter, loft, den]);
        let result = ask(&a, params.clone());
        assert_eq!(result, ask(&b, params));
        assert_eq!(result["plays"][0]["zone_id"], "roon:den");
        assert_eq!(result["plays"][1]["zone_id"], "roon:den");
        assert_eq!(result["truncated"], true);
    }

    #[test]
    fn overnight_filters_use_the_starting_local_date_and_weekday() {
        let snapshot = history([
            play("2025-01-06T05:10:00Z"), // Monday 00:10 belongs to Sunday night
            play("2025-01-07T02:59:59Z"),
            play("2025-01-07T03:00:00Z"), // Monday 22:00
            play("2025-01-07T06:59:59Z"), // Tuesday 01:59:59
            play("2025-01-07T07:00:00Z"),
            play("2025-01-14T05:10:00Z"), // next Monday night
        ]);
        let mut params = json!({
            "start_date": "2025-01-06", "end_date": "2025-01-06", "weekdays": ["mon"],
            "start_time": "22:00", "end_time": "02:00", "timezone": "America/New_York"
        });
        let result = ask(&snapshot, params.clone());
        assert_eq!(
            result["plays"][0]["started_at"],
            snapshot.plays[3].started_at
        );
        assert_eq!(
            result["plays"][1]["started_at"],
            snapshot.plays[2].started_at
        );
        assert_eq!(result["matched_plays"], 2);
        params["weekdays"] = json!(["tue"]);
        assert_eq!(ask(&snapshot, params)["matched_plays"], 0);
    }

    #[test]
    fn dst_repeated_hour_counts_both_instants_and_skipped_hour_has_no_plays() {
        let snapshot = history([
            play("2025-11-02T05:30:00Z"),
            play("2025-11-02T06:30:00Z"),
            play("2025-03-09T06:59:59Z"),
            play("2025-03-09T07:00:00Z"),
        ]);
        let mut params = json!({
            "timezone": "America/New_York", "group_by": "hour", "weekdays": ["sat", "sun"],
            "start_time": "01:30", "end_time": "02:00", "start_date": "2025-11-02"
        });
        let fall = ask(&snapshot, params.clone());
        assert_eq!(fall["groups"][0]["label"], "01");
        assert_eq!(fall["groups"][0]["play_count"], 2);
        params["start_date"] = json!("2025-03-09");
        params["start_time"] = json!("02:00");
        params["end_time"] = json!("03:00");
        assert_eq!(ask(&snapshot, params)["groups"], json!([]));
    }

    #[test]
    fn summaries_rank_by_frequency_before_recency_and_count_each_genre_once() {
        let mut early = play("2025-01-06T01:00:00Z");
        early.genres.push("Folk".into());
        let mut second = play("2025-01-06T01:10:00Z");
        second.observed_seconds = None;
        let mut latest = play("2025-01-07T12:00:00Z");
        latest.zone_id = Some("lms:loft".into());
        latest.provider = "lms".into();
        latest.genres.clear();
        latest.artist = None;
        let snapshot = history([latest, early, second]);
        for (dimension, label) in [
            ("zone", "roon:den"),
            ("provider", "roon"),
            ("day", "2025-01-05"),
            ("weekday", "sun"),
            ("hour", "20"),
            ("artist", "Joni Mitchell"),
            ("genre", "Folk"),
        ] {
            let result = ask(
                &snapshot,
                json!({
                    "group_by": dimension, "timezone": "America/New_York", "limit": 1
                }),
            );
            assert_eq!(result["matched_plays"], 3);
            assert_eq!(result["truncated"], true);
            assert_eq!(
                result["groups"],
                json!([{
                    "label": label, "play_count": 2, "observed_seconds": 40,
                    "last_played_at": snapshot.plays[2].started_at
                }])
            );
        }
        let genres = ask(&snapshot, json!({"group_by": "genre"}));
        assert_eq!(genres["groups"][1]["label"], "Rock");
        assert_eq!(genres["groups"][1]["play_count"], 2);
        assert_eq!(genres["groups"][2].get("label"), Some(&Value::Null));
        assert_eq!(genres["groups"][2]["play_count"], 1);
    }

    #[test]
    fn titles_do_not_conflate_artists_or_substitute_for_recording_ids() {
        let first = play("2025-01-06T00:00:00Z");
        let mut cover = first.clone();
        cover.artist = Some("Another artist".into());
        let mut known = play("2025-01-06T01:00:00Z");
        known.recording_id = Some("opaque:A".into());
        known.observed_seconds = None;
        known.zone_id = None;
        let snapshot = history([cover, first, known]);
        let albums = ask(&snapshot, json!({"group_by": "album"}));
        assert_eq!(albums["groups"][0]["artist"], "Joni Mitchell");
        assert_eq!(albums["groups"][0]["play_count"], 2);
        assert_eq!(albums["groups"][1]["artist"], "Another artist");
        let tracks = ask(&snapshot, json!({"group_by": "recording"}));
        assert_eq!(tracks["groups"].as_array().unwrap().len(), 3);
        assert_eq!(tracks["groups"][0]["recording_id"], "opaque:A");
        assert_eq!(tracks["groups"][0]["album"], "Blue");
        assert_eq!(
            tracks["groups"][0].get("observed_seconds"),
            Some(&Value::Null)
        );
        let zones = ask(
            &snapshot,
            json!({"recording": "opaque:A", "group_by": "zone"}),
        );
        assert_eq!(zones["matched_plays"], 1);
        assert_eq!(zones["groups"][0].get("label"), Some(&Value::Null));
        assert_eq!(
            ask(&snapshot, json!({"recording": "opaque:a"}))["matched_plays"],
            0
        );
    }

    #[test]
    fn tied_plays_do_not_depend_on_snapshot_iteration_order_at_the_limit() {
        let first = play("2025-01-06T00:00:00Z");
        let mut second = first.clone();
        second.observed_seconds = Some(60);
        let params = json!({"limit": 1});
        let forward = ask(&history([first.clone(), second.clone()]), params.clone());
        let backward = ask(&history([second, first]), params);
        assert_eq!(forward, backward);
        assert_eq!(forward["truncated"], true);
    }

    #[test]
    fn conflicting_artist_attribution_is_not_merged_even_with_an_id() {
        let mut first = play("2025-01-06T00:00:00Z");
        first.recording_id = Some("opaque:A".into());
        let mut other = first.clone();
        other.artist = Some("Another artist".into());
        let tracks = ask(&history([first, other]), json!({"group_by": "recording"}));
        assert_eq!(tracks["groups"][0]["play_count"], 1);
        assert_eq!(tracks["groups"][1]["play_count"], 1);
    }

    #[test]
    fn malformed_filters_are_refused_even_for_an_empty_snapshot() {
        let snapshot = history([]);
        for (params, field) in [
            (json!({"start_date":"2025-02-29"}), "start_date"),
            (json!({"end_date":"2025-1-1"}), "end_date"),
            (json!({"end_date":"-001-01-01"}), "end_date"),
            (
                json!({"start_date":"2025-03-01", "end_date":"2025-02-28"}),
                "end_date",
            ),
            (json!({"start_time":"01:00"}), "end_time"),
            (json!({"end_time":"01:00"}), "start_time"),
            (
                json!({"start_time":"1:00", "end_time":"02:00"}),
                "start_time",
            ),
            (
                json!({"start_time":"01:00", "end_time":"24:00"}),
                "end_time",
            ),
            (
                json!({"start_time":"01:00", "end_time":"01:00"}),
                "end_time",
            ),
            (json!({"timezone":"Mars/Olympus"}), "timezone"),
            (json!({"weekdays":["mon", "someday"]}), "weekdays"),
            (json!({"weekdays":[]}), "weekdays"),
            (json!({"artist":" "}), "artist"),
            (json!({"group_by":"year"}), "group_by"),
            (json!({"limit":0}), "limit"),
            (json!({"limit":101}), "limit"),
        ] {
            let args = serde_json::from_value(params).unwrap();
            assert_eq!(query(&snapshot, &args).unwrap_err().0, field);
        }
    }
}
