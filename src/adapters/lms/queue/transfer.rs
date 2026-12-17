//! Move, copy and swap without synchronizing players or writing saved playlists.
//!
//! LMS has no conditional write or atomic swap. Stage by appending: a swap goes
//! (A, B) -> (A, BA) -> (AB, BA) -> (B, BA) -> (B, A). A failed command can
//! leave duplicates, but never deliberately removes the last copy of either
//! list. A command with a lost reply is not safe to repeat or to roll back.

use super::{
    decimal, index, lms_i64, lms_player_id, only_fields, rows, text, Queue, Stamp, IDENTITY_TAGS,
    MAX_EDIT_QUEUE,
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{collections::HashSet, time::Duration};
use tokio::time::{sleep, timeout, Instant};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Move,
    Copy,
    Swap,
}

#[derive(Clone, Copy)]
enum Playback {
    Stopped,
    Paused,
    Playing {
        seconds: f64,
        observed: Instant,
        seekable: bool,
    },
}

impl Playback {
    fn position(self) -> Option<f64> {
        match self {
            Self::Playing {
                seconds, observed, ..
            } => Some(seconds + observed.elapsed().as_secs_f64()),
            _ => None,
        }
    }

    fn agrees(self, expected: Self) -> bool {
        match (self, expected) {
            (Self::Stopped, Self::Stopped) | (Self::Paused, Self::Paused) => true,
            (Self::Playing { seconds, .. }, Self::Playing { .. }) => {
                // Allow for buffering and the precision of player clocks, but
                // never confirm a restart in place of a seek into the song.
                expected
                    .position()
                    .is_some_and(|wanted| (seconds - wanted).abs() <= 3.0)
            }
            _ => false,
        }
    }
}

// URLs come only from status at this server. They must not be exposed in a
// response, log message, or error. In particular, don't derive Debug here.
struct Snapshot {
    stamp: Stamp,
    urls: Vec<String>,
    playback: Playback,
    shuffled: bool,
}

impl Snapshot {
    fn parse(mut status: Value, limit: u32) -> Result<Self> {
        ensure!(
            lms_i64(status.get("player_connected")) == Some(1),
            "Lyrion player is unavailable"
        );
        ensure!(
            status["sync_master"].is_null() && status["sync_slaves"].is_null(),
            "ungroup both Lyrion players before transferring queues"
        );
        ensure!(
            lms_i64(status.get("randomplay")).unwrap_or(0) == 0,
            "stop Random Play before transferring queues"
        );
        ensure!(
            lms_i64(status.get("waitingToPlay")).unwrap_or(0) == 0,
            "Lyrion playback is still starting"
        );
        let stamp = Stamp::parse(&status)?;
        ensure!(
            stamp.tracks <= limit,
            "Lyrion queue changed or exceeds the {limit}-track snapshot limit"
        );
        let playback = match status["mode"].as_str() {
            Some("stop") => Playback::Stopped,
            Some("pause") if stamp.tracks > 0 => Playback::Paused,
            Some("play") if stamp.tracks > 0 => Playback::Playing {
                seconds: decimal(&status["time"]).context("missing Lyrion playback position")?,
                observed: Instant::now(),
                seekable: lms_i64(status.get("can_seek")) == Some(1),
            },
            _ => bail!("Lyrion reported inconsistent queue and playback state"),
        };
        let shuffled =
            index(status.get("playlist shuffle")).context("missing Lyrion shuffle mode")? != 0;
        rows(&status, 0, stamp.tracks)?;
        let mut urls = Vec::with_capacity(stamp.tracks as usize);
        if let Some(items) = status["playlist_loop"].as_array_mut() {
            for row in items {
                match row["url"].take() {
                    Value::String(url) if !url.is_empty() => urls.push(url),
                    _ => bail!("Lyrion did not provide a transferable queue item"),
                }
            }
        }
        Ok(Self {
            stamp,
            urls,
            playback,
            shuffled,
        })
    }

    fn can_receive(&self, incoming: &Self) -> Result<()> {
        ensure!(
            !self.shuffled,
            "turn off shuffle in the receiving room to preserve queue order"
        );
        ensure!(
            !matches!(
                incoming.playback,
                Playback::Playing {
                    seekable: false,
                    ..
                }
            ),
            "Lyrion cannot resume this playing item at its current position"
        );
        Ok(())
    }
}

impl Queue<'_> {
    pub(super) async fn handoff(&self, action: Action, params: &Value) -> Result<Value> {
        only_fields(params, &["target_zone_id"], true)?;
        let player = lms_player_id(text(params, "target_zone_id")?, "target_zone_id")?;
        ensure!(
            !self.player.eq_ignore_ascii_case(&player)
                && !player.chars().any(|c| c.is_whitespace() || c.is_control()),
            "choose two distinct Lyrion players"
        );
        let target = Queue {
            player: &player,
            ..*self
        };

        // getClient() also accepts names and IP addresses. Never address an
        // alias: it could resolve to the source, or the wrong room entirely.
        let players = self.rpc.get_players().await?;
        for id in [self.player, target.player] {
            let mut matches = players
                .iter()
                .filter(|p| p.playerid.eq_ignore_ascii_case(id));
            let room = matches.next().context("unknown Lyrion player ID")?;
            ensure!(
                room.playerid == id && matches.next().is_none() && room.connected,
                "Lyrion player ID is ambiguous or disconnected"
            );
            ensure!(
                !room.model.eq_ignore_ascii_case("group"),
                "choose individual Lyrion players, not groups"
            );
        }

        let from = self.capture(MAX_EDIT_QUEUE).await?;
        let to = target.capture(MAX_EDIT_QUEUE).await?;
        ensure!(!from.urls.is_empty(), "the source Lyrion queue is empty");
        ensure!(
            action != Action::Swap || !to.urls.is_empty(),
            "swap requires two nonempty Lyrion queues"
        );
        if params["queue_ref"].is_null() && params["queue_revision"].is_null() {
            ensure!(
                to.urls.is_empty(),
                "the destination queue is occupied; read it and confirm replacement first"
            );
        } else {
            target.check_guard(
                &to.stamp,
                text(params, "queue_ref")?,
                text(params, "queue_revision")?,
            )?;
        }
        to.can_receive(&from)?;
        if action == Action::Swap {
            from.can_receive(&to)?;
        }
        // Playlist::addTracks silently drops history first when space is tight.
        let capacity = self
            .rpc
            .execute_at(
                self.server,
                None,
                vec![json!("pref"), json!("maxPlaylistLength"), json!("?")],
            )
            .await?;
        let capacity = index(capacity.get("_p2")).context("unknown Lyrion playlist capacity")?;
        ensure!(
            capacity == 0 || from.stamp.tracks + to.stamp.tracks <= capacity,
            "not enough room to stage both queues without losing history"
        );

        self.recheck(&from).await?;
        target.recheck(&to).await?;
        self.apply(action, &target, &from, &to).await.context(
            "Lyrion handoff not confirmed; inspect both full playlists in Lyrion before retrying. The previous queue may be in the history before the current track",
        )?;
        Ok(json!({"status":"confirmed"}))
    }

    async fn apply(
        &self,
        action: Action,
        target: &Queue<'_>,
        from: &Snapshot,
        to: &Snapshot,
    ) -> Result<()> {
        let staged = target.stage(to, from).await?;
        if action == Action::Swap {
            self.recheck(from).await?;
            let reverse = self.stage(from, to).await?;
            target.recheck(&staged).await?;
            let source = self.prune(reverse, from, to).await?;
            target.prune(staged, to, from).await?;
            self.recheck(&source).await?;
        } else {
            if !to.urls.is_empty() {
                self.recheck(from).await?;
            }
            let destination = target.prune(staged, to, from).await?;
            // A successful write (even a successful seek) does not imply
            // that the original source is still ours to clear.
            self.recheck(from).await?;
            if action == Action::Move {
                self.command(vec![json!("playlist"), json!("clear")])
                    .await?;
                self.capture(0).await?; // must be stopped and empty
                target.recheck(&destination).await?;
            }
        }
        Ok(())
    }

    async fn capture(&self, limit: u32) -> Result<Snapshot> {
        let status = self.status(0, limit, IDENTITY_TAGS).await?;
        self.same_server().await?;
        Snapshot::parse(status, limit)
    }

    async fn recheck(&self, before: &Snapshot) -> Result<()> {
        let now = self.capture(before.stamp.tracks).await?;
        ensure!(
            now.stamp == before.stamp
                && now.urls == before.urls
                && now.shuffled == before.shuffled
                && now.playback.agrees(before.playback),
            "Lyrion queue or playback changed; read both rooms again"
        );
        Ok(())
    }

    async fn command(&self, command: Vec<Value>) -> Result<()> {
        let reply = self
            .rpc
            .execute_at(self.server, Some(self.player), command)
            .await
            .map_err(|_| anyhow!("Lyrion did not acknowledge the handoff command"))?;
        ensure!(reply.is_object(), "invalid Lyrion handoff acknowledgement");
        Ok(())
    }

    async fn stage(&self, old: &Snapshot, incoming: &Snapshot) -> Result<Snapshot> {
        // listRef takes an actual array. urllist splits on commas, and
        // playlistcontrol track_id collapses duplicate library tracks.
        let count = old.stamp.tracks + incoming.stamp.tracks;
        self.command(vec![
            json!("playlist"),
            json!("addtracks"),
            json!("listRef"),
            json!(incoming.urls),
        ])
        .await?;
        let appended = self.capture(count).await?;
        ensure!(
            !appended.shuffled
                && appended.stamp.timestamp != old.stamp.timestamp
                && appended.stamp.current == old.stamp.current.or(Some(0))
                && appended.playback.agrees(old.playback)
                && appended
                    .urls
                    .iter()
                    .eq(old.urls.iter().chain(&incoming.urls)),
            "Lyrion did not stage the expected queue order"
        );

        let cursor =
            old.stamp.tracks + incoming.stamp.current.context("missing incoming cursor")?;
        // A stopped, formerly empty player already points at slot zero.
        // Even a noplay index command would unnecessarily wake it.
        if cursor == 0 && !matches!(incoming.playback, Playback::Playing { .. }) {
            return Ok(appended);
        }
        let mut command = vec![json!("playlist"), json!("index"), json!(cursor), json!(0)];
        let expected = if let Some(seconds) = incoming.playback.position() {
            // playlistJumpCommand passes seekdata straight to Song::open.
            // Don't start at zero and issue a second transport command.
            command.push(json!(0));
            command.push(json!({"timeOffset":seconds}));
            incoming.playback
        } else {
            // LMS ignores the noplay argument unless the player is stopped.
            if !matches!(appended.playback, Playback::Stopped) {
                self.command(vec![json!("stop")]).await?;
                let stopped = self.capture(count).await?;
                ensure!(
                    matches!(stopped.playback, Playback::Stopped)
                        && !stopped.shuffled
                        && stopped.stamp == appended.stamp
                        && stopped.urls == appended.urls,
                    "Lyrion did not stop on the expected playlist"
                );
            }
            command.push(json!(1));
            Playback::Stopped
        };
        self.command(command).await?;
        if matches!(expected, Playback::Playing { .. }) {
            // LMS reports `mode:play` while still buffering. Poll only this
            // transitional state, never retry the command on timeout or error.
            timeout(Duration::from_secs(5), async {
                loop {
                    let status = self.status(0, 0, IDENTITY_TAGS).await?;
                    if lms_i64(status.get("waitingToPlay")) != Some(1) {
                        return Ok::<_, anyhow::Error>(());
                    }
                    sleep(Duration::from_millis(100)).await;
                }
            })
            .await
            .context("Lyrion playback did not start")??;
        }
        let ready = self.capture(count).await?;
        ensure!(
            !ready.shuffled
                && ready.urls == appended.urls
                && ready.stamp.timestamp == appended.stamp.timestamp
                && ready.stamp.current == Some(cursor)
                && ready.playback.agrees(expected),
            "Lyrion did not confirm queue, cursor and playback position"
        );
        Ok(ready)
    }

    async fn prune(
        &self,
        mut staged: Snapshot,
        old: &Snapshot,
        incoming: &Snapshot,
    ) -> Result<Snapshot> {
        if old.urls.is_empty() {
            return Ok(staged);
        }
        self.recheck(&staged).await?;
        // deletetracks removes *all* occurrences by URL. Remove disjoint
        // tracks in one request; only shared occurrences need positional
        // deletes. In particular a single overlap mustn't cost 1000 writes.
        if old.urls.len() > 1 {
            let retained: HashSet<_> = incoming.urls.iter().collect();
            let remove: Vec<_> = old
                .urls
                .iter()
                .filter(|url| !retained.contains(*url))
                .collect();
            if !remove.is_empty() {
                self.command(vec![
                    json!("playlist"),
                    json!("deletetracks"),
                    json!("listRef"),
                    json!(remove),
                ])
                .await?;
                staged.urls.retain(|url| retained.contains(url));
                staged = self.confirm_cut(&staged, incoming, &staged.urls).await?;
            }
        }
        while staged.urls.len() > incoming.urls.len() {
            self.write("delete", 0, None).await?;
            staged = self
                .confirm_cut(&staged, incoming, &staged.urls[1..])
                .await?;
        }
        Ok(staged)
    }

    async fn confirm_cut(
        &self,
        before: &Snapshot,
        incoming: &Snapshot,
        expected: &[String],
    ) -> Result<Snapshot> {
        let remaining = (expected.len() - incoming.urls.len()) as u32;
        let next = self.capture(expected.len() as u32).await?;
        ensure!(
            !next.shuffled
                && next.stamp.timestamp != before.stamp.timestamp
                && next.urls == expected
                && next.stamp.current == incoming.stamp.current.map(|i| i + remaining)
                && next.playback.agrees(before.playback),
            "Lyrion did not confirm removal of the previous queue"
        );
        Ok(next)
    }
}
