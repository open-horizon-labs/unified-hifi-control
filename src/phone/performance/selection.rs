//! Grounds the DJ's own choices in what the room has actually played. Nothing here
//! decides what the listener meant; it only rules recordings in or out (`DJSelection`).
use super::lineup::Player;
use super::model::{observations, Event, Feedback, Room, Track};
use super::taste::{edition, Avoid, Taste};
use super::text::{contains, key};
use super::Turn;
use anyhow::Result;

const WEEK: f64 = 7.0 * 24.0 * 60.0 * 60.0;

/// A change to the current session, not a learned preference. Reset by `end`.
#[derive(Clone, Debug, Default)]
pub(crate) struct Brief {
    /// Artists rejected during this set, matched against credits only so that
    /// rejecting "Yes" never excludes every title containing "yes".
    pub artists: Vec<String>,
    /// Recordings rejected during this set.
    pub rejected: Vec<Track>,
    /// "More like this" seed. Cleared by a rejection or a surprise.
    pub anchor: Option<Track>,
    /// An explicit "by artist" request, not just a search hint.
    pub required_artist: Option<String>,
    /// Prefer recordings this room hasn't played.
    pub discovery: bool,
}

pub(crate) struct Selection<'a> {
    pub room: &'a Room,
    pub history: &'a [Event],
    pub brief: &'a Brief,
    pub taste: &'a Taste,
    pub now: f64,
}

/// One of the credited names, so "A" never rejects "A Tribe Called Quest".
fn credited(artist: &str, name: &str) -> bool {
    let name = key(name);
    !name.is_empty()
        && artist.split([',', '&', '/', ';', '+']).any(|part| {
            let part = key(part);
            part == name
                || [" feat ", " featuring ", " ft ", " with "]
                    .iter()
                    .any(|sep| part.split(sep).any(|p| p == name))
        })
}

/// A single artist seed can include a catalog qualifier. Roon's fuzzy hits
/// are suggestions, not proof of either the credit or the qualifier.
pub(super) fn matches_request(track: &Track, artist: Option<&str>, query: &str) -> bool {
    let Some(artist) = artist.filter(|a| !a.is_empty()) else {
        return true;
    };
    if !(track.credits(artist) || credited(&track.artist, artist)) {
        return false;
    }
    let Some(theme) = query.strip_prefix(artist).and_then(|s| s.strip_prefix(' ')) else {
        return true;
    };
    contains(&track.title, theme)
        || track.album.as_deref().is_some_and(|a| contains(a, theme))
        || track.genre.as_deref().is_some_and(|g| contains(g, theme))
}

fn heard(event: &Event, track: &Track) -> bool {
    !event.title.is_empty()
        && key(&event.title) == key(&track.title)
        && (key(&event.artist) == key(&track.artist) || track.credits(&event.artist))
}

impl Selection<'_> {
    fn terms(&self) -> impl Iterator<Item = &str> {
        self.taste.avoid.iter().filter_map(|rule| match rule {
            Avoid::Term(term) => Some(term.as_str()),
            _ => None,
        })
    }

    fn excluded_value(&self, value: &str) -> bool {
        self.terms().any(|term| contains(value, term))
    }

    pub fn excluded(&self, track: &Track) -> bool {
        if self.terms().next().is_some() {
            if let Some(genre) = track.genre.as_deref() {
                if self.excluded_value(genre) {
                    return true;
                }
                // "Electronic Dance Music" is also excluded by "EDM".
                for tag in genre.split(['/', ',', ';']) {
                    let tag = key(tag);
                    let words: Vec<&str> = tag.split(' ').collect();
                    let acronym: String = words.iter().filter_map(|w| w.chars().next()).collect();
                    if words.len() > 1 && self.excluded_value(&acronym) {
                        return true;
                    }
                }
            }
            if self.excluded_value(&track.artist)
                || self.excluded_value(track.album.as_deref().unwrap_or_default())
                || self.excluded_value(&track.title)
            {
                return true;
            }
        }
        if self.brief.rejected.iter().any(|r| r.same_song(track))
            || self
                .brief
                .artists
                .iter()
                .any(|a| credited(&track.artist, a) || track.credits(a))
        {
            return true;
        }
        self.taste.avoid.iter().any(|rule| match rule {
            Avoid::Term(_) => false,
            Avoid::Recording { title, artist } => {
                key(title) == key(&track.title)
                    && (key(artist) == key(&track.artist) || track.credits(artist))
            }
            Avoid::Edition(words) => edition(words, &track.title, track.album.as_deref()),
            Avoid::Repeats => self.history.iter().any(|e| {
                e.room_id == self.room.id
                    && e.listened()
                    && e.started_at.is_some_and(|t| t >= self.now - WEEK)
                    && heard(e, track)
            }),
        })
    }

    /// Repeat avoidance and votes (`DJSelection.allows` with nothing named).
    pub fn allows(&self, track: &Track) -> bool {
        if key(&track.artist).is_empty() || key(&track.title).is_empty() || self.excluded(track) {
            return false;
        }
        if self
            .room
            .current
            .as_ref()
            .is_some_and(|c| c.same_song(track))
        {
            return false;
        }
        let mut vote: Option<&Event> = None;
        let mut newest: Option<&Event> = None;
        for event in self.history.iter().filter(|e| e.room_id == self.room.id) {
            let listened = event.listened();
            if listened {
                if let Some(date) = event.started_at {
                    if newest.and_then(|n| n.started_at).is_none_or(|d| date > d) {
                        newest = Some(event);
                    }
                }
            }
            if !heard(event, track) {
                continue;
            }
            if self.excluded(&event.track()) {
                return false;
            }
            if listened {
                if self.brief.discovery {
                    return false;
                }
                if event.feedback.is_some() {
                    if let Some(date) = event.started_at {
                        if vote.and_then(|v| v.started_at).is_none_or(|d| date > d) {
                            vote = Some(event);
                        }
                    }
                }
            }
        }
        if newest.is_some_and(|n| heard(n, track)) {
            return false;
        }
        !matches!(
            vote.and_then(|v| v.feedback),
            Some(Feedback::Dislike | Feedback::Skip)
        )
    }

    fn eligible(&self, track: &Track, excluding: &[Track], query: &str) -> bool {
        track.playable()
            && !track.artist.trim().is_empty()
            && matches_request(track, self.brief.required_artist.as_deref(), query)
            && !self.excluded(track)
            && !self
                .room
                .current
                .as_ref()
                .is_some_and(|c| track.same_song(c))
            && !excluding.iter().any(|t| track.same_song(t))
    }

    fn preference(&self, track: &Track) -> u8 {
        let artist = self
            .taste
            .artists
            .iter()
            .any(|a| track.credits(a) || credited(&track.artist, a));
        let style = track
            .genre
            .as_deref()
            .is_some_and(|genre| self.taste.styles.iter().any(|style| contains(genre, style)));
        u8::from(artist) + u8::from(style)
    }

    /// Browse the whole Roon library from a random row, one page at a time, wrapping once.
    /// Never keep a pool of expiring references between player transitions.
    pub async fn library<P: Player>(
        &self,
        turn: &Turn<'_>,
        player: &P,
        excluding: &[Track],
    ) -> Result<Option<Track>> {
        let observed = observations(&self.room.id, self.history);
        let mut offset: Option<u64> = None;
        let mut remaining: Option<u64> = None;
        loop {
            let page = turn.guard(player.discovery(&self.room.id, offset)).await?;
            turn.record(
                "Roon library",
                format!(
                    "Tracks returned: {} · catalog size: {} · offset: {}",
                    page.tracks.len(),
                    page.total,
                    page.offset
                ),
            );
            if page.total == 0 || page.consumed == 0 {
                return Ok(None);
            }
            let mut fresh = Vec::new();
            let mut familiar = Vec::new();
            for track in &page.tracks {
                if track.kind() != super::model::Kind::Recording
                    || track.kind.is_none()
                    || !self.eligible(track, excluding, "")
                {
                    continue;
                }
                let prior: Vec<&&Event> = observed.iter().filter(|e| heard(e, track)).collect();
                if prior.is_empty() {
                    fresh.push((track, self.preference(track)));
                } else if !observed.first().is_some_and(|e| heard(e, track))
                    && !prior.iter().any(|e| self.excluded(&e.track()))
                {
                    let vote = prior.iter().find_map(|e| e.feedback);
                    if !matches!(vote, Some(Feedback::Skip | Feedback::Dislike)) {
                        familiar.push((track, self.preference(track)));
                    }
                }
            }
            turn.record(
                "Selection",
                format!(
                    "Outside history: {} · in history: {} · excluded: {}",
                    fresh.len(),
                    familiar.len(),
                    page.tracks.len() - fresh.len() - familiar.len()
                ),
            );
            let mut pool = if fresh.is_empty() { familiar } else { fresh };
            if let Some(best) = pool.iter().map(|(_, score)| *score).max() {
                pool.retain(|(_, score)| *score == best);
                let pick = pool[turn.random(pool.len())].0.clone();
                turn.record("Library pick", format!("{} — {}", pick.title, pick.artist));
                return Ok(Some(pick));
            }
            let left = remaining
                .unwrap_or(page.total)
                .saturating_sub(page.consumed);
            if left == 0 {
                return Ok(None);
            }
            remaining = Some(left);
            offset = Some((page.offset + page.consumed) % page.total);
        }
    }

    /// The best eligible recording from a fresh listening-memory mix. A mix is searched
    /// again on every refill because search references expire.
    pub async fn mix<P: Player>(
        &self,
        turn: &Turn<'_>,
        player: &P,
        query: &str,
        excluding: &[Track],
    ) -> Result<Option<Track>> {
        let tracks = turn.guard(player.mix(&self.room.id, query)).await?;
        let shown = if query.trim().is_empty() {
            "listening history".to_owned()
        } else {
            format!("“{}”", query.replace(';', ", "))
        };
        turn.record(
            format!("Mix · {}", self.room.label()),
            format!("{shown} · candidates: {}", tracks.len()),
        );
        // Artist searches may also return unrelated title matches, and memory
        // may rank those ahead of the artist we were asked to follow.
        let anchor = self
            .brief
            .anchor
            .as_ref()
            .filter(|anchor| key(query) == key(&anchor.artist));
        for track in tracks {
            if anchor.is_none_or(|a| track.credits(&a.artist) || credited(&track.artist, &a.artist))
                && self.eligible(&track, excluding, query)
                && self.allows(&track)
            {
                turn.record("Mix pick", format!("{} — {}", track.title, track.artist));
                return Ok(Some(track));
            }
        }
        turn.record("Mix", "Every candidate was played, rejected or excluded.");
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn history(value: serde_json::Value) -> Vec<Event> {
        serde_json::from_value(value).unwrap_or_default()
    }

    fn track(title: &str, artist: &str) -> Track {
        Track {
            id: "r|x".into(),
            title: title.into(),
            artist: artist.into(),
            ..Track::default()
        }
    }

    fn room() -> Room {
        Room {
            id: "r".into(),
            current: Some(track("Now", "Playing")),
            ..Room::default()
        }
    }

    #[test]
    fn exclusions_cover_genre_acronyms_rejections_and_profile_rules() {
        let room = room();
        let brief = Brief {
            artists: vec!["Yes".into()],
            rejected: vec![track("Gone", "Away")],
            ..Brief::default()
        };
        let taste = Taste::parse(
            "- Avoid unless requested: EDM; Country; Remixes; Hurt by Johnny Cash; Repeats from the past week",
        );
        let events = history(json!([
            {"roomID":"r","title":"Recent","artist":"A","startedAt":1_000_000,"observedSeconds":120},
            {"roomID":"r","title":"Ancient","artist":"A","startedAt":1,"observedSeconds":120}
        ]));
        let s = Selection {
            room: &room,
            history: &events,
            brief: &brief,
            taste: &taste,
            now: 1_000_100.0,
        };
        let mut dance = track("Beat", "DJ");
        dance.genre = Some("Pop/Electronic Dance Music".into());
        assert!(s.excluded(&dance));
        assert!(s.excluded(&track("Gone", "Away")));
        assert!(s.excluded(&track("Road (Country Mix)", "B")));
        assert!(s.excluded(&track("Song (Club Remix)", "B")));
        assert!(s.excluded(&track("Hurt", "Johnny Cash")));
        assert!(!s.excluded(&track("Hurt", "Nine Inch Nails")));
        assert!(s.excluded(&track("Recent", "A")));
        assert!(!s.excluded(&track("Ancient", "A")));
        assert!(!s.excluded(&track("Countryside", "B")));
        assert!(s.excluded(&track("Roundabout", "Yes")));
        assert!(s.excluded(&track("Duet", "Yes & Friends")));
        assert!(!s.excluded(&track("Yes", "The Beatles")));
        assert!(s.excluded(&track("Song", "Other feat. Yes")));
        assert!(!s.excluded(&track("Song", "Yes Please")));
    }

    #[test]
    fn allows_respects_votes_the_latest_listen_and_discovery() {
        let room = room();
        let taste = Taste::default();
        let events = history(json!([
            {"roomID":"r","title":"Liked","artist":"A","startedAt":10,"feedback":"like"},
            {"roomID":"r","title":"Skipped","artist":"A","startedAt":11,"feedback":"skip"},
            {"roomID":"r","title":"Skipped","artist":"A","startedAt":12,"observedSeconds":200},
            {"roomID":"r","title":"Latest","artist":"A","startedAt":30,"observedSeconds":200},
            {"roomID":"r","title":"Queued","artist":"A","source":"pastQueue"},
            {"roomID":"elsewhere","title":"Foreign","artist":"A","startedAt":40,"feedback":"dislike"}
        ]));
        let brief = Brief::default();
        let s = Selection {
            room: &room,
            history: &events,
            brief: &brief,
            taste: &taste,
            now: 50.0,
        };
        assert!(s.allows(&track("Liked", "A")));
        // A later passive play is not a change of vote.
        assert!(!s.allows(&track("Skipped", "A")));
        assert!(!s.allows(&track("Latest", "A")));
        assert!(s.allows(&track("Queued", "A")));
        assert!(s.allows(&track("Foreign", "A")));
        assert!(!s.allows(&track("Now", "Playing")));
        assert!(!s.allows(&track("No artist", " ")));
        let discovery = Brief {
            discovery: true,
            ..Brief::default()
        };
        let s = Selection {
            room: &room,
            history: &events,
            brief: &discovery,
            taste: &taste,
            now: 50.0,
        };
        assert!(!s.allows(&track("Liked", "A")));
        assert!(s.allows(&track("Queued", "A")));
    }
}
