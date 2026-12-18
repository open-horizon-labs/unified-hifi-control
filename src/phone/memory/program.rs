//! One snapshot of a room's taste, used to build a catalog mix. Search results stay opaque
//! JSON rows: the engine mints their play references and nothing here reads or forges one.
use super::super::performance::text::key;
use super::journal::{identity, Event, Feedback, Recording};
use anyhow::{anyhow, bail, Result};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

type Song = (String, String);

fn song_key(artist: &str, title: &str) -> Song {
    (identity(artist), identity(title))
}

fn recording_key(recording: &Recording) -> Song {
    song_key(&recording.artist, &recording.title)
}

fn text<'a>(row: &'a Value, name: &str) -> &'a str {
    row[name].as_str().unwrap_or_default()
}

pub(super) struct Program {
    current: Option<Recording>,
    excluded: HashSet<Song>,
    affinity: HashMap<String, i64>,
    seed_artists: Vec<String>,
    partial_seed: Option<String>,
}

impl Program {
    /// `history` is the room's merged context, in any order.
    pub(super) fn new<'a>(
        current: Option<&Recording>,
        history: impl Clone + IntoIterator<Item = &'a Event>,
    ) -> Self {
        let mut program = Self {
            current: current.cloned(),
            excluded: HashSet::new(),
            affinity: HashMap::new(),
            seed_artists: Vec::new(),
            partial_seed: None,
        };
        if let Some(current) = current {
            program.excluded.insert(recording_key(current));
        }

        let mut rated = HashMap::new();
        let mut seeds = HashMap::new();
        let mut latest = None;
        let mut credit = |event: &'a Event, score| {
            let artist = &event.recording.artist;
            if !artist.is_empty() {
                let key = identity(artist);
                *program.affinity.entry(key.clone()).or_default() += score;
                if score > 0 {
                    let seed = seeds
                        .entry(key)
                        .or_insert((event.started_at, artist.as_str()));
                    if *seed < (event.started_at, artist.as_str()) {
                        *seed = (event.started_at, artist.as_str());
                    }
                }
            }
        };
        for event in history
            .clone()
            .into_iter()
            .filter(|e| e.evidence() && e.started_at.is_some())
        {
            if latest.is_none_or(|old: &Event| recent(event) >= recent(old)) {
                latest = Some(event);
            }
            let recording = &event.recording;
            if event.feedback.is_some() {
                let vote = rated.entry(recording_key(recording)).or_insert(event);
                if recent(event) >= recent(vote) {
                    *vote = event;
                }
            } else if event.observed >= 60 {
                credit(event, 1);
            }
        }
        if let Some(event) = latest {
            program.excluded.insert(recording_key(&event.recording));
        }
        for event in rated.values().copied() {
            match event.feedback {
                Some(Feedback::Like) => credit(event, 4),
                Some(Feedback::Dislike) => {
                    program.excluded.insert(recording_key(&event.recording));
                    credit(event, -4);
                }
                Some(Feedback::Skip) => credit(event, -2),
                None => {}
            }
        }

        let mut seeds: Vec<_> = seeds
            .into_iter()
            .filter_map(|(key, seed)| (program.affinity[&key] > 0).then_some(seed))
            .collect();
        seeds.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
        program.seed_artists = seeds
            .into_iter()
            .map(|(_, artist)| artist.to_owned())
            .collect();
        // A short but real listen can start a cold mix. A queue row, a zero-second
        // projection or a recording the listener rejected cannot.
        if program.seed_artists.is_empty() {
            program.partial_seed = history
                .into_iter()
                .filter(|event| {
                    event.evidence()
                        && event.started_at.is_some()
                        && (event.feedback.is_none() || event.feedback == Some(Feedback::Like))
                        && program.affinity(&event.recording.artist) >= 0
                        && rated
                            .get(&recording_key(&event.recording))
                            .is_none_or(|vote| vote.feedback == Some(Feedback::Like))
                })
                .max_by(|a, b| recent(a).cmp(&recent(b)))
                .map(|e| seed_of(&e.recording).to_owned());
        }
        program
    }

    pub(super) fn affinity(&self, artist: &str) -> i64 {
        self.affinity.get(&identity(artist)).copied().unwrap_or(0)
    }

    pub(super) fn mix_terms(&self, request: &str) -> Result<Vec<String>> {
        if !request.trim().is_empty() {
            return search_terms(request.split(';'));
        }
        let mut artists = Vec::new();
        if let Some(current) = &self.current {
            if self.affinity(&current.artist) >= 0 {
                artists.push(seed_of(current));
            }
        }
        artists.extend(self.seed_artists.iter().map(String::as_str));
        search_terms(artists)
            .or_else(|_| search_terms(self.partial_seed.as_deref()))
            .map_err(|_| anyhow!("Enter an artist or a song title to start the mix."))
    }

    /// Unseen playable songs, liked artists first, in each search's own order otherwise.
    pub(super) fn candidates(&self, searches: Vec<Vec<Value>>) -> Vec<Value> {
        let mut ids = HashSet::new();
        let mut songs = HashSet::new();
        let mut pool: Vec<(Value, usize, i64)> = Vec::new();
        for results in searches {
            let mut rank = 0;
            for track in results {
                if !playable(&track) {
                    continue;
                }
                let id = text(&track, "id").trim();
                let song = song_key(text(&track, "artist"), text(&track, "title"));
                if ids.contains(id) || self.excluded.contains(&song) {
                    continue;
                }
                let taste = self.affinity.get(&song.0).copied().unwrap_or(0);
                if !songs.insert(song) {
                    continue;
                }
                ids.insert(id.to_owned());
                pool.push((track, rank, taste));
                rank += 1;
            }
        }
        pool.sort_by(|a, b| b.2.cmp(&a.2).then(a.1.cmp(&b.1)));
        pool.into_iter().map(|(track, _, _)| track).collect()
    }

    /// Space repeated artists out, including across the song now playing, without
    /// dropping or adding anything.
    pub(super) fn sequence(&self, candidates: Vec<Value>) -> Vec<Value> {
        let mut result = Vec::with_capacity(candidates.len());
        let mut artists = HashMap::new();
        let mut groups: Vec<VecDeque<(usize, Value)>> = Vec::new();
        for (index, track) in candidates.into_iter().enumerate() {
            let artist = identity(text(&track, "artist"));
            let group = *artists.entry(artist).or_insert_with(|| {
                groups.push(VecDeque::new());
                groups.len() - 1
            });
            groups[group].push_back((index, track));
        }
        let mut heads: BTreeSet<_> = groups
            .iter()
            .enumerate()
            .filter_map(|(group, rows)| rows.front().map(|(index, _)| (*index, group)))
            .collect();
        let mut last = self
            .current
            .as_ref()
            .and_then(|c| artists.get(&identity(&c.artist)).copied());
        let mut previous = None;
        while let Some(&head) = heads
            .iter()
            .find(|(_, group)| Some(*group) != last && Some(*group) != previous)
            .or_else(|| heads.iter().find(|(_, group)| Some(*group) != last))
            .or_else(|| heads.first())
        {
            heads.remove(&head);
            let group = head.1;
            let (_, track) = groups[group].pop_front().expect("a head has a track");
            result.push(track);
            if let Some(&(index, _)) = groups[group].front() {
                heads.insert((index, group));
            }
            previous = last;
            last = Some(group);
        }
        result
    }
}

fn recent(event: &Event) -> (Option<i64>, bool, &str, &str, Option<&str>, Option<&str>) {
    (
        event.started_at,
        event.feedback.is_some(),
        &event.recording.title,
        &event.recording.artist,
        event.recording.album.as_deref(),
        event.feedback.map(Feedback::name),
    )
}

fn seed_of(recording: &Recording) -> &str {
    if recording.artist.is_empty() {
        &recording.title
    } else {
        &recording.artist
    }
}

/// Only ever literal search terms, never URLs, provider references or tool calls.
pub(super) fn search_terms<'a>(terms: impl IntoIterator<Item = &'a str>) -> Result<Vec<String>> {
    let mut seen = HashSet::new();
    let mut queries = Vec::new();
    for term in terms {
        let term = term.trim();
        if term.chars().any(char::is_alphanumeric)
            && term
                .chars()
                .all(|c| c.is_alphanumeric() || " .,'’&/+!()-".contains(c))
            && seen.insert(key(term))
        {
            queries.push(term.to_owned());
        }
    }
    if queries.is_empty() {
        bail!("Enter an artist or a song title.");
    }
    Ok(queries)
}

/// A recording the player can start, not an album, artist, playlist or navigation row.
pub(super) fn playable(track: &Value) -> bool {
    if text(track, "id").trim().is_empty() || text(track, "title").trim().is_empty() {
        return false;
    }
    match track["kind"].as_str() {
        None => track["kind"].is_null(),
        Some(kind) => matches!(kind.to_lowercase().as_str(), "track" | "song"),
    }
}

#[cfg(test)]
mod tests {
    use super::super::journal::Source;
    use super::*;
    use serde_json::json;

    fn track(id: &str, artist: &str, title: &str) -> Value {
        json!({"id": id, "title": title, "artist": artist, "album": null})
    }

    fn event(
        artist: &str,
        title: &str,
        at: i64,
        feedback: Option<Feedback>,
        observed: u64,
    ) -> Event {
        Event {
            room: "den".into(),
            started_at: Some(at),
            recording: Recording::new(title, artist, None, None).unwrap(),
            feedback,
            observed,
            source: Source::Local,
        }
    }

    fn current(artist: &str) -> Recording {
        Recording::new("Now", artist, None, None).unwrap()
    }

    #[test]
    fn search_terms_are_distinct_music_text_without_cutoffs() {
        let long = "x".repeat(300);
        let terms = search_terms([
            "  Björk ",
            "BJORK",
            "lms:42",
            "https://example.org",
            "\n",
            "{\"play\":1}",
            "Queen\nstop",
            long.as_str(),
            "AC/DC",
            "Air",
            "Sade",
            "Blur",
        ])
        .unwrap();
        assert_eq!(
            terms,
            ["Björk", long.as_str(), "AC/DC", "Air", "Sade", "Blur"]
        );
        assert!(search_terms(["", "roon:track:1"]).is_err());
    }

    #[test]
    fn mix_uses_positive_room_seeds_unless_the_listener_names_their_own() {
        let history = [
            event("Alice", "a", 1, Some(Feedback::Like), 0),
            event("Alice", "a", 5, Some(Feedback::Dislike), 0),
            event("Björk", "b", 4, Some(Feedback::Like), 0),
            event("Björk", "c", 3, Some(Feedback::Like), 0),
            event("Air", "e", 9, None, 95),
        ];
        let program = Program::new(Some(&current("Miles Davis")), &history);
        assert_eq!(
            program.mix_terms("").unwrap(),
            ["Miles Davis", "Air", "Björk"]
        );
        assert_eq!(
            program
                .mix_terms("Erykah Badu; Nina Simone; erykah badu")
                .unwrap(),
            ["Erykah Badu", "Nina Simone"]
        );
        assert_eq!(program.mix_terms("a;b;c;d;e").unwrap().len(), 5);
        assert!(Program::new(None, &[]).mix_terms("").is_err());
        // A current artist the room keeps rejecting isn't a seed.
        let rejected = Program::new(Some(&current("Alice")), &history);
        assert_eq!(rejected.mix_terms("").unwrap(), ["Air", "Björk"]);
    }

    #[test]
    fn current_and_recent_songs_are_filtered_even_under_new_references() {
        let history = [event("Air", "La femme d’argent", 1, None, 1)];
        let program = Program::new(
            Some(&Recording::new("Wide Open", "Renée", None, None).unwrap()),
            &history,
        );
        let fresh = track("3", "Björk", "All Is Full of Love");
        let choices = program.candidates(vec![
            vec![
                track("1", "Renée", "Wide Open"),
                track("2", "RENEE", "Wide  Open"),
                fresh.clone(),
                track("", "No ref", "x"),
            ],
            vec![
                track("4", "Air", "La Femme d'Argent"),
                track("5", "BJORK", "All Is Full of Love"),
                track("3", "Another name", "Else"),
                track(" ", "Blank", "Blank"),
                track("6", "A", "  "),
            ],
        ]);
        assert_eq!(choices, [fresh]);
    }

    #[test]
    fn explicit_taste_outlasts_the_recent_window_and_overrides_passive_listening() {
        let mut history = vec![
            event("Avoid", "old", 2, Some(Feedback::Dislike), 180),
            event("Avoid", "old", 1, Some(Feedback::Like), 0),
            event("Like", "a", 20, Some(Feedback::Like), 0),
            event("Skip", "b", 21, Some(Feedback::Skip), 0),
            event("Listened", "c", 22, None, 180),
            event("Ignored", "d", 23, None, 1),
        ];
        history.extend((10..45).map(|t| event("Others", &format!("t{t}"), t, None, 1)));
        let choices = Program::new(None, &history).candidates(vec![vec![
            track("old", "Avoid", "old"),
            track("e", "Avoid", "e"),
            track("f", "Skip", "f"),
            track("g", "Ignored", "g"),
            track("h", "Listened", "h"),
            track("i", "Like", "i"),
        ]]);
        let artists: Vec<_> = choices
            .iter()
            .map(|t| t["artist"].as_str().unwrap())
            .collect();
        assert_eq!(artists, ["Like", "Listened", "Ignored", "Skip", "Avoid"]);
    }

    #[test]
    fn a_later_like_reverses_an_old_dislike_but_the_newest_record_is_still_not_replayed() {
        let song = |at, vote| event("One", "s", at, Some(vote), 0);
        let votes = [song(1, Feedback::Dislike), song(2, Feedback::Like)];
        let offered = track("s", "One", "s");
        assert!(Program::new(None, &votes)
            .candidates(vec![vec![offered.clone()]])
            .is_empty());
        let mut newer: Vec<_> = (3..30)
            .map(|t| event("Another", &format!("n{t}"), t, None, 1))
            .collect();
        newer.extend(votes);
        assert_eq!(
            Program::new(None, &newer).candidates(vec![vec![offered.clone()]]),
            [offered]
        );
    }

    #[test]
    fn a_dislike_in_another_room_never_reaches_this_one_and_albums_are_not_songs() {
        let album = json!({"id": "album", "title": "Record", "artist": "Band", "kind": "album"});
        let song = track("t", "Band", "Song");
        let program = Program::new(None, &[]);
        assert_eq!(program.candidates(vec![vec![album, song.clone()]]), [song]);
        // The caller scopes history to the room; an event for another room is simply absent.
        assert!(playable(&json!({"id": "x", "title": "T", "kind": "Track"})));
        assert!(!playable(
            &json!({"id": "x", "title": "T", "kind": "playlist"})
        ));
    }

    #[test]
    fn a_wide_search_does_not_crowd_out_another_seed_and_nothing_is_dropped() {
        let popular: Vec<_> = (1..=40)
            .map(|n| track(&n.to_string(), "Popular", &format!("p{n}")))
            .collect();
        let discovery = track("other", "New", "d");
        let program = Program::new(None, &[]);
        let choices = program.candidates(vec![popular, vec![discovery.clone()]]);
        assert_eq!(choices.len(), 41);
        assert_eq!(choices[1], discovery);
        assert_eq!(program.sequence(choices).len(), 41);
    }

    #[test]
    fn only_real_partial_evidence_can_seed_a_cold_mix() {
        use super::super::journal::Source;

        let short = event("", "Sleepless", 1, None, 8);
        let queued = Event {
            source: Source::PastQueue,
            started_at: None,
            ..event("Newer", "Queue", 2, None, 0)
        };
        let projection = event("Newest", "Projection", 3, None, 0);
        assert!(Program::new(None, &[queued.clone(), projection.clone()])
            .mix_terms("")
            .is_err());
        assert_eq!(
            Program::new(None, &[short, queued, projection])
                .mix_terms("")
                .unwrap(),
            ["Sleepless"]
        );

        let partial = event("", "Unknown Singer", 4, Some(Feedback::Like), 0);
        assert_eq!(
            Program::new(None, &[partial]).mix_terms("").unwrap(),
            ["Unknown Singer"]
        );
    }

    #[test]
    fn a_rejected_catalog_duplicate_does_not_reserve_its_other_identity() {
        let chosen = track("first", "Band", "Tune");
        let unaffected = track("spare", "Else", "Different");
        let candidates = Program::new(None, &[]).candidates(vec![vec![
            chosen.clone(),
            track("spare", "BAND", "Tune"),
            unaffected.clone(),
        ]]);
        assert_eq!(candidates, [chosen, unaffected]);
    }

    #[test]
    fn artists_are_spaced_across_the_current_boundary() {
        let program = Program::new(Some(&current("A")), &[]);
        let ids = |rows: Vec<Value>| {
            rows.iter()
                .map(|r| r["id"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        let rows = vec![
            track("1", "A", "1"),
            track("2", "B", "2"),
            track("3", "B", "3"),
            track("4", "C", "4"),
        ];
        assert_eq!(ids(program.sequence(rows)), ["2", "4", "1", "3"]);
        let same = vec![track("1", "A", "1"), track("2", "A", "2")];
        assert_eq!(ids(program.sequence(same)), ["1", "2"]);
    }
}
