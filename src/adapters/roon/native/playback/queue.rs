//! Queue::GetItems is unpaged and includes history. TransportItemId is the
//! consumer's queue_item_id (and PlayFromHere's argument); MoveItems and
//! RemoveItems instead take object references from the current GetItems reply.
use super::*;
use sha2::{Digest, Sha256};

const MAX_SELECTION: usize = 100;

#[derive(Clone, Debug, PartialEq)]
pub struct QueueGuard {
    pub queue: Handle,
    pub revision: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    Next,
    End,
    Before(u64),
    After(u64),
}

#[derive(Clone, Debug, PartialEq)]
pub enum QueueEdit {
    Jump {
        item_id: u64,
    },
    Move {
        item_ids: Vec<u64>,
        placement: Placement,
    },
    Remove {
        item_ids: Vec<u64>,
    },
    /// Remove all upcoming items; never remove the playing item or history.
    ClearUpcoming,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Item {
    oid: u64,
    id: u64,
}

pub(super) struct Snapshot {
    queue: u64,
    current: Option<usize>,
    rows: Vec<Item>,
}

fn target(s: &Session, id: &str) -> Result<(u64, usize)> {
    let z = zone(s, id)?;
    let oid = z
        .reference("Queue")
        .context("zone has no queue reference")?;
    let q = object(&s.graph, oid, "Queue")?;
    ensure!(
        q.reference("Zone") == Some(z.oid),
        "queue belongs to a different zone"
    );
    let count = usize::try_from(q.field("Count").as_u64().context("queue length unknown")?)?;
    Ok((oid, count))
}

fn position(z: &Object, q: &Object, rows: &[Item]) -> Result<Option<usize>> {
    // Never subtract TrackCountRemaining from Count: an item can be a work
    // containing several tracks. Disagreeing pointers are a moving snapshot.
    let index = q
        .field("CurrentItemIndex")
        .as_u64()
        .map(usize::try_from)
        .transpose()?;
    if let Some(oid) = z.reference("NowPlaying") {
        let at = rows
            .iter()
            .position(|item| item.oid == oid)
            .context("now playing is outside the queue")?;
        ensure!(index.is_none_or(|i| i == at), "queue position changed");
        return Ok(Some(at));
    }
    ensure!(
        index.is_none_or(|i| i <= rows.len()),
        "invalid queue position"
    );
    Ok(index.filter(|i| *i < rows.len()))
}

impl Snapshot {
    #[cfg(feature = "standalone")]
    fn past(&self) -> impl Iterator<Item = &Item> {
        self.rows[..self.current.unwrap_or(0)].iter().rev()
    }

    fn check(&self, s: &Session, id: &str) -> Result<()> {
        let (oid, count) = target(s, id)?;
        ensure!(
            self.queue == oid && count == self.rows.len(),
            "queue changed while reading"
        );
        let q = object(&s.graph, oid, "Queue")?;
        ensure!(
            self.current == position(zone(s, id)?, q, &self.rows)?,
            "current item changed"
        );
        Ok(())
    }

    fn revision(&self) -> String {
        let mut digest = Sha256::new();
        digest.update(self.queue.to_be_bytes());
        digest.update((self.current.unwrap_or(self.rows.len()) as u64).to_be_bytes());
        for item in &self.rows {
            digest.update(item.oid.to_be_bytes());
            digest.update(item.id.to_be_bytes());
        }
        hex::encode(digest.finalize())
    }

    fn selected(&self, ids: &[u64]) -> Result<Vec<Item>> {
        ensure!(
            (1..=MAX_SELECTION).contains(&ids.len()),
            "select 1 to {MAX_SELECTION} queue items"
        );
        let mut wanted: HashSet<_> = ids.iter().copied().collect();
        ensure!(wanted.len() == ids.len(), "duplicate queue item id");
        let at = self.current.context("queue has no current item")?;
        let chosen = self.rows[at + 1..]
            .iter()
            .copied()
            .filter(|item| wanted.remove(&item.id))
            .collect();
        ensure!(wanted.is_empty(), "a selected item is not upcoming");
        Ok(chosen)
    }

    // Even Before is expressed as a chain of After operations, anchored at
    // the preceding unselected row. This preserves queue order, not tap order.
    fn anchor(&self, chosen: &[Item], placement: Placement) -> Result<Item> {
        let at = self.current.context("queue has no current item")?;
        let rows = &self.rows[at..];
        let end = match placement {
            Placement::Next => 1,
            Placement::End => rows.len(),
            Placement::Before(id) | Placement::After(id) => {
                let index = rows
                    .iter()
                    .position(|item| item.id == id)
                    .context("anchor is not in this queue")?;
                ensure!(!chosen.contains(&rows[index]), "anchor is selected");
                index + usize::from(matches!(placement, Placement::After(_)))
            }
        };
        rows[..end]
            .iter()
            .rev()
            .copied()
            .find(|i| !chosen.contains(i))
            .context("cannot move ahead of the current item")
    }

    fn place_after(&mut self, item: Item, anchor: Item) -> Result<bool> {
        let from = self
            .rows
            .iter()
            .position(|i| *i == item)
            .context("item vanished")?;
        let after = self
            .rows
            .iter()
            .position(|i| *i == anchor)
            .context("anchor vanished")?;
        if from == after + 1 {
            return Ok(false);
        }
        self.rows.remove(from);
        self.rows
            .insert(if from < after { after } else { after + 1 }, item);
        Ok(true)
    }
}

/// Whole TransportItem pushes omit zero-valued integers. A loaded item with
/// tracks and a declared long ID is distinct from a stub or a schema change.
pub(super) fn item_id(g: &Graph, item: &Object) -> Result<u64> {
    match item.fields.get("TransportItemId") {
        Some(id) => id.as_u64().context("invalid TransportItemId"),
        None if !item.field("Tracks").is_null()
            && g.types.get(&item.type_id).is_some_and(|schema| {
                schema.members.iter().any(|(name, codec)| {
                    *codec == 1 && name.rsplit("::").next() == Some("TransportItemId")
                })
            }) =>
        {
            Ok(0)
        }
        None => bail!("missing TransportItemId"),
    }
}

async fn snapshot(s: &mut Session, id: &str) -> Result<Snapshot> {
    let (queue, _) = target(s, id)?;
    let values = s.list_call(queue, Method::QueueItems, Vec::new()).await?;
    // Allocate from the decoded list, bounded by the frame and graph budgets,
    // never from the advertised Count (which includes the entire history).
    let mut rows = Vec::with_capacity(values.len());
    let mut ids = HashSet::with_capacity(values.len());
    for value in values {
        let oid = reference(&value)?;
        s.loaded(oid).await?;
        let o = object(&s.graph, oid, "TransportItem")?;
        let item_id = item_id(&s.graph, o)?;
        ensure!(ids.insert(item_id), "ambiguous queue item id");
        rows.push(Item { oid, id: item_id });
    }
    let (active, count) = target(s, id)?;
    ensure!(
        active == queue && count == rows.len(),
        "queue replaced or incomplete"
    );
    let current = position(zone(s, id)?, object(&s.graph, queue, "Queue")?, &rows)?;
    Ok(Snapshot {
        queue,
        current,
        rows,
    })
}

#[cfg(feature = "standalone")]
pub(super) async fn past(s: &mut Session, id: &str) -> Result<Value> {
    let state = snapshot(s, id).await?;
    let mut rows = Vec::new();
    // As for a normal queue read, referenced metadata can trail GetItems.
    // Give those pushes one shared wait; an unavailable row isn't a reason
    // to discard its neighbours or wait another timeout for each one.
    let mut waited = false;
    for item in state.past() {
        let project = |g: &Graph| {
            let item = object(g, item.oid, "TransportItem").ok()?;
            status::past_item(g, &item.fields).ok()
        };
        if let Some(row) = project(&s.graph) {
            rows.push(row);
        } else if !waited {
            waited = true;
            match s.wait_for(3000, project).await {
                Ok(row) => rows.push(row),
                Err(error) if s.broken => return Err(error),
                Err(_) => continue,
            }
        }
    }
    state.check(s, id)?;
    Ok(Value::Array(rows))
}

pub(super) async fn read(s: &mut Session, id: &str, offset: u32, limit: u32) -> Result<Value> {
    ensure!(
        (1..=MAX_SELECTION as u32).contains(&limit),
        "queue limit must be 1 to {MAX_SELECTION}"
    );
    let state = snapshot(s, id).await?;
    let tail = &state.rows[state.current.unwrap_or(state.rows.len())..];
    let mut rows = Vec::new();
    for item in tail.iter().skip(offset as usize).take(limit as usize) {
        // Track, work, cover and performer pushes can trail GetItems.
        let row = s
            .wait_for(3000, |g| status::queue_row(g, item.oid).ok())
            .await
            .context("queue metadata incomplete")?;
        rows.push(row);
    }
    state.check(s, id)?;
    Ok(
        json!({"guard":{"queue":s.handle(state.queue),"revision":state.revision()},
        "offset":offset,"count":tail.len(),"items":rows}),
    )
}

fn move_args(item: Item, anchor: Item) -> Vec<u8> {
    Writer::new()
        .refs(&[item.oid])
        .flex(2)
        .long(anchor.oid)
        .finish()
}

async fn confirm_order(s: &mut Session, id: &str, wanted: &Snapshot) -> Result<()> {
    s.settle(150).await?;
    let actual = snapshot(s, id)
        .await
        .context("queue write sent; readback unavailable, do not repeat")?;
    ensure!(
        actual.queue == wanted.queue
            && actual.rows == wanted.rows
            && actual.current == wanted.current,
        "queue write sent but order or position differs; refresh before further changes"
    );
    Ok(())
}

pub(super) async fn edit(
    s: &mut Session,
    id: &str,
    guard: &QueueGuard,
    edit: &QueueEdit,
) -> Result<Value> {
    let oid = s.resolve(guard.queue, &["Queue"])?;
    ensure!(
        target(s, id)?.0 == oid,
        "queue no longer belongs to this zone"
    );
    let mut state = snapshot(s, id).await?;
    ensure!(
        state.queue == oid && state.revision() == guard.revision,
        "stale queue; refresh before editing"
    );
    let at = state.current.context("queue has no current item")?;
    match edit {
        QueueEdit::Jump { item_id } => {
            let target = state.rows[at..]
                .iter()
                .find(|i| i.id == *item_id)
                .context("jump target not current or upcoming")?;
            s.send(
                oid,
                Method::QueuePlayFromHere,
                Writer::new().long(*item_id).finish(),
            )
            .await?;
            let result = observe(s, false, |s| {
                zone(s, id).is_ok_and(|z| {
                    z.reference("Queue") == Some(oid)
                        && z.reference("NowPlaying") == Some(target.oid)
                })
            })
            .await?;
            ensure!(result["status"] == "confirmed", "queue jump not observed");
            Ok(result)
        }
        QueueEdit::Move {
            item_ids,
            placement,
        } => {
            let chosen = state.selected(item_ids)?;
            let mut anchor = state.anchor(&chosen, *placement)?;
            let mut moved = 0;
            for item in chosen {
                if state.place_after(item, anchor)? {
                    s.call(oid, Method::QueueMoveItems, move_args(item, anchor))
                        .await
                        .with_context(|| {
                            format!("queue move failed after {moved} confirmed moves")
                        })?;
                    // An answered move can have been ignored or concurrent with
                    // a different app's edit. Don't chain onto an unproven anchor.
                    confirm_order(s, id, &state).await?;
                    moved += 1;
                }
                anchor = item;
            }
            Ok(json!({"status":"confirmed","moved":moved}))
        }
        QueueEdit::Remove { .. } | QueueEdit::ClearUpcoming => {
            let selected = match edit {
                QueueEdit::Remove { item_ids } => state.selected(item_ids)?,
                _ => state.rows[at + 1..].to_vec(),
            };
            ensure!(!selected.is_empty(), "no upcoming items to clear");
            // RemoveItems has no callback. Rouen uses one reference per call.
            // Send only those exact objects, then re-read once for the batch.
            for (n, item) in selected.iter().enumerate() {
                s.send(
                    oid,
                    Method::QueueRemoveItems,
                    Writer::new().refs(&[item.oid]).finish(),
                )
                .await
                .with_context(|| format!("queue removal failed after {n} submissions"))?;
            }
            let removed: HashSet<_> = selected.iter().map(|i| i.oid).collect();
            state.rows.retain(|i| !removed.contains(&i.oid));
            confirm_order(s, id, &state).await?;
            Ok(json!({"status":"confirmed","removed":selected.len()}))
        }
    }
}

/// A queue with no current item cannot establish a placement baseline.
pub(super) async fn mark(s: &mut Session, id: &str) -> Result<Option<Snapshot>> {
    let z = zone(s, id)?;
    let Some(oid) = z.reference("Queue") else {
        return Ok(None);
    };
    let q = object(&s.graph, oid, "Queue")?;
    ensure!(
        q.reference("Zone") == Some(z.oid),
        "queue belongs to a different zone"
    );
    if q.field("Count").as_u64().is_none_or(|n| n == 0) {
        return Ok(None);
    }
    let state = snapshot(s, id).await?;
    Ok(state.current.is_some().then_some(state))
}

fn inserted(before: &Snapshot, after: &Snapshot, next: bool) -> bool {
    let Some(at) = before.current else {
        return false;
    };
    if before.queue != after.queue
        || after.current != Some(at)
        || before.rows.len() >= after.rows.len()
    {
        return false;
    }
    let start = if next { at + 1 } else { before.rows.len() };
    after.rows.starts_with(&before.rows[..start]) && after.rows.ends_with(&before.rows[start..])
}

pub(super) async fn placement(
    s: &mut Session,
    id: &str,
    before: &Snapshot,
    next: bool,
) -> Result<bool> {
    s.settle(350).await?;
    if !matches!(target(s, id), Ok((oid, _)) if oid == before.queue) {
        return Ok(false);
    }
    let after = snapshot(s, id)
        .await
        .context("play accepted; cannot verify placement, do not repeat")?;
    if inserted(before, &after, next) {
        return Ok(true);
    }
    ensure!(
        flag(zone(s, id)?, "AutoSwim") || !inserted(before, &after, !next),
        "play accepted but items appeared in the wrong place; refresh the queue, do not repeat"
    );
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(ids: &[u64]) -> Snapshot {
        Snapshot {
            queue: 60,
            current: Some(1),
            rows: ids.iter().map(|&id| Item { oid: id + 200, id }).collect(),
        }
    }

    #[cfg(feature = "standalone")]
    #[test]
    fn past_queue_excludes_current_and_future_and_requires_a_known_position() {
        let mut q = state(&[2, 3, 4, 5]);
        q.current = Some(2);
        assert_eq!(q.past().map(|item| item.id).collect::<Vec<_>>(), [3, 2]);
        q.current = Some(0);
        assert!(q.past().next().is_none());
        q.current = None;
        assert!(q.past().next().is_none());
    }

    #[test]
    fn stale_order_current_and_object_replacement_change_revision() {
        let mut q = state(&[2, 3, 4, 5]);
        let rev = q.revision();
        assert_ne!(state(&[2, 3, 5, 4]).revision(), rev);
        q.current = Some(2);
        assert_ne!(q.revision(), rev);
        q.current = Some(1);
        q.rows[2].oid += 100;
        assert_ne!(q.revision(), rev);
    }

    #[test]
    fn refuse_partial_duplicate_historical_and_self_anchored_edits() {
        let q = state(&[2, 3, 4, 5]);
        for ids in [&[4, 9], &[4, 4], &[2, 5], &[3, 5]] {
            assert!(q.selected(ids).is_err());
        }
        let pick = q.selected(&[4]).unwrap();
        assert!(q.anchor(&pick, Placement::Before(3)).is_err());
        assert!(q.anchor(&pick, Placement::After(4)).is_err());
    }

    #[test]
    fn next_preserves_queue_order_and_uses_object_refs_not_item_ids() {
        let mut q = state(&[2, 3, 4, 5, 6, 7, 8]);
        let chosen = q.selected(&[8, 6]).unwrap();
        let mut anchor = q.anchor(&chosen, Placement::Next).unwrap();
        assert_eq!(
            move_args(chosen[0], anchor),
            [3, 1, 0x81, 0x4e, 2, 0x81, 0x4b]
        );
        for item in chosen {
            assert!(q.place_after(item, anchor).unwrap());
            anchor = item;
        }
        assert_eq!(q.rows, state(&[2, 3, 6, 8, 4, 5, 7]).rows);
    }

    #[test]
    fn distinguish_next_from_append_and_concurrent_edits() {
        let before = state(&[2, 3, 4, 5]);
        let next = state(&[2, 3, 6, 7, 4, 5]);
        let end = state(&[2, 3, 4, 5, 6, 7]);
        assert!(inserted(&before, &next, true));
        assert!(!inserted(&before, &next, false));
        assert!(inserted(&before, &end, false));
        assert!(!inserted(&before, &end, true));
        assert!(!inserted(&before, &state(&[2, 3, 6, 5, 4]), true));
    }
}
