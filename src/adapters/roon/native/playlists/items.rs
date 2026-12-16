use super::*;
use std::collections::HashMap;

fn image_key(value: &Value) -> Option<&str> {
    let (key, _) = value
        .as_str()?
        .strip_prefix("broker:///image/")?
        .split_once('.')?;
    (!key.is_empty()
        && key.len() <= 256
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)))
    .then_some(key)
}

pub(super) fn images(g: &Graph, p: &Object) -> Vec<String> {
    let raw = p.field("Images");
    let decoded;
    let list = if let Some(oid) = p.reference("Images") {
        g.get(oid)
            .filter(|o| o.loaded)
            .and_then(|o| o.field("$items").as_array())
    } else if let Some(bytes) = raw.as_str() {
        decoded = focus::decode_list(g, bytes, 23, 1024).ok();
        decoded.as_ref()
    } else {
        raw.as_array()
    };
    let mut keys = Vec::new();
    for entry in list.into_iter().flatten() {
        let url = entry
            .get("$ref")
            .and_then(Value::as_u64)
            .and_then(|oid| g.get(oid))
            .map(|x| x.field("Url"))
            .or_else(|| entry.get("Url"));
        if let Some(key) = url.and_then(image_key) {
            if !keys.iter().any(|k| k == key) {
                keys.push(key.to_owned());
            }
            if keys.len() == 24 {
                break;
            }
        }
    }
    keys
}

fn count(page: &Value) -> Result<u32> {
    page["total"]
        .as_u64()
        .and_then(|v| v.try_into().ok())
        .context("unknown playlist length")
}

fn rows(page: &Value) -> Result<&[Value]> {
    page["items"]
        .as_array()
        .map(Vec::as_slice)
        .context("missing playlist items")
}

async fn query(
    s: &mut Session,
    ctx: &ContextIds,
    oid: u64,
    offset: u32,
    limit: u32,
) -> Result<Value> {
    check_limit(limit)?;
    ensure!(offset <= i32::MAX as u32 - limit, "invalid playlist offset");
    let p = by_oid(&s.graph, ctx.svc, oid).context("unlisted playlist")?;
    ensure!(visible(p, ctx.owner), "playlist owner changed");
    let criteria = s.inline(
        Schema::PlaylistItemQueryCriteria,
        &[("UiLanguage", Writer::new().string("en").finish())],
    )?;
    let result = s
        .page(
            oid,
            Method::PlaylistItems,
            &ctx.pid,
            criteria,
            offset,
            limit,
        )
        .await?;
    let total = count(&result)?;
    let items = rows(&result)?;
    ensure!(
        result["offset"] == offset
            && items.len() == total.saturating_sub(offset).min(limit) as usize,
        "incomplete playlist page"
    );
    for item in items {
        s.resolve(
            Handle::from_item(item).context("missing playlist item handle")?,
            &["PlaylistItem"],
        )?;
    }
    Ok(result)
}

pub(super) async fn page(
    s: &mut Session,
    ctx: &ContextIds,
    target: &Target,
    offset: u32,
    limit: u32,
) -> Result<Value> {
    let oid = ctx.get(s, target, None)?.oid;
    let mut result = query(s, ctx, oid, offset, limit).await?;
    ctx.get(s, target, None)?;
    let items = result["items"]
        .as_array_mut()
        .context("missing playlist items")?;
    for item in items {
        let info = presentation(s, item).await?;
        item["row"] = info;
    }
    ctx.get(s, target, None)?;
    Ok(result)
}

fn move_args(oid: u64, ids: &[u64], to: Option<(Placement, u64)>) -> Vec<u8> {
    let mut w = Writer::new();
    w.long(oid).refs(ids);
    if let Some((placement, anchor)) = to {
        w.flex(match placement {
            Placement::After => 2,
            Placement::Before => 3,
        })
        .long(anchor);
    }
    w.finish()
}

fn insertion_index(items: &[ItemAt], placement: Placement, relative: ItemAt) -> u32 {
    let before = items.partition_point(|i| i.offset < relative.offset);
    relative.offset - before as u32 + u32::from(placement == Placement::After)
}

async fn check_positions(
    s: &mut Session,
    ctx: &ContextIds,
    oid: u64,
    count_expected: u32,
    expected: &[ItemAt],
) -> Result<()> {
    // One query per distinct page. Do not use a title as identity: the same
    // track can occur twice, with a different PlaylistItem each time.
    let mut pending = expected;
    while let Some(first) = pending.first() {
        let base = first.offset / PAGE * PAGE;
        let on_page = pending.partition_point(|item| item.offset - base < PAGE);
        let page = query(s, ctx, oid, base, PAGE).await?;
        ensure!(count(&page)? == count_expected, "playlist length changed");
        for item in &pending[..on_page] {
            let actual = rows(&page)?
                .get((item.offset - base) as usize)
                .context("playlist position no longer exists")?;
            ensure!(
                Handle::from_item(actual) == Some(item.handle),
                "playlist item changed at position {}",
                item.offset
            );
        }
        pending = &pending[on_page..];
    }
    Ok(())
}

pub(super) async fn edit(
    s: &mut Session,
    ctx: &ContextIds,
    target: &Target,
    total: u32,
    items: &[ItemAt],
    to: Option<(Placement, ItemAt)>,
) -> Result<Value> {
    let oid = ctx.get(s, target, Some(Kind::Plain))?.oid;
    ensure!(
        !items.is_empty() && items.len() <= PAGE as usize && total <= i32::MAX as u32,
        "invalid playlist selection"
    );
    ensure!(
        items.windows(2).all(|w| w[0].offset < w[1].offset),
        "select items once in playlist order"
    );
    let mut positions = items.to_vec();
    if let Some((_, anchor)) = to {
        let at = positions.partition_point(|i| i.offset < anchor.offset);
        ensure!(
            positions.get(at).is_none_or(|i| i.offset != anchor.offset),
            "cannot move relative to selected item"
        );
        positions.insert(at, anchor);
    }
    let mut ids = HashSet::new();
    for item in &positions {
        ensure!(
            item.offset < total && ids.insert(s.resolve(item.handle, &["PlaylistItem"])?),
            "duplicate or out-of-range playlist item"
        );
    }
    check_positions(s, ctx, oid, total, &positions).await?;
    ctx.get(s, target, Some(Kind::Plain))?;
    let ids = items
        .iter()
        .map(|item| s.resolve(item.handle, &["PlaylistItem"]))
        .collect::<Result<Vec<_>>>()?;
    if let Some((placement, anchor)) = to {
        let start = insertion_index(items, placement, anchor);
        ensure!(
            !items
                .iter()
                .enumerate()
                .all(|(i, x)| x.offset == start + i as u32),
            "playlist items are already there"
        );
        let anchor_id = s.resolve(anchor.handle, &["PlaylistItem"])?;
        s.call(
            ctx.svc,
            Method::MoveItems,
            move_args(oid, &ids, Some((placement, anchor_id))),
        )
        .await?;
        s.settle(350).await?;
        let mut after: Vec<_> = items
            .iter()
            .enumerate()
            .map(|(i, x)| ItemAt {
                offset: start + i as u32,
                handle: x.handle,
            })
            .collect();
        if placement == Placement::Before {
            after.push(ItemAt {
                offset: start + items.len() as u32,
                ..anchor
            });
        } else {
            after.insert(
                0,
                ItemAt {
                    offset: start - 1,
                    ..anchor
                },
            );
        }
        check_positions(s, ctx, oid, total, &after)
            .await
            .context("move accepted but not observed; refresh before retrying")?;
    } else {
        s.send(ctx.svc, Method::RemoveItems, move_args(oid, &ids, None))
            .await?;
        s.settle(350).await?;
        let left = total - items.len() as u32;
        let mut last_page = None;
        for (i, item) in items.iter().enumerate() {
            let base = (item.offset - i as u32).min(left.saturating_sub(1)) / PAGE * PAGE;
            if last_page == Some(base) {
                continue;
            }
            let page = query(s, ctx, oid, base, PAGE)
                .await
                .context("removal submitted; could not read playlist back")?;
            ensure!(
                count(&page)? == left
                    && !rows(&page)?
                        .iter()
                        .filter_map(Handle::from_item)
                        .any(|h| ids.contains(&h.oid)),
                "removal submitted but not observed; refresh before retrying"
            );
            last_page = Some(base);
        }
    }
    confirmed(s, ctx, oid, &target.profile)
}

pub(super) async fn append(
    s: &mut Session,
    ctx: &ContextIds,
    target: &Target,
    handles: &[Handle],
    albums: bool,
) -> Result<Value> {
    ensure!(
        !handles.is_empty() && handles.len() <= PAGE as usize,
        "append 1..={PAGE} items at a time"
    );
    let p = ctx.get(s, target, Some(Kind::Plain))?;
    let oid = p.oid;
    let before = p
        .field("TrackCount")
        .as_u64()
        .or_else(|| p.field("ItemCount").as_u64())
        .and_then(|n| u32::try_from(n).ok())
        .context("playlist length unavailable")?;
    let allowed = if albums {
        ["AlbumLite", "Album"]
    } else {
        ["TrackLite", "Track"]
    };
    for h in handles {
        let id = s.resolve(*h, &allowed)?;
        ensure!(
            s.graph.get(id).is_some_and(|o| visible(o, ctx.owner)),
            "library item belongs to another profile"
        );
    }
    let tail = before.saturating_sub(1);
    let page = query(s, ctx, oid, tail, 1).await?;
    ensure!(count(&page)? == before, "playlist length changed");
    let previous = rows(&page)?.first().and_then(Handle::from_item);
    ctx.get(s, target, Some(Kind::Plain))?;
    let mut w = Writer::new();
    w.long(oid);
    let ids = handles
        .iter()
        .map(|h| {
            let id = s.resolve(*h, &allowed)?;
            let o = s.graph.get(id).context("missing library item")?;
            ensure!(
                visible(o, ctx.owner),
                "library item belongs to another profile"
            );
            if albums {
                o.field("AlbumId")
                    .as_u64()
                    .filter(|n| *n != 0)
                    .context("album missing library ID")
            } else {
                Ok(id)
            }
        })
        .collect::<Result<Vec<_>>>()?;
    let method = if albums {
        w.bytes(&s.album_links(&ids)?);
        Method::InsertAlbums
    } else {
        w.refs(&ids);
        Method::InsertTracks
    };
    // End, no relative PlaylistItem.
    s.call(ctx.svc, method, w.flex(1).long(0).finish()).await?;
    s.settle(350).await?;
    let after = query(s, ctx, oid, tail, 2)
        .await
        .context("append accepted; could not read playlist back")?;
    let now = count(&after)?;
    let end_preserved =
        previous.is_none() || rows(&after)?.first().and_then(Handle::from_item) == previous;
    ensure!(
        now > before && end_preserved,
        "append accepted but not observed at the end; refresh before retrying"
    );
    if albums {
        // Album expansion can be partial (unavailable tracks); count growth
        // alone cannot prove that every album was inserted.
        return Ok(
            json!({"status":"accepted","requested_albums":handles.len(),"before":before,"after":now}),
        );
    }
    ensure!(
        now - before == handles.len() as u32,
        "partial append; refresh before retrying"
    );
    let inserted = query(s, ctx, oid, before, now - before).await?;
    ensure!(
        count(&inserted)? == now
            && rows(&inserted)?
                .iter()
                .zip(ids)
                .all(|(row, id)| track_id(s, row).ok() == Some(id)),
        "appended tracks not confirmed in order; refresh before retrying"
    );
    confirmed(s, ctx, oid, &target.profile)
}

fn normalized(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn track_id(s: &Session, item: &Value) -> Result<u64> {
    let h = Handle::from_item(item).context("missing item handle")?;
    let id = s.resolve(h, &["PlaylistItem"])?;
    s.graph
        .get(id)
        .and_then(|p| p.reference("Track"))
        .context("missing playlist track")
}

fn member<'a>(g: &'a Graph, v: &'a Value, name: &str) -> &'a Value {
    if let Some(id) = v.get("$ref").and_then(Value::as_u64) {
        g.get(id)
            .filter(|x| x.loaded)
            .map_or(&Value::Null, |o| o.field(name))
    } else {
        v.get(name).unwrap_or(&Value::Null)
    }
}

async fn presentation(s: &mut Session, item: &Value) -> Result<Value> {
    let id = track_id(s, item)?;
    s.loaded(id).await?;
    ensure!(
        track_id(s, item)? == id,
        "playlist track changed while loading"
    );
    let track = s
        .graph
        .get(id)
        .filter(|t| matches!(t.kind.as_str(), "Track" | "TrackLite"))
        .context("unexpected playlist track")?;
    let title = track
        .field("Title")
        .as_str()
        .context("playlist track title missing")?;
    let album = track.field("Album");
    let by = member(&s.graph, album, "PerformedBy").as_str();
    let artist = track
        .field("PerformedBy")
        .as_str()
        .or(by)
        .map(super::super::plain_credit);
    let mut names = Vec::new();
    let mut seen = HashSet::new();
    let credits = track.field("Credits");
    if let Some(entries) = credits
        .as_array()
        .or_else(|| member(&s.graph, credits, "$items").as_array())
    {
        for entry in entries {
            if !matches!(
                member(&s.graph, entry, "Type").as_u64(),
                Some(1 | 2 | 3 | 5)
            ) {
                continue;
            }
            let who = member(&s.graph, entry, "Performer");
            if member(&s.graph, who, "IsVariousArtists") == true
                || member(&s.graph, who, "IsUnknownComposer") == true
            {
                continue;
            }
            if let Some(name) = member(&s.graph, who, "Name").as_str() {
                if seen.insert(normalized(name)) {
                    names.push(name);
                }
            }
        }
    }
    if let Some(by) = by {
        if member(&s.graph, album, "IsVariousArtists") != true
            && seen.contains(&normalized(by))
            && !names.contains(&by)
        {
            names.push(by);
        }
    }
    let subtitle = if names.is_empty() {
        artist.as_deref().unwrap_or("Various Artists").to_owned()
    } else {
        names.join(", ")
    };
    let image = member(&s.graph, album, "Image");
    Ok(
        json!({"track":s.handle(id),"title":title,"album":member(&s.graph,album,"Title"),"artist":artist,
        "subtitle":subtitle,"image":image_key(member(&s.graph,image,"Url"))}),
    )
}

fn align<'a>(titles: &[String], tracks: &'a [Value], whole: bool) -> Vec<Option<&'a str>> {
    let mut unique = HashMap::new();
    if whole {
        for t in tracks {
            if let Some(by) = t["artist"].as_str().filter(|x| !x.is_empty()) {
                let key = normalized(t["title"].as_str().unwrap_or_default());
                unique
                    .entry(key)
                    .and_modify(|artist| {
                        if *artist != Some(by) {
                            *artist = None
                        }
                    })
                    .or_insert(Some(by));
            }
        }
    }
    titles
        .iter()
        .enumerate()
        .map(|(i, title)| {
            let key = normalized(title);
            if key.is_empty() {
                return None;
            }
            tracks
                .get(i)
                .filter(|t| {
                    t["title"]
                        .as_str()
                        .is_some_and(|title| normalized(title) == key)
                })
                .and_then(|t| t["artist"].as_str())
                .filter(|by| !by.is_empty())
                .or_else(|| unique.get(&key).copied().flatten())
        })
        .collect()
}

pub(super) async fn artists(
    s: &mut Session,
    ctx: &ContextIds,
    target: &Target,
    titles: &[String],
    max_tracks: u32,
) -> Result<Value> {
    ensure!(
        (1..=10000).contains(&max_tracks)
            && titles.len() <= 10000
            && titles.iter().all(|x| x.len() <= 4096),
        "invalid artist sample size"
    );
    let oid = ctx.get(s, target, None)?.oid;
    let mut tracks = Vec::new();
    let mut total = None;
    let mut offset = 0;
    loop {
        let result = query(s, ctx, oid, offset, PAGE.min(max_tracks - offset)).await?;
        ctx.get(s, target, None)?;
        let n = count(&result)?;
        ensure!(
            *total.get_or_insert(n) == n,
            "playlist changed between pages"
        );
        for item in rows(&result)? {
            let row = presentation(s, item).await?;
            tracks.push(json!({"title":row["title"],"artist":row["artist"],"album":row["album"]}));
        }
        offset = tracks.len() as u32;
        if offset >= n.min(max_tracks) {
            ctx.get(s, target, None)?;
            let whole = offset == n;
            if titles.is_empty() {
                return Ok(json!({"total":n,"whole":whole,"tracks":tracks}));
            }
            return Ok(json!({"total":n,"whole":whole,"artists":align(titles,&tracks,whole)}));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn move_and_remove_use_item_refs_not_track_ids() {
        assert_eq!(
            move_args(12, &[130, 4], Some((Placement::After, 8))),
            [12, 4, 2, 0x81, 2, 4, 2, 8]
        );
        assert_eq!(
            move_args(12, &[4], Some((Placement::Before, 8))),
            [12, 2, 1, 4, 3, 8]
        );
        assert_eq!(move_args(12, &[130], None), [12, 3, 1, 0x81, 2]);
    }
    #[test]
    fn destination_accounts_for_removing_items_above_the_anchor() {
        let at = |offset| ItemAt {
            offset,
            handle: Handle {
                epoch: 1,
                oid: offset as u64 + 2,
            },
        };
        assert_eq!(
            insertion_index(&[at(2), at(101)], Placement::After, at(100)),
            100
        );
        assert_eq!(
            insertion_index(&[at(2), at(101)], Placement::Before, at(100)),
            99
        );
        assert_eq!(insertion_index(&[at(101)], Placement::Before, at(0)), 0);
    }
    #[test]
    fn partial_sample_does_not_imply_title_uniqueness() {
        let tracks = [
            json!({"title":"Africa","artist":"Toto"}),
            json!({"title":"Summertime","artist":"Ella"}),
            json!({"title":"Summertime","artist":"Miles"}),
        ];
        let titles = ["Summertime".into(), "Summertime".into(), "Africa!".into()];
        assert_eq!(
            align(&titles, &tracks, true),
            [None, Some("Ella"), Some("Toto")]
        );
        assert_eq!(align(&titles, &tracks, false), [None, Some("Ella"), None]);
    }
}
