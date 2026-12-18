//! A lease on a player is only as good as its last observed recording and queue.
//! Every write re-reads first, is dispatched once (never retried, even on a timeout)
//! and is then proven against a fresh read of the room (`DJLineup`).
use super::model::{matches, rows_match, same, DiscoveryPage, Event, Kind, QueuePage, Room, Track};
use super::text::{contains, key};
use super::Turn;
use anyhow::{anyhow, bail, Result};

/// The engine's existing phone ops. Tests substitute a scripted room.
pub(crate) trait Player: Sync {
    async fn rooms(&self) -> Result<Vec<Room>>;
    async fn queue(&self, room: &str, offset: u64) -> Result<QueuePage>;
    async fn search(&self, room: &str, query: &str) -> Result<Vec<Track>>;
    async fn discovery(&self, room: &str, offset: Option<u64>) -> Result<DiscoveryPage>;
    async fn mix(&self, room: &str, query: &str) -> Result<Vec<Track>>;
    async fn events(&self, room: &str) -> Result<Vec<Event>>;
    async fn play(&self, room: &str, id: &str, enqueue: bool) -> Result<()>;
}

#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
pub(crate) struct Lineup {
    pub room: Room,
    /// The rows after the current recording. None means the queue can't be established;
    /// never treat that as empty.
    pub upcoming: Option<Vec<Track>>,
}

/// A dispatched write and whether its effect was observed.
pub(crate) struct Sent {
    pub lineup: Lineup,
    pub confirmed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wait {
    /// Nothing observable yet.
    Absent,
    /// The room no longer reads as the pre-write lineup or its natural advance.
    Foreign,
    /// The queue became unreadable after it was readable.
    Unreadable,
    /// A collection's rows are still arriving.
    Settling,
    /// Our recording plays, but someone else's rows follow it.
    Tail,
}

#[derive(Debug, PartialEq)]
enum Verdict {
    Confirmed,
    /// The player accepted the request, but the effect cannot be identified.
    Unverifiable,
    Waiting(Wait),
}

impl Verdict {
    fn or(self, confirmed: bool) -> Self {
        if confirmed {
            Self::Confirmed
        } else {
            self
        }
    }
}

impl Lineup {
    /// The rows that follow the pre-write queue, allowing the room to advance naturally
    /// while the write lands: `advanced` rows of it may have started playing since.
    fn appended<'a>(&self, before: &[Track], now: &'a Lineup) -> Option<&'a [Track]> {
        let rows = now.upcoming.as_deref()?;
        let room = &now.room;
        if room.id != self.room.id || room.output_id != self.room.output_id {
            return None;
        }
        (0..=before.len()).find_map(|advanced| {
            let moved = if advanced == 0 {
                self.same_player(room)
            } else {
                room.playing
                    && room
                        .current
                        .as_ref()
                        .is_some_and(|c| matches(c, &before[advanced - 1]))
            };
            let expected = &before[advanced..];
            (moved && rows.len() >= expected.len() && rows_match(&rows[..expected.len()], expected))
                .then(|| &rows[expected.len()..])
        })
    }

    pub fn next(&self) -> Option<&Track> {
        self.upcoming.as_ref()?.first()
    }

    pub fn same_player(&self, other: &Room) -> bool {
        self.room.id == other.id
            && self.room.output_id == other.output_id
            && self.room.playing == other.playing
            && same(self.room.current.as_ref(), other.current.as_ref())
    }

    pub fn unchanged(&self, other: &Lineup) -> bool {
        self.same_player(&other.room)
            && match (&self.upcoming, &other.upcoming) {
                (Some(a), Some(b)) => rows_match(a, b),
                (None, None) => true,
                _ => false,
            }
    }

    /// On resumption accept only an unchanged queue or its naturally advanced suffix.
    pub fn continues(&self, previous: &Lineup) -> bool {
        let (Some(prior), Some(upcoming), Some(current)) =
            (&previous.upcoming, &self.upcoming, &self.room.current)
        else {
            return false;
        };
        if self.room.id != previous.room.id
            || self.room.output_id != previous.room.output_id
            || !self.room.playing
            || !previous.room.playing
        {
            return false;
        }
        if prior.len() == upcoming.len() {
            return self.unchanged(previous);
        }
        if prior.len() < upcoming.len() {
            return false;
        }
        let played = prior.len() - upcoming.len() - 1;
        matches(current, &prior[played]) && rows_match(&prior[played + 1..], upcoming)
    }

    /// Is the room in a state the write explains, given the lineup it was sent against?
    fn verify(
        &self,
        now: &Lineup,
        previous: Option<&Lineup>,
        track: &Track,
        enqueue: bool,
        own: bool,
    ) -> Verdict {
        let settled = previous.is_some_and(|p| p.unchanged(now));
        if !enqueue {
            let current = now.room.current.as_ref();
            let playing = now.room.playing
                && match track.kind() {
                    Kind::Recording => current.is_some_and(|c| matches(c, track)),
                    Kind::Album => current.is_some_and(|c| on_album(c, track)),
                    Kind::Artist => current.is_some_and(|c| contains(&c.artist, &track.title)),
                    Kind::Collection => !self.unchanged(now) && !now.continues(self),
                };
            return match (playing, track.kind()) {
                (false, Kind::Recording)
                    if current.is_some_and(|c| !matches(c, track))
                        && !same(self.room.current.as_ref(), current) =>
                {
                    Verdict::Waiting(Wait::Foreign)
                }
                (false, _) => Verdict::Waiting(Wait::Absent),
                (true, Kind::Recording)
                    if own
                        && now.upcoming.as_deref().is_some_and(|rows| {
                            !rows.is_empty()
                                && self
                                    .upcoming
                                    .as_deref()
                                    .is_some_and(|before| rows_match(rows, before))
                        }) =>
                {
                    Verdict::Waiting(Wait::Tail)
                }
                (true, Kind::Recording) => Verdict::Confirmed,
                (true, Kind::Collection) if settled => Verdict::Unverifiable,
                (true, _) if settled => Verdict::Confirmed,
                (true, _) => Verdict::Waiting(Wait::Settling),
            };
        }
        let Some(before) = &self.upcoming else {
            // Nothing to compare against. The room is unchanged apart from what the
            // player won't show, so report the write as sent but unconfirmed.
            return if self.same_player(&now.room) {
                Verdict::Unverifiable
            } else {
                Verdict::Waiting(Wait::Foreign)
            };
        };
        let Some(rows) = now.upcoming.as_deref() else {
            return Verdict::Waiting(Wait::Unreadable);
        };
        let Some(added) = self.appended(before, now) else {
            // The whole old queue and our recording may already have played into it.
            let reached = track.kind() == Kind::Recording
                && rows.is_empty()
                && now.room.playing
                && now.room.id == self.room.id
                && now.room.output_id == self.room.output_id
                && now.room.current.as_ref().is_some_and(|c| matches(c, track));
            return Verdict::Waiting(Wait::Foreign).or(reached);
        };
        let Some(first) = added.first() else {
            return Verdict::Waiting(Wait::Absent);
        };
        let fits = match track.kind() {
            Kind::Recording => added.len() == 1 && matches(first, track),
            Kind::Album => on_album(first, track),
            Kind::Artist => contains(&first.artist, &track.title),
            Kind::Collection => true,
        };
        match (fits, settled || track.kind() == Kind::Recording) {
            (false, _) => Verdict::Waiting(Wait::Foreign),
            (true, true) if track.kind() == Kind::Collection => Verdict::Unverifiable,
            (true, true) => Verdict::Confirmed,
            (true, false) => Verdict::Waiting(Wait::Settling),
        }
    }

    pub async fn send<P: Player>(
        &self,
        turn: &Turn<'_>,
        player: &P,
        track: &Track,
        enqueue: bool,
        own: bool,
    ) -> Result<Sent> {
        let name = self.room.label().to_owned();
        let before = read(turn, player, &self.room.id, Some(&self.room)).await?;
        if !self.unchanged(&before) {
            bail!(
                "Playback or the queue changed in {name}. I didn’t send {}.",
                track.label()
            );
        }
        if !track.sendable() {
            bail!(
                "{} has no player reference. Search again in {name}.",
                track.label()
            );
        }
        if enqueue && !self.room.can_queue {
            bail!("{name} can’t queue music. Use Play now instead.");
        }
        // Fetching a queue may involve multiple network calls. Check the
        // current room again before admitting a write against that snapshot.
        if before.room.can_read_queue {
            let rooms = turn.guard(player.rooms()).await?;
            if !rooms.iter().any(|room| before.same_player(room)) {
                bail!(
                    "Playback changed in {name}. I didn’t send {}.",
                    track.label()
                );
            }
        }
        let gate = turn.admit()?;
        turn.record(
            if enqueue {
                "Queue request"
            } else {
                "Play request"
            },
            format!("{} — {} in {name}", track.title, track.artist),
        );
        // Once dispatched, a write runs to completion: a newer request waits for it.
        let dispatched = player.play(&self.room.id, &track.id, enqueue).await;
        drop(gate);
        // Roon can return another list after actually invoking the action.
        // Keep the reply for diagnostics; only a newly observed effect counts.
        let uncertain = dispatched.is_err();
        if let Err(error) = dispatched {
            if !self.room.roon() || track.kind() != Kind::Recording {
                turn.record("Send failed", error.to_string());
                bail!(
                    "{error} Check {name} before trying {} again.",
                    track.label()
                );
            }
            turn.record("Checking Roon", error.to_string());
        }
        let deadline = tokio::time::Instant::now() + turn.timing().confirm;
        let mut previous: Option<Lineup> = None;
        let last = loop {
            let now = match read(turn, player, &self.room.id, Some(&self.room)).await {
                Ok(now) => now,
                Err(error) if super::interrupted(&error) => return Err(error),
                Err(error) => bail!(
                    "Couldn’t confirm {} in {name}: {error} Check the room before trying again.",
                    track.label()
                ),
            };
            let verdict = self.verify(&now, previous.as_ref(), track, enqueue, own);
            let verdict = if uncertain {
                match verdict {
                    Verdict::Unverifiable => break Wait::Unreadable,
                    // An unchanged player or an ordinary advance to the requested
                    // song is not evidence that our command started it.
                    Verdict::Confirmed | Verdict::Waiting(Wait::Tail)
                        if (!enqueue && self.same_player(&now.room)) || now.continues(self) =>
                    {
                        Verdict::Waiting(Wait::Absent)
                    }
                    other => other,
                }
            } else {
                verdict
            };
            match verdict {
                Verdict::Confirmed => {
                    turn.record(
                        if enqueue {
                            "Queue confirmed"
                        } else {
                            "Playback confirmed"
                        },
                        if !enqueue
                            || (now.room.current.as_ref().is_some_and(|c| matches(c, track))
                                && now.upcoming.as_ref().is_some_and(Vec::is_empty))
                        {
                            format!("{} is playing in {name}.", track.title)
                        } else {
                            format!("{} is at the end of the queue.", track.title)
                        },
                    );
                    return Ok(Sent {
                        lineup: now,
                        confirmed: true,
                    });
                }
                Verdict::Unverifiable => {
                    turn.record(
                        "Unconfirmed",
                        format!("Couldn’t identify {} in {name}.", track.label()),
                    );
                    return Ok(Sent {
                        lineup: now,
                        confirmed: false,
                    });
                }
                Verdict::Waiting(Wait::Tail) if tokio::time::Instant::now() >= deadline => {
                    // Playing as asked; the caller decides what an unowned tail means.
                    turn.record(
                        "Playback confirmed",
                        format!("{} is playing; other music follows it.", track.title),
                    );
                    return Ok(Sent {
                        lineup: now,
                        confirmed: true,
                    });
                }
                Verdict::Waiting(reason)
                    if reason == Wait::Foreign || tokio::time::Instant::now() >= deadline =>
                {
                    break reason
                }
                Verdict::Waiting(_) => {}
            }
            previous = Some(now);
            turn.pause(turn.timing().poll).await?;
        };
        turn.record("Unconfirmed", format!("{} — {last:?}", track.title));
        Err(anyhow!(match last {
            Wait::Foreign => format!(
                "Playback or the queue in {name} changed while sending {}. Check the queue before trying again.",
                track.label()
            ),
            Wait::Unreadable => format!(
                "Couldn’t read the queue in {name} after sending {}. Check the queue before trying again.",
                track.label()
            ),
            Wait::Absent | Wait::Settling | Wait::Tail => format!(
                "Couldn’t confirm {} in {name}. Check the queue before trying again.",
                track.label()
            ),
        }))
    }
}

fn on_album(row: &Track, album: &Track) -> bool {
    row.album
        .as_deref()
        .is_some_and(|title| key(title) == key(&album.title))
        && (album.artist.trim().is_empty()
            || key(&album.artist) == "various artists"
            || row.artist.trim().is_empty()
            || album.credits(&row.artist)
            || contains(&row.artist, &album.artist))
}

/// The rest of the queue, or None if it can't be established.
async fn upcoming<P: Player>(
    turn: &Turn<'_>,
    player: &P,
    room: &Room,
) -> Result<Option<Vec<Track>>> {
    if !room.can_read_queue {
        return Ok(None);
    }
    let mut rows = Vec::new();
    let mut offset = 0;
    loop {
        let page = turn.guard(player.queue(&room.id, offset)).await?;
        if page.partial {
            return Ok(None);
        }
        let mut items = page.items.into_iter();
        if offset == 0 {
            let Some(first) = items.next() else {
                return Ok((!room.playing && page.next.is_none()).then(Vec::new));
            };
            // Standalone players page from the current item. Finding it later
            // in the queue doesn't mean the rows before it have played.
            if !room
                .current
                .as_ref()
                .is_some_and(|current| matches(&first, current))
            {
                return Ok(None);
            }
        }
        rows.extend(items.map(|mut row| {
            // Queue rows describe recordings; never let a reference identify one.
            row.id.clear();
            row
        }));
        match page.next {
            None => break,
            Some(next) if next > offset => offset = next,
            Some(_) => return Ok(None),
        }
    }
    Ok(Some(rows))
}

pub(crate) async fn read<P: Player>(
    turn: &Turn<'_>,
    player: &P,
    room: &str,
    expected: Option<&Room>,
) -> Result<Lineup> {
    turn.check()?;
    let rooms = turn.guard(player.rooms()).await?;
    let Some(actual) = rooms.into_iter().find(|r| r.id == room) else {
        let name = expected.map_or("The room", Room::label);
        bail!("{name} is no longer connected. Refresh rooms and try again.");
    };
    if let Some(expected) = expected {
        if expected.output_id != actual.output_id {
            bail!(
                "The speaker in {} changed. Check the room and try again.",
                expected.label()
            );
        }
    }
    let upcoming = upcoming(turn, player, &actual).await?;
    Ok(Lineup {
        room: actual,
        upcoming,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(title: &str) -> Track {
        Track {
            title: title.into(),
            artist: "A".into(),
            ..Track::default()
        }
    }

    fn lineup(current: &str, rows: &[&str]) -> Lineup {
        Lineup {
            room: Room {
                id: "r".into(),
                playing: true,
                current: Some(row(current)),
                can_queue: true,
                can_read_queue: true,
                ..Room::default()
            },
            upcoming: Some(rows.iter().map(|t| row(t)).collect()),
        }
    }

    #[test]
    fn continues_only_on_an_unchanged_queue_or_its_natural_suffix() {
        let lease = lineup("A", &["B", "C"]);
        assert!(lineup("A", &["B", "C"]).continues(&lease));
        assert!(lineup("B", &["C"]).continues(&lease));
        assert!(lineup("C", &[]).continues(&lease));
        assert!(!lineup("X", &["C"]).continues(&lease));
        assert!(!lineup("A", &["C", "B"]).continues(&lease));
        assert!(!lineup("A", &["B", "C", "D"]).continues(&lease));
        let mut paused = lineup("B", &["C"]);
        paused.room.playing = false;
        assert!(!paused.continues(&lease));
        let mut blind = lineup("B", &["C"]);
        blind.upcoming = None;
        assert!(!blind.continues(&lease));
    }

    #[test]
    fn an_append_is_proven_only_at_the_end_and_tolerates_a_natural_advance() {
        let before = lineup("A", &["B"]);
        let mut track = row("New");
        track.id = "r|t".into();
        let verdict = |now: &Lineup| before.verify(now, None, &track, true, false);
        assert_eq!(verdict(&lineup("A", &["B", "New"])), Verdict::Confirmed);
        assert_eq!(verdict(&lineup("B", &["New"])), Verdict::Confirmed);
        assert_eq!(
            verdict(&lineup("A", &["B"])),
            Verdict::Waiting(Wait::Absent)
        );
        assert_eq!(
            verdict(&lineup("A", &["B", "Other"])),
            Verdict::Waiting(Wait::Foreign)
        );
        assert_eq!(
            verdict(&lineup("A", &["B", "Other", "New"])),
            Verdict::Waiting(Wait::Foreign)
        );
        assert_eq!(
            verdict(&lineup("A", &["New", "B"])),
            Verdict::Waiting(Wait::Foreign)
        );
        assert_eq!(
            verdict(&lineup("Z", &["B", "New"])),
            Verdict::Waiting(Wait::Foreign)
        );
        // Advanced past B and into our recording before the first read.
        assert_eq!(verdict(&lineup("New", &[])), Verdict::Confirmed);
        // B played early, but the row after it isn't ours.
        assert_eq!(
            verdict(&lineup("B", &["Other"])),
            Verdict::Waiting(Wait::Foreign)
        );
        let mut blind = lineup("A", &[]);
        blind.upcoming = None;
        assert_eq!(verdict(&blind), Verdict::Waiting(Wait::Unreadable));
    }

    #[test]
    fn collections_must_settle_and_fit_their_kind() {
        let before = lineup("A", &[]);
        let album = Track {
            id: "r|al".into(),
            title: "Blue".into(),
            artist: "Joni".into(),
            kind: Some("album".into()),
            ..Track::default()
        };
        let mut growing = lineup("A", &["One"]);
        if let Some(rows) = growing.upcoming.as_mut() {
            rows[0].album = Some("Blue".into());
            rows[0].artist = "Joni".into();
        }
        assert_eq!(
            before.verify(&growing, None, &album, true, false),
            Verdict::Waiting(Wait::Settling)
        );
        assert_eq!(
            before.verify(&growing, Some(&growing), &album, true, false),
            Verdict::Confirmed
        );
        let mut wrong = lineup("A", &["One"]);
        if let Some(rows) = wrong.upcoming.as_mut() {
            // Same album name, but not the artist the listener selected.
            rows[0].album = Some("Blue".into());
        }
        assert_eq!(
            before.verify(&wrong, Some(&wrong), &album, true, false),
            Verdict::Waiting(Wait::Foreign)
        );
        let playlist = Track {
            kind: Some("playlist".into()),
            ..album.clone()
        };
        assert_eq!(
            before.verify(&wrong, Some(&wrong), &playlist, true, false),
            Verdict::Unverifiable
        );
        assert_eq!(
            before.verify(&before, Some(&before), &playlist, true, false),
            Verdict::Waiting(Wait::Absent)
        );
        let advancing = lineup("A", &["B"]);
        let advanced = lineup("B", &[]);
        assert_eq!(
            advancing.verify(&advanced, Some(&advanced), &playlist, false, false),
            Verdict::Waiting(Wait::Absent)
        );
        let mut playing = lineup("One", &["Two"]);
        if let Some(current) = playing.room.current.as_mut() {
            current.album = Some("Blue".into());
            current.artist = "Joni".into();
        }
        assert_eq!(
            before.verify(&playing, Some(&playing), &album, false, false),
            Verdict::Confirmed
        );
    }

    #[test]
    fn an_owned_opener_waits_for_an_empty_tail() {
        let before = lineup("A", &["B"]);
        let mut track = row("New");
        track.id = "r|t".into();
        assert_eq!(
            before.verify(&lineup("New", &["B"]), None, &track, false, true),
            Verdict::Waiting(Wait::Tail)
        );
        assert_eq!(
            before.verify(&lineup("New", &[]), None, &track, false, true),
            Verdict::Confirmed
        );
        assert_eq!(
            before.verify(&lineup("New", &["B"]), None, &track, false, false),
            Verdict::Confirmed
        );
        assert_eq!(
            before.verify(&lineup("A", &["B"]), None, &track, false, true),
            Verdict::Waiting(Wait::Absent)
        );
        // An intervening row must not be mistaken for the old tail settling.
        assert_eq!(
            before.verify(
                &lineup("New", &["Someone else's pick"]),
                None,
                &track,
                false,
                true,
            ),
            Verdict::Confirmed
        );
    }
}
