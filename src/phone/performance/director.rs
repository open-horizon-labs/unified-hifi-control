//! What each cue does to the room (`DJPerformance.request`, `begin`, `extend`, `observe`).
use super::lineup::{read, Lineup, Player};
use super::model::{rows_match, Event, Kind, Room, Track};
use super::selection::{matches_request, Selection};
use super::taste::Taste;
use super::text::key;
use super::{interrupted, Action, Cue, Outcome, Pending, Receipt, Set, Source, Turn};
use anyhow::{bail, ensure, Result};
use std::collections::HashSet;

fn titles(tracks: &[Track]) -> String {
    tracks
        .iter()
        .map(|t| format!("{} — {}", t.title, t.artist))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Mix terms without one artist, after the listener rejected that artist.
fn without(query: &str, artist: &str) -> String {
    let artist = key(artist);
    query
        .split(';')
        .filter(|term| !term.trim().is_empty() && key(term) != artist)
        .collect::<Vec<_>>()
        .join(";")
}

fn describe(source: &Source) -> String {
    match source {
        Source::Library => "Roon library, one random recording per transition".into(),
        Source::TasteMix => "Listening-memory mix".into(),
        Source::Mix(query) => format!("Mix of “{}”", query.replace(';', ", ")),
    }
}

/// Exact references from a search in this room. Albums, artists and playlists are
/// fine for explicit play; their proof differs (see `Lineup::send`).
fn validate(room: &Room, tracks: &[Track]) -> Result<()> {
    ensure!(!tracks.is_empty(), "Choose at least one track.");
    for track in tracks {
        ensure!(
            track.sendable(),
            "{} has no player reference. Search again in {}.",
            track.label(),
            room.label()
        );
        ensure!(
            track
                .id
                .strip_prefix(room.id.as_str())
                .is_some_and(|rest| rest.starts_with('|')),
            "{} came from another room. Search again in {}.",
            track.label(),
            room.label()
        );
    }
    Ok(())
}

impl Turn<'_> {
    pub(super) async fn initial<P: Player>(&self, player: &P, room: &str) -> Result<Lineup> {
        let expected = self.expected.as_ref();
        let actual = read(self, player, room, expected.map(|s| &s.room)).await?;
        ensure!(
            expected.is_none_or(|before| before.unchanged(&actual)),
            "Playback or the queue changed. I left the room alone."
        );
        Ok(actual)
    }

    /// Listening memory is optional context. Its absence never blocks playback.
    async fn history<P: Player>(&self, player: &P, room: &str) -> Result<Vec<Event>> {
        match self.guard(player.events(room)).await {
            Ok(events) => Ok(events),
            Err(error) if interrupted(&error) => Err(error),
            Err(error) => {
                self.record("Listening history unavailable", error.to_string());
                Ok(Vec::new())
            }
        }
    }

    /// Search results to choose from. Never writes.
    pub(super) async fn preview<P: Player>(
        &self,
        player: &P,
        room_id: &str,
        cue: &Cue,
    ) -> Result<Outcome> {
        let query = cue.query.as_deref().unwrap_or_default().trim();
        ensure!(!query.is_empty(), "Enter an artist or a song title.");
        let rooms = self.guard(player.rooms()).await?;
        let Some(room) = rooms.into_iter().find(|r| r.id == room_id) else {
            bail!("The pinned room is no longer available.");
        };
        ensure!(room.can_search, "Choose a room that supports music search.");
        let results = self.guard(player.search(room_id, query)).await?;
        let mut seen = HashSet::new();
        let tracks: Vec<Track> = results
            .into_iter()
            .filter(|t| {
                let selected = match cue.required_artist.as_deref().filter(|a| !a.is_empty()) {
                    Some(artist) => t.playable() && matches_request(t, Some(artist), query),
                    None => t.sendable(),
                };
                selected && seen.insert(t.id.clone())
            })
            .collect();
        self.record(
            format!("Search · {}", room.label()),
            format!("“{query}” · matches: {}", tracks.len()),
        );
        let notice = if tracks.is_empty() {
            format!(
                "No matches in {}. Try another title or artist.",
                room.label()
            )
        } else {
            String::new()
        };
        Ok(Outcome {
            notice,
            tracks: Some(tracks),
            receipt: None,
        })
    }

    /// The listener's own choice: play now, add to the end, or after the current track.
    pub(super) async fn direct<P: Player>(
        &self,
        player: &P,
        room_id: &str,
        action: Action,
        tracks: Vec<Track>,
        pending: Option<Pending>,
    ) -> Result<Outcome> {
        if action == Action::Accept {
            let Some(pending) = pending.filter(|p| p.room == room_id) else {
                return Ok(Outcome::notice("Nothing is waiting for confirmation."));
            };
            self.record(
                format!("Confirmed · {}", pending.snapshot.room.label()),
                pending.prompt,
            );
            // The first write re-reads and refuses unless the queue still matches the question.
            return self
                .deliver(player, pending.snapshot, &pending.tracks, true)
                .await;
        }
        let snapshot = self.initial(player, room_id).await?;
        let room = &snapshot.room;
        let name = room.label().to_owned();
        validate(room, &tracks)?;
        let verb = match action {
            Action::Play => "Play now",
            Action::Append => "Add to queue",
            _ => "Play next",
        };
        self.record(format!("{verb} · {name}"), titles(&tracks));
        match action {
            Action::Play => {
                ensure!(
                    tracks.len() == 1 || room.can_queue,
                    "{name} can’t queue music. Play one track at a time."
                );
                self.deliver(player, snapshot, &tracks, false).await
            }
            Action::Append => {
                ensure!(
                    room.can_queue,
                    "{name} can’t queue music. Use Play now instead."
                );
                self.deliver(player, snapshot, &tracks, true).await
            }
            Action::AfterCurrent => {
                ensure!(
                    room.can_queue,
                    "{name} can’t queue music. Use Play now instead."
                );
                ensure!(
                    room.playing,
                    "Resume playback in {name} before adding music."
                );
                let Some(upcoming) = &snapshot.upcoming else {
                    bail!("I can’t see the queue in {name}. Use Add to queue instead.");
                };
                // Players only append. Ask before putting the request behind someone's next track.
                if let Some(next) = upcoming.first() {
                    let more = match tracks.len() {
                        1 => String::new(),
                        n => format!(" and {} more", n - 1),
                    };
                    let prompt = format!(
                        "“{}” is next in {name}. “{}”{more} would go at the end.",
                        next.title, tracks[0].title
                    );
                    self.record("Next slot occupied", prompt.clone());
                    let room = room_id.to_owned();
                    self.commit(move |state| {
                        state.pending = Some(Pending {
                            room,
                            snapshot,
                            tracks,
                            prompt,
                        });
                    })?;
                    return Ok(Outcome::default());
                }
                self.deliver(player, snapshot, &tracks, true).await
            }
            _ => bail!("Unsupported DJ action."),
        }
    }

    /// Send each item in order, proving each against the lineup the previous one left.
    /// Stop at the first failure and say exactly how far it got. Never retry.
    async fn deliver<P: Player>(
        &self,
        player: &P,
        base: Lineup,
        tracks: &[Track],
        enqueue: bool,
    ) -> Result<Outcome> {
        let name = base.room.label().to_owned();
        let mut lineup = base;
        let mut sent: Vec<Track> = Vec::new();
        let mut blind = 0usize;
        let mut opaque = 0usize;
        let mut failure = None;
        for (index, track) in tracks.iter().enumerate() {
            match lineup
                .send(self, player, track, enqueue || index > 0, false)
                .await
            {
                Ok(result) => {
                    if !result.confirmed {
                        if result.lineup.upcoming.is_none() || lineup.upcoming.is_none() {
                            blind += 1;
                        } else {
                            opaque += 1;
                        }
                    }
                    let next = result.lineup;
                    let foreign_tail = !enqueue
                        && index == 0
                        && tracks.len() > 1
                        && track.kind() == Kind::Recording
                        && next.upcoming.as_deref().is_some_and(|rows| {
                            !rows.is_empty()
                                && lineup
                                    .upcoming
                                    .as_deref()
                                    .is_none_or(|before| !rows_match(rows, before))
                        });
                    lineup = next;
                    sent.push(track.clone());
                    if foreign_tail {
                        let error = anyhow::anyhow!("The queue changed. I left the rest alone.");
                        self.record("Stopped", error.to_string());
                        failure = Some(error);
                        break;
                    }
                }
                Err(error) if interrupted(&error) => return Err(error),
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            }
        }
        let receipt = (failure.is_none() && blind + opaque == 0).then_some(if enqueue {
            Receipt::Queued
        } else {
            Receipt::Playing
        });
        let notice = match (failure, sent.as_slice()) {
            (Some(error), []) => return Err(error),
            (Some(error), _) => {
                format!("Sent {} of {} to {name}. {error}", sent.len(), tracks.len())
            }
            (None, _) if blind + opaque > 0 => {
                format!("Sent {} to {name}.", titles(&sent))
            }
            (None, [only]) if enqueue => format!("Added {} to the end of the queue.", only.label()),
            (None, [only]) => format!("Playing {}.", only.label()),
            (None, [first, ..]) if !enqueue => {
                format!(
                    "Playing {} and queued {} more.",
                    first.label(),
                    sent.len() - 1
                )
            }
            (None, _) => format!("Added {} items to the end of the queue.", sent.len()),
        };
        let mut notice = notice;
        if blind > 0 {
            notice.push_str(&format!(
                " {name} can’t show its queue, so I couldn’t confirm {blind} of them."
            ));
        }
        if opaque > 0 {
            notice.push_str(
                " The player accepted the request, but I couldn’t confirm the collection.",
            );
        }
        Ok(Outcome {
            notice,
            tracks: Some(sent),
            receipt,
        })
    }

    /// Surprise, more like this, or not this: start or redirect a continuous set.
    pub(super) async fn programme<P: Player>(
        &self,
        player: &P,
        room_id: &str,
        cue: Cue,
        previous: Option<Set>,
    ) -> Result<Outcome> {
        let Cue {
            action,
            query,
            profile,
            required_artist,
            ..
        } = cue;
        let previous = previous.filter(|set| set.room == room_id);
        let taste = match (profile.as_deref(), &previous) {
            (Some(profile), _) => Taste::parse(profile),
            (None, Some(set)) => set.taste.clone(),
            (None, None) => Taste::default(),
        };
        let snapshot = self.initial(player, room_id).await?;
        let room = snapshot.room.clone();
        let name = room.label().to_owned();
        ensure!(room.can_search, "Choose a room that supports music search.");
        let query = query.map(|q| q.trim().to_owned()).filter(|q| !q.is_empty());
        let fallback = if room.roon() {
            Source::Library
        } else {
            Source::TasteMix
        };
        let mut brief = previous
            .as_ref()
            .map(|s| s.brief.clone())
            .unwrap_or_default();
        brief.required_artist = required_artist.filter(|artist| !artist.trim().is_empty());
        if let Some(artist) = &brief.required_artist {
            let requested = key(artist);
            brief.artists.retain(|name| key(name) != requested);
        }
        let (source, after) = match action {
            Action::Surprise => {
                brief.anchor = None;
                brief.discovery = true;
                (query.map_or(fallback, Source::Mix), false)
            }
            Action::Similar => {
                let Some(current) = room.current.clone() else {
                    bail!("Play a track first, then ask for more like it.");
                };
                ensure!(
                    !current.artist.trim().is_empty(),
                    "I can’t tell who’s playing in {name}. Search for an artist instead."
                );
                let seed = query.unwrap_or_else(|| current.artist.clone());
                brief.discovery = false;
                brief.anchor = Some(current);
                // Keep what's playing; the first pick follows it.
                (Source::Mix(seed), room.playing)
            }
            Action::Reject => {
                let Some(current) = room.current.clone() else {
                    bail!("Nothing is playing in {name}.");
                };
                let artist = key(&current.artist);
                if !artist.is_empty() && !brief.artists.iter().any(|a| key(a) == artist) {
                    brief.artists.push(current.artist.clone());
                }
                let was_similar = brief.anchor.take().is_some();
                let source = match (query, previous.as_ref().map(|s| &s.source)) {
                    (Some(query), _) => Source::Mix(query),
                    (None, Some(Source::Library)) => Source::Library,
                    (None, Some(Source::TasteMix)) if !was_similar => Source::TasteMix,
                    (None, Some(Source::Mix(seeds))) if !was_similar => {
                        let seeds = without(seeds, &current.artist);
                        if seeds.trim().is_empty() {
                            Source::TasteMix
                        } else {
                            Source::Mix(seeds)
                        }
                    }
                    _ => fallback,
                };
                brief.rejected.push(current);
                (source, false)
            }
            _ => bail!("Unsupported DJ action."),
        };
        self.record(
            format!("{:?} · {name}", action),
            format!(
                "{}{}",
                describe(&source),
                if brief.artists.is_empty() {
                    String::new()
                } else {
                    format!(" · avoiding {}", brief.artists.join(", "))
                }
            ),
        );
        if after {
            ensure!(
                room.can_queue,
                "{name} can’t queue music. Use Play now instead."
            );
            ensure!(
                snapshot.upcoming.is_some(),
                "I can’t see the queue in {name}. Use Search to add a track."
            );
        }
        let history = self.history(player, room_id).await?;
        let mut set = Set {
            room: room_id.to_owned(),
            source,
            brief,
            taste,
            lease: None,
            played: Vec::new(),
        };
        // A redirect revokes outstanding programming even if nothing new matches.
        let committed = set.clone();
        self.commit(move |state| state.set = Some(committed))?;
        let excluding = snapshot.upcoming.clone().unwrap_or_default();
        let Some(first) = self
            .choose(player, &mut set, &room, &history, &excluding)
            .await?
        else {
            bail!("No other playable tracks matched. Try Search or change your request.");
        };
        self.begin(player, set, first, after, snapshot, &history)
            .await
    }

    /// One recording from the set's source. A Roon library that can't be browsed
    /// (not paired, read-only) falls back to a listening-memory mix for this set.
    async fn choose<P: Player>(
        &self,
        player: &P,
        set: &mut Set,
        room: &Room,
        history: &[Event],
        excluding: &[Track],
    ) -> Result<Option<Track>> {
        let selection = Selection {
            room,
            history,
            brief: &set.brief,
            taste: &set.taste,
            now: self.now,
        };
        match &set.source {
            Source::Mix(query) => return selection.mix(self, player, query, excluding).await,
            Source::TasteMix => {
                let seeds = set.taste.seeds(&set.brief.artists);
                return selection.mix(self, player, &seeds, excluding).await;
            }
            Source::Library => {}
        }
        match selection.library(self, player, excluding).await {
            Err(error) if !interrupted(&error) => {
                let seeds = set.taste.seeds(&set.brief.artists);
                self.record(
                    "Roon library unavailable",
                    format!("{error} Using a listening-memory mix instead."),
                );
                let pick = selection.mix(self, player, &seeds, excluding).await;
                set.source = Source::TasteMix;
                pick
            }
            other => other,
        }
    }

    async fn begin<P: Player>(
        &self,
        player: &P,
        mut set: Set,
        first: Track,
        after: bool,
        snapshot: Lineup,
        history: &[Event],
    ) -> Result<Outcome> {
        // The DJ owns an opener only if nothing else is queued behind it.
        let sent = snapshot.send(self, player, &first, after, !after).await?;
        set.played.push(first.clone());
        if !after && matches!(set.source, Source::Library) {
            // Don't bring the displaced queue back in the next library draw.
            set.played
                .extend(snapshot.upcoming.iter().flatten().cloned());
        }
        let tracks = Some(vec![first.clone()]);
        let observed = sent.lineup;
        let queued = after && snapshot.next().is_some();
        let declined = if queued {
            // Appending to someone else's queue does not authorize future refills.
            Some(format!("Added {} to the end of the queue.", first.label()))
        } else if !sent.confirmed || !observed.room.can_queue || observed.upcoming.is_none() {
            Some(format!(
                "Playing {}. I can’t check the queue here, so I won’t add more.",
                first.label()
            ))
        } else if !after && observed.next().is_some() {
            Some(format!(
                "Playing {}. Other music is queued after it, so I won’t add more.",
                first.label()
            ))
        } else {
            None
        };
        if let Some(notice) = declined {
            self.record("Single pick", notice.clone());
            self.commit(move |state| state.set = Some(set))?;
            return Ok(Outcome {
                notice,
                tracks,
                receipt: (queued && sent.confirmed).then_some(Receipt::Queued),
            });
        }
        set.lease = Some(observed);
        let committed = set.clone();
        self.commit(move |state| state.set = Some(committed))?;
        let opened = if after {
            format!("Queued {}.", first.label())
        } else {
            format!("Playing {}.", first.label())
        };
        let receipt = if after {
            Receipt::Queued
        } else {
            Receipt::Playing
        };
        let (notice, receipt) = match self.extend(player, &mut set, history).await {
            Ok(Some(more)) if set.lease.is_none() => (more, Some(Receipt::Finished)),
            Ok(Some(more)) => (format!("{opened} {more}"), Some(receipt)),
            Ok(None) => (opened, Some(receipt)),
            Err(error) if interrupted(&error) => return Err(error),
            Err(error) => {
                self.record("Stopped", error.to_string());
                set.lease = None;
                self.commit(move |state| state.set = Some(set))?;
                (format!("{opened} {error}"), None)
            }
        };
        Ok(Outcome {
            notice,
            tracks,
            receipt,
        })
    }

    /// Keep exactly one chosen recording ahead of the listener, never a whole page.
    async fn extend<P: Player>(
        &self,
        player: &P,
        set: &mut Set,
        history: &[Event],
    ) -> Result<Option<String>> {
        let Some(lease) = set.lease.clone() else {
            return Ok(None);
        };
        if !lease.room.playing || lease.upcoming.as_ref().is_none_or(|rows| !rows.is_empty()) {
            return Ok(None);
        }
        let played = set.played.clone();
        let Some(next) = self
            .choose(player, set, &lease.room, history, &played)
            .await?
        else {
            self.record("Set complete", "No more eligible tracks.");
            set.lease = None;
            let committed = set.clone();
            self.commit(move |state| state.set = Some(committed))?;
            return Ok(Some(
                "No more matches. The rest of the queue stays as it is.".into(),
            ));
        };
        let sent = lease.send(self, player, &next, true, false).await?;
        set.played.push(next.clone());
        set.lease = Some(sent.lineup);
        let committed = set.clone();
        self.commit(move |state| state.set = Some(committed))?;
        Ok(Some(format!("Next: {}.", next.label())))
    }

    /// Called for a newly observed recording or on returning to the app, never on a timer.
    /// Only an unchanged queue or its natural advance keeps the set.
    pub(super) async fn observe<P: Player>(
        &self,
        player: &P,
        mut set: Set,
        profile: Option<String>,
    ) -> Result<Outcome> {
        let taste = profile.as_deref().map(Taste::parse);
        let Some(lease) = set.lease.clone() else {
            return Ok(Outcome::default());
        };
        let current = read(self, player, &set.room, Some(&lease.room)).await?;
        if current.unchanged(&lease) && current.next().is_some() {
            if let Some(taste) = taste {
                self.commit(|state| {
                    if let Some(set) = state.set.as_mut() {
                        set.taste = taste;
                    }
                })?;
            }
            return Ok(Outcome::default());
        }
        if let Some(taste) = taste {
            set.taste = taste;
        }
        if !current.continues(&lease) {
            self.record(
                "Playback changed",
                format!("Left the queue in {} alone.", current.room.label()),
            );
            set.lease = None;
            self.commit(move |state| state.set = Some(set))?;
            return Ok(Outcome::notice("Playback changed. I left the queue alone."));
        }
        set.lease = Some(current);
        let committed = set.clone();
        self.commit(move |state| state.set = Some(committed))?;
        let room = set.room.clone();
        let history = self.history(player, &room).await?;
        let Some(notice) = self.extend(player, &mut set, &history).await? else {
            return Ok(Outcome::default());
        };
        Ok(Outcome {
            notice,
            receipt: Some(if set.lease.is_some() {
                Receipt::Queued
            } else {
                Receipt::Finished
            }),
            tracks: None,
        })
    }
}
