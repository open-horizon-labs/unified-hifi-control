//! The DJ queue contract over Lyrion's positional playlist commands.

mod transfer;

use super::{lms_i64, lms_player_id, row_image_key, LmsAdapter, LmsRpc};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, sync::LazyLock};
use tokio::sync::Semaphore;

const MAX_PAGE: u32 = 100;
const MAX_SELECTION: usize = MAX_PAGE as usize;
// Like native Roon, verify edits against a bounded ordered snapshot (including history).
const MAX_EDIT_QUEUE: u32 = 1000;
const DISPLAY_TAGS: &str = "tags:acdlJ";
const IDENTITY_TAGS: &str = "tags:u";

// Serialize our own edits, including across players sharing a Lyrion sync group.
// Lyrion has no conditional playlist write; external controllers can still race us.
static EDIT_PERMIT: Semaphore = Semaphore::const_new(1);
static REF_KEY: LazyLock<[u8; 32]> = LazyLock::new(rand::random);

type Fingerprint = [u8; 32];

#[derive(Debug, PartialEq, Eq)]
struct Stamp {
    tracks: u32,
    current: Option<u32>,
    timestamp: Option<u64>,
    sync_master: Option<String>,
}

impl Stamp {
    fn parse(status: &Value) -> Result<Self> {
        let tracks =
            index(status.get("playlist_tracks")).context("Lyrion did not report a queue length")?;
        let current = if tracks == 0 {
            None
        } else {
            let current = status.get("playlist_cur_index");
            match lms_i64(current) {
                Some(i) if (0..i64::from(tracks)).contains(&i) => Some(i as u32),
                _ => bail!("Lyrion reported an invalid current queue index"),
            }
        };
        let timestamp = decimal(&status["playlist_timestamp"]).map(f64::to_bits);
        ensure!(
            tracks == 0 || timestamp.is_some(),
            "Lyrion did not report a queue timestamp"
        );
        Ok(Self {
            tracks,
            current,
            timestamp,
            sync_master: status["sync_master"].as_str().map(ToOwned::to_owned),
        })
    }

    fn revision(&self, server: &str, player: &str) -> Fingerprint {
        let mut digest = Sha256::new();
        for key in [
            server,
            player,
            self.sync_master.as_deref().unwrap_or_default(),
        ] {
            digest.update((key.len() as u64).to_be_bytes());
            digest.update(key.as_bytes());
        }
        digest.update(self.tracks.to_be_bytes());
        digest.update(self.current.unwrap_or(u32::MAX).to_be_bytes());
        digest.update(self.timestamp.unwrap_or(u64::MAX).to_be_bytes());
        digest.finalize().into()
    }
}

fn decimal(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|n| n.is_finite() && *n >= 0.0)
}

fn index(value: Option<&Value>) -> Option<u32> {
    u32::try_from(lms_i64(value)?).ok()
}

// Only fixed-width inputs are hashed after the process-local key. Separate
// domains make the queue proof useless for deriving any of its item IDs.
fn proof(domain: u8, revision: &Fingerprint, slot: u32) -> Fingerprint {
    let mut digest = Sha256::new();
    digest.update(*REF_KEY);
    digest.update([domain]);
    digest.update(revision);
    digest.update(slot.to_be_bytes());
    digest.finalize().into()
}

fn item_id(revision: &Fingerprint, slot: u32) -> u64 {
    let digest = proof(1, revision, slot);
    let mut word = [0; 8];
    word.copy_from_slice(&digest[..8]);
    // Exact even in JavaScript, and never mistaken for a native playlist index.
    (u64::from_be_bytes(word) & ((1 << 52) - 1)) | (1 << 52)
}

fn rows(status: &Value, start: u32, len: u32) -> Result<&[Value]> {
    let rows = match status.get("playlist_loop") {
        Some(Value::Array(rows)) => rows.as_slice(),
        None | Some(Value::Null) if len == 0 => &[],
        _ => bail!("Lyrion did not return the queue rows"),
    };
    ensure!(
        rows.len() == len as usize
            && rows
                .iter()
                .zip(start..)
                .all(|(row, slot)| { index(row.get("playlist index")) == Some(slot) }),
        "Lyrion returned an incomplete or inconsistent queue window"
    );
    Ok(rows)
}

fn queue_row(row: &Value, revision: &Fingerprint, slot: u32) -> Value {
    let title = row["title"].as_str();
    let artist = row["artist"].as_str();
    let album = row["album"].as_str();
    let length = decimal(&row["duration"]);
    let image_key = row_image_key(row).filter(|id| {
        !id.is_empty()
            && id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
    });
    let display = match (title, artist) {
        (Some(title), Some(artist)) => Some(format!("{title} - {artist}")),
        (Some(title), None) => Some(title.to_owned()),
        _ => None,
    };
    json!({
        "queue_item_id": item_id(revision, slot),
        "one_line": {"line1": display},
        "two_line": {"line1": title, "line2": artist},
        "three_line": {"line1": title, "line2": artist, "line3": album},
        "length": length, "image_key": image_key,
        "title": title, "artist": artist, "album": album, "duration_seconds": length,
    })
}

fn identity(row: &Value) -> Result<Fingerprint> {
    // Lyrion can queue a stream without a library ID. Its URL is private to
    // Lyrion, never part of a token payload or result row.
    let mut digest = Sha256::new();
    if let Some(url) = row["url"].as_str().filter(|url| !url.is_empty()) {
        digest.update([0]);
        digest.update(url.as_bytes());
    } else if let Some(id) = lms_i64(row.get("id")).filter(|id| *id > 0) {
        digest.update([1]);
        digest.update(id.to_be_bytes());
    } else {
        bail!("Lyrion did not identify a queue item for write verification");
    }
    Ok(digest.finalize().into())
}

#[derive(Clone, Copy)]
enum Placement {
    Next,
    End,
    Before(u64),
    After(u64),
}

enum Edit {
    Jump(u64),
    Move(Vec<u64>, Placement),
    Remove(Vec<u64>),
    Clear,
}

fn text<'a>(params: &'a Value, key: &str) -> Result<&'a str> {
    params[key]
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .with_context(|| format!("expected {key}"))
}

fn request_id(value: &Value) -> Result<u64> {
    value
        .as_u64()
        .or_else(|| {
            let text = value.as_str()?;
            text.bytes()
                .all(|b| b.is_ascii_digit())
                .then(|| text.parse().ok())
                .flatten()
        })
        .context("expected a queue item ID from a recent read")
}

fn selection(params: &Value) -> Result<Vec<u64>> {
    let selected = params["queue_item_ids"]
        .as_array()
        .context("expected queue_item_ids")?;
    ensure!(
        (1..=MAX_SELECTION).contains(&selected.len()),
        "select 1 to {MAX_SELECTION} queue items"
    );
    selected.iter().map(request_id).collect()
}

fn only_fields(params: &Value, specific: &[&str], edit: bool) -> Result<()> {
    for (name, value) in params.as_object().context("expected queue parameters")? {
        ensure!(
            value.is_null()
                || name == "zone_id"
                || specific.contains(&name.as_str())
                || (edit && matches!(name.as_str(), "queue_ref" | "queue_revision")),
            "{name} is not used by this queue action"
        );
    }
    Ok(())
}

fn parse_edit(operation: &str, params: &Value) -> Result<Edit> {
    Ok(match operation {
        "queue_jump" => {
            only_fields(params, &["queue_item_id"], true)?;
            Edit::Jump(request_id(&params["queue_item_id"])?)
        }
        "queue_remove" => {
            only_fields(params, &["queue_item_ids"], true)?;
            Edit::Remove(selection(params)?)
        }
        "queue_reorder" => {
            let place = text(params, "placement")?;
            let fields: &[&str] = if matches!(place, "before" | "after") {
                &["queue_item_ids", "placement", "anchor_item_id"]
            } else {
                &["queue_item_ids", "placement"]
            };
            only_fields(params, fields, true)?;
            let placement = match place {
                "next" => Placement::Next,
                "end" => Placement::End,
                "before" => Placement::Before(request_id(&params["anchor_item_id"])?),
                "after" => Placement::After(request_id(&params["anchor_item_id"])?),
                _ => bail!("placement must be next, end, before, or after"),
            };
            Edit::Move(selection(params)?, placement)
        }
        "queue_clear" => {
            only_fields(params, &[], true)?;
            Edit::Clear
        }
        _ => bail!("unknown Lyrion queue operation"),
    })
}

struct Queue<'a> {
    rpc: &'a LmsRpc,
    player: &'a str,
    server: &'a str,
}

impl LmsAdapter {
    pub(super) async fn queue_content(&self, operation: &str, params: &Value) -> Result<Value> {
        let zone = text(params, "zone_id")?;
        let player = lms_player_id(zone, "zone_id")?;
        ensure!(
            !player.chars().any(|c| c.is_whitespace() || c.is_control()),
            "invalid Lyrion zone id"
        );
        let server = self.rpc.base_url().await?;
        let queue = Queue {
            rpc: &self.rpc,
            player: &player,
            server: &server,
        };
        if operation == "queue_read" {
            only_fields(params, &["offset", "limit"], false)?;
            let page_arg = |key: &str, default| match params.get(key) {
                None => Ok(default),
                Some(value) => value
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .with_context(|| format!("invalid {key}")),
            };
            let offset = page_arg("offset", 0)?;
            let limit = page_arg("limit", 50)?;
            ensure!(
                (1..=MAX_PAGE).contains(&limit),
                "queue limit must be 1 to {MAX_PAGE}"
            );
            return queue.page(zone, offset, limit).await;
        }
        let _permit = EDIT_PERMIT
            .try_acquire()
            .context("another Lyrion queue edit is in progress; refresh before editing")?;
        match operation {
            "queue_transfer" => queue.handoff(transfer::Action::Move, params).await,
            "queue_copy" => queue.handoff(transfer::Action::Copy, params).await,
            "queue_swap" => queue.handoff(transfer::Action::Swap, params).await,
            _ => {
                let edit = parse_edit(operation, params)?;
                let reference = text(params, "queue_ref")?;
                let revision = text(params, "queue_revision")?;
                queue.edit(edit, reference, revision).await
            }
        }
    }
}

impl Queue<'_> {
    async fn status(&self, start: u32, count: u32, tags: &str) -> Result<Value> {
        self.rpc
            .execute_at(
                self.server,
                Some(self.player),
                vec![json!("status"), json!(start), json!(count), json!(tags)],
            )
            .await
            .context("Lyrion queue status unavailable")
    }

    async fn same_server(&self) -> Result<()> {
        ensure!(
            self.rpc.base_url().await? == self.server,
            "Lyrion server changed; refresh the queue"
        );
        Ok(())
    }

    async fn page(&self, zone: &str, offset: u32, limit: u32) -> Result<Value> {
        let stamp = Stamp::parse(&self.status(0, 0, DISPLAY_TAGS).await?)?;
        let revision = stamp.revision(self.server, self.player);
        let current = stamp.current.unwrap_or(stamp.tracks);
        let count = stamp.tracks - current;
        let returned = count.saturating_sub(offset).min(limit);
        let mut items = Vec::with_capacity(returned as usize);
        if returned != 0 {
            let start = current + offset;
            let status = self.status(start, returned, DISPLAY_TAGS).await?;
            ensure!(
                Stamp::parse(&status)? == stamp,
                "Lyrion queue changed while reading; refresh the queue"
            );
            items.extend(
                rows(&status, start, returned)?
                    .iter()
                    .zip(start..)
                    .map(|(row, slot)| queue_row(row, &revision, slot)),
            );
        }
        self.same_server().await?;
        Ok(json!({
            "queue_ref": hex::encode(proof(0, &revision, 0)), "queue_revision": hex::encode(revision),
            "zone_id": zone, "offset": offset, "limit": limit, "count": count, "total": count,
            "returned": returned, "truncated": returned < count, "items": items,
        }))
    }

    fn check_guard(
        &self,
        stamp: &Stamp,
        reference: &str,
        requested_revision: &str,
    ) -> Result<Fingerprint> {
        let revision = stamp.revision(self.server, self.player);
        ensure!(
            hex::encode(revision) == requested_revision
                && hex::encode(proof(0, &revision, 0)) == reference,
            "stale or invalid Lyrion queue guard; read this zone's queue before editing"
        );
        Ok(revision)
    }

    async fn edit(&self, edit: Edit, reference: &str, requested_revision: &str) -> Result<Value> {
        let mut stamp = Stamp::parse(&self.status(0, 0, IDENTITY_TAGS).await?)?;
        let revision = self.check_guard(&stamp, reference, requested_revision)?;
        let current = stamp.current.context("Lyrion queue has no current item")?;
        ensure!(
            stamp.tracks <= MAX_EDIT_QUEUE,
            "Lyrion queue edits require at most {MAX_EDIT_QUEUE} tracks including history"
        );
        let ids = if matches!(edit, Edit::Clear) {
            HashMap::new()
        } else {
            (current..stamp.tracks)
                .map(|slot| (item_id(&revision, slot), slot))
                .collect::<HashMap<_, _>>()
        };
        ensure!(
            matches!(edit, Edit::Clear) || ids.len() == (stamp.tracks - current) as usize,
            "ambiguous Lyrion queue item IDs"
        );
        let slot = |id| {
            ids.get(&id)
                .copied()
                .context("item is not current or upcoming in this Lyrion queue")
        };
        let selected = |requested: Vec<u64>| -> Result<Vec<u32>> {
            let mut slots = requested
                .into_iter()
                .map(slot)
                .collect::<Result<Vec<_>>>()?;
            slots.sort_unstable();
            ensure!(slots[0] > current, "only upcoming items can be edited");
            ensure!(
                slots.windows(2).all(|pair| pair[0] != pair[1]),
                "duplicate queue item id"
            );
            Ok(slots)
        };

        // Resolve all user selections before the first write. Already-mapped
        // positions are local to this edit; later steps use only confirmed state.
        match edit {
            Edit::Jump(id) => {
                let to = slot(id)?;
                let expected = self.snapshot(&stamp).await?;
                self.write("index", to, None).await?;
                self.confirm(&stamp, &expected, to, false).await?;
                Ok(json!({"status":"confirmed"}))
            }
            Edit::Move(wanted, placement) => {
                let chosen = selected(wanted)?;
                let end = match placement {
                    Placement::Next => current + 1,
                    Placement::End => stamp.tracks,
                    Placement::Before(id) | Placement::After(id) => {
                        let at = slot(id)?;
                        ensure!(chosen.binary_search(&at).is_err(), "anchor is selected");
                        at + u32::from(matches!(placement, Placement::After(_)))
                    }
                };
                let mut anchor = (current..end)
                    .rev()
                    .find(|at| chosen.binary_search(at).is_err())
                    .context("cannot move ahead of the current item")?;
                let mut expected = self.snapshot(&stamp).await?;
                let mut order = (0..stamp.tracks).collect::<Vec<_>>();
                let mut moved = 0;
                for item in chosen {
                    let position = |id| {
                        order
                            .iter()
                            .position(|i| *i == id)
                            .context("queue position vanished")
                    };
                    let from = position(item)?;
                    let after = position(anchor)?;
                    let to = if from < after { after } else { after + 1 };
                    if from != to {
                        move_item(&mut order, from, to);
                        move_item(&mut expected, from, to);
                        let result = async {
                            self.write("move", from as u32, Some(to as u32)).await?;
                            self.confirm(&stamp, &expected, current, true).await
                        }
                        .await;
                        stamp = result.with_context(|| format!("Lyrion queue reorder stopped after {moved} confirmed moves; refresh before editing"))?;
                        moved += 1;
                    }
                    anchor = item;
                }
                Ok(json!({"status":"confirmed", "moved":moved}))
            }
            Edit::Remove(wanted) => {
                let positions = selected(wanted)?;
                let expected = self.snapshot(&stamp).await?;
                self.remove(&mut stamp, expected, current, positions.into_iter().rev())
                    .await
            }
            Edit::Clear => {
                let end = stamp.tracks;
                ensure!(current + 1 < end, "no upcoming items to clear");
                // `playlist clear` would also remove the current item and
                // history. The existing DJ clear action preserves both.
                let expected = self.snapshot(&stamp).await?;
                self.remove(&mut stamp, expected, current, (current + 1..end).rev())
                    .await
            }
        }
    }

    async fn snapshot(&self, stamp: &Stamp) -> Result<Vec<Fingerprint>> {
        let status = self.status(0, stamp.tracks, IDENTITY_TAGS).await?;
        ensure!(
            Stamp::parse(&status)? == *stamp,
            "Lyrion queue changed before editing; refresh the queue"
        );
        rows(&status, 0, stamp.tracks)?
            .iter()
            .map(identity)
            .collect()
    }

    async fn write(&self, verb: &str, index: u32, destination: Option<u32>) -> Result<()> {
        let mut params = vec![json!("playlist"), json!(verb), json!(index)];
        if let Some(to) = destination {
            params.push(json!(to));
        }
        self.rpc
            .execute_at(self.server, Some(self.player), params)
            .await
            .context("Lyrion did not acknowledge the queue command; refresh before retrying")?;
        Ok(())
    }

    async fn confirm(
        &self,
        before: &Stamp,
        expected: &[Fingerprint],
        current: u32,
        changed_order: bool,
    ) -> Result<Stamp> {
        let count = expected.len() as u32;
        let status = self.status(0, count, IDENTITY_TAGS).await.context(
            "queue command sent but readback unavailable; do not repeat before refreshing",
        )?;
        self.same_server().await?;
        let after = Stamp::parse(&status)?;
        ensure!(
            after.current == Some(current)
                && after.tracks == count
                && after.sync_master == before.sync_master
                && if changed_order {
                    after.timestamp != before.timestamp
                } else {
                    after.timestamp == before.timestamp && status["mode"] == "play"
                },
            "Lyrion did not confirm the requested queue change; refresh before editing"
        );
        for (row, wanted) in rows(&status, 0, count)?.iter().zip(expected) {
            ensure!(
                &identity(row)? == wanted,
                "Lyrion queue order differs from the requested change; refresh before editing"
            );
        }
        Ok(after)
    }

    async fn remove(
        &self,
        stamp: &mut Stamp,
        mut expected: Vec<Fingerprint>,
        current: u32,
        positions: impl Iterator<Item = u32>,
    ) -> Result<Value> {
        let mut removed = 0;
        for at in positions {
            expected.remove(at as usize);
            let result = async {
                self.write("delete", at, None).await?;
                self.confirm(stamp, &expected, current, true).await
            }
            .await;
            *stamp = result.with_context(|| format!("Lyrion queue removal stopped after {removed} confirmed deletions; refresh before editing"))?;
            removed += 1;
        }
        Ok(json!({"status":"confirmed", "removed":removed}))
    }
}

fn move_item<T>(rows: &mut [T], from: usize, to: usize) {
    if from < to {
        rows[from..=to].rotate_left(1);
    } else {
        rows[to..=from].rotate_right(1);
    }
}
