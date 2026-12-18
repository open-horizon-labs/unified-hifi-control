use super::*;
use focus::Criteria;

#[derive(Clone, Debug, PartialEq)]
pub enum Folder {
    Root,
    Existing(Handle),
    /// Cores that send only PlaylistFolderId can still identify an existing
    /// destination by a current playlist in that folder.
    SameAs(Target),
}

#[derive(Clone, Debug, PartialEq)]
pub enum SmartChange {
    Replace { name: String, focus: Box<Focus> },
    Order(Order),
    Genres { genres: Filter<Handle>, mode: Match },
    Rename(String),
    Move(Folder),
}

pub(super) fn genres(s: &Session, offset: u32, limit: u32) -> Result<Value> {
    check_limit(limit)?;
    let mut list: Vec<_> = s
        .graph
        .of_type("GenreLite")
        .filter(|g| g.loaded && g.field("Name").is_string())
        .collect();
    list.sort_unstable_by_key(|g| (g.field("Name").as_str(), g.oid));
    let items:Vec<_>=list.iter().skip(offset as usize).take(limit as usize).map(|g|json!({"name":g.field("Name"),"handle":s.handle(g.oid),
        "parent":g.reference("Parent").and_then(|id|s.graph.get(id)).filter(|p|p.loaded && p.kind=="GenreLite").map(|p|s.handle(p.oid))})).collect();
    Ok(json!({"total":list.len(),"offset":offset,"items":items}))
}

fn folder_id(p: &Object) -> Result<Option<Vec<u8>>> {
    let raw = p.field("PlaylistFolderId");
    if raw.is_null() {
        return Ok(None);
    }
    let bytes = hex::decode(
        raw.as_str()
            .filter(|s| s.len() <= 64)
            .context("invalid playlist folder")?,
    )?;
    Ok(bytes.iter().any(|&b| b != 0).then_some(bytes))
}

pub(super) fn folders(s: &Session, ctx: &ContextIds) -> Result<Value> {
    let mut list = Vec::new();
    let mut seen = HashSet::new();
    for folder in s
        .graph
        .of_type("PlaylistFolder")
        .filter(|f| f.loaded && visible(f, ctx.owner))
    {
        if let Some(id) = folder_id(folder)? {
            if seen.insert(id) {
                list.push(json!({"handle":s.handle(folder.oid),"name":folder.field("Name"),"id":folder.field("PlaylistFolderId")}));
            }
        }
    }
    for p in catalogue(&s.graph, ctx.svc)?
        .into_iter()
        .filter(|p| visible(p, ctx.owner))
    {
        if let Some(id) = folder_id(p)? {
            if seen.insert(id) {
                list.push(json!({"id":p.field("PlaylistFolderId"),"example":s.handle(p.oid)}));
            }
        }
    }
    ensure!(list.len() <= 1024, "too many playlist folders");
    Ok(json!({"folders":list}))
}

fn destination(s: &Session, ctx: &ContextIds, folder: &Folder) -> Result<Option<Vec<u8>>> {
    let object = match folder {
        Folder::Root => return Ok(None),
        Folder::Existing(h) => {
            let oid = s.resolve(*h, &["PlaylistFolder"])?;
            let f = s.graph.get(oid).context("folder missing")?;
            ensure!(visible(f, ctx.owner), "wrong folder owner");
            f
        }
        Folder::SameAs(target) => ctx.get(s, target, None)?,
    };
    Ok(Some(
        folder_id(object)?.context("missing destination folder ID")?,
    ))
}

pub(super) fn detail(s: &Session, p: &Object) -> Value {
    let inspect =
        |track| focus::inspect(s, p, track).unwrap_or_else(|e| json!({"unreadable":e.to_string()}));
    match focus::read(s, p) {
        Ok(c) => json!({"focus":c.focus,"language":c.language,"album":inspect(false)}),
        Err(e) => {
            json!({"cannot_replace":e.to_string(),"album":inspect(false),"track":inspect(true)})
        }
    }
}

/// UpdatePlaylist names the playlist *only* by the leading reference. Including
/// PlaylistId in PlaylistParameters is known to cause InvalidArgument (§12.13).
struct Plan {
    name: String,
    criteria: Criteria,
    description: String,
    folder: Option<Vec<u8>>,
    moving: bool,
}
impl Plan {
    fn args(&self, s: &mut Session, owner: u64, oid: Option<u64>) -> Result<Vec<u8>> {
        let mut fields = vec![
            ("Profile", Writer::new().long(owner).finish()),
            ("Name", Writer::new().string(&self.name).finish()),
            ("AlbumCriteria", self.criteria.encode(s)?),
        ];
        if !self.description.is_empty() {
            fields.push((
                "Description",
                Writer::new().string(&self.description).finish(),
            ));
        }
        if let Some(id) = &self.folder {
            fields.push(("PlaylistFolderId", Writer::new().sooid(id).finish()));
        } else if self.moving {
            fields.push(("PlaylistFolderId", Writer::new().int(-1).finish()));
        }
        let params = s.inline(Schema::PlaylistParameters, &fields)?;
        Ok(match oid {
            Some(id) => Writer::new().long(id).bytes(&params).finish(),
            None => params,
        })
    }

    fn preview(&self) -> Value {
        json!({"status":"preview","name":self.name,"focus":self.criteria.focus,"folder_id":self.folder.as_deref().map(hex::encode),"description":self.description})
    }

    fn matches(&self, s: &Session, p: &Object, ctx: &ContextIds) -> Result<bool> {
        Ok(p.field("Type") == 15
            && p.field("Name") == self.name.as_str()
            && visible(p, ctx.owner)
            && description(p)? == self.description
            && folder_id(p)? == self.folder
            && focus::read(s, p)? == self.criteria)
    }

    async fn verify(
        &self,
        s: &mut Session,
        ctx: &ContextIds,
        profile: &str,
        oid: u64,
        original: Option<&str>,
    ) -> Result<Value> {
        // Observe the very same object, not another playlist the Core may have
        // created under that name. Never repeat the write after a missing push.
        for wait in [0, 100, 250, 500, 1000, 1500] {
            if wait > 0 {
                s.settle(wait).await?;
            }
            let Ok(all) = catalogue(&s.graph, ctx.svc) else {
                continue;
            };
            let mut named = all
                .into_iter()
                .filter(|p| p.field("Name") == self.name.as_str());
            let Some(p) = named.next() else {
                continue;
            };
            if named.next().is_some()
                || p.oid != oid
                || original.is_some_and(|id| p.field("PlaylistId") != id)
            {
                continue;
            }
            if self.matches(s, p, ctx).is_ok_and(|matches| matches) {
                return confirmed(s, ctx, oid, profile);
            }
        }
        bail!("smart playlist accepted but complete changes not observed; refresh before retrying")
    }
}

fn description(p: &Object) -> Result<&str> {
    if p.field("Description").is_null() {
        return Ok("");
    }
    p.field("Description")
        .as_str()
        .filter(|x| x.len() <= 16384)
        .context("invalid playlist description")
}

pub(super) async fn create(
    s: &mut Session,
    ctx: &ContextIds,
    profile: &str,
    name: &str,
    focus: &Focus,
    action: &Action,
) -> Result<Value> {
    let mut criteria = Criteria {
        focus: focus.clone(),
        language: "en".into(),
        kept: vec![],
    };
    criteria.focus.validate(s)?;
    let plan = Plan {
        name: name.into(),
        criteria,
        description: String::new(),
        folder: None,
        moving: false,
    };
    if matches!(
        action,
        Action::ImportSmart { .. } | Action::PreviewSmart { .. }
    ) {
        let mut named = catalogue(&s.graph, ctx.svc)?
            .into_iter()
            .filter(|p| p.field("Name") == name);
        if let Some(p) = named.next() {
            ensure!(named.next().is_none(), "ambiguous playlist name");
            writable(&s.graph, p, ctx.owner, Kind::Smart)?;
            ensure!(
                plan.matches(s, p, ctx)?,
                "playlist already exists with different criteria"
            );
            return Ok(json!({"status":"existing","playlist":summary(s,p,profile)?}));
        }
    }
    check_name(s, ctx.svc, name, None)?;
    if !action.is_write() {
        return Ok(plan.preview());
    }
    let args = plan.args(s, ctx.owner, None)?;
    let oid = s
        .object_call(ctx.svc, Method::CreateSmartPlaylist, args)
        .await?;
    plan.verify(s, ctx, profile, oid, None).await
}

pub(super) async fn update(
    s: &mut Session,
    ctx: &ContextIds,
    target: &Target,
    change: &SmartChange,
    write: bool,
) -> Result<Value> {
    let p = ctx.get(s, target, Some(Kind::Smart))?;
    let oid = p.oid;
    let id = playlist_id(p)?.to_owned();
    let mut plan = Plan {
        name: p
            .field("Name")
            .as_str()
            .context("unnamed playlist")?
            .to_owned(),
        criteria: focus::read(s, p)?,
        description: description(p)?.into(),
        folder: folder_id(p)?,
        moving: false,
    };
    let old_order = plan.criteria.focus.order;
    match change {
        SmartChange::Replace { name, focus } => {
            plan.name.clone_from(name);
            plan.criteria.focus.clone_from(focus);
            let order = &mut plan.criteria.focus.order;
            // A view may display Default as ascending or regenerate a random
            // seed. Order is the explicit operation for changing those.
            if order.sort == old_order.sort
                && (order.direction == old_order.direction
                    || (old_order.direction == Direction::Default
                        && order.direction == Direction::Ascending))
            {
                *order = old_order;
            }
        }
        SmartChange::Order(order) => plan.criteria.focus.order = *order,
        SmartChange::Genres { genres, mode } => {
            plan.criteria.focus.genres.clone_from(genres);
            plan.criteria.focus.genres_mode = *mode;
        }
        SmartChange::Rename(name) => plan.name.clone_from(name),
        SmartChange::Move(folder) => {
            plan.folder = destination(s, ctx, folder)?;
            plan.moving = true;
        }
    }
    check_name(s, ctx.svc, &plan.name, Some(oid))?;
    plan.criteria.focus.validate(s)?;
    ensure!(
        !plan.matches(s, p, ctx)?,
        "no smart playlist change requested"
    );
    if !write {
        return Ok(plan.preview());
    }
    let args = plan.args(s, ctx.owner, Some(oid))?;
    s.call(ctx.svc, Method::UpdateSmartPlaylist, args).await?;
    plan.verify(s, ctx, &target.profile, oid, Some(&id)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn null_and_zero_folder_mean_root_but_bad_data_is_not_root() {
        let mut p = Object {
            oid: 3,
            type_id: 1,
            kind: "Playlist".into(),
            loaded: true,
            fields: Default::default(),
        };
        assert_eq!(folder_id(&p).unwrap(), None);
        for (value, expected) in [("0000", None), ("0002", Some(vec![0, 2]))] {
            p.fields.insert("PlaylistFolderId".into(), json!(value));
            assert_eq!(folder_id(&p).unwrap(), expected);
        }
        p.fields.insert("PlaylistFolderId".into(), json!("0x"));
        assert!(folder_id(&p).is_err());
    }
}
