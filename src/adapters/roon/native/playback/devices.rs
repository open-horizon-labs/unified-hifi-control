//! Endpoint, SourceControl and Transport operations (Rouen devices.js).
use super::*;

#[derive(Clone, Debug, PartialEq)]
pub struct Output {
    /// Expected zone, not just a hint: grouping can change this asynchronously.
    pub zone_id: String,
    pub output_id: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum OutputCommand {
    /// Endpoint units, not a normalized percentage.
    Volume(f64),
    VolumeBy(f64),
    Mute(bool),
    Standby {
        control_key: Option<String>,
    },
    ToggleStandby {
        control_key: String,
    },
    ConvenienceSwitch {
        control_key: Option<String>,
    },
}

fn endpoint<'a>(s: &'a Session, id: &str) -> Result<&'a Object> {
    ensure!(!id.is_empty(), "empty output id");
    let mut matches = listed(s, "Endpoints", "Endpoint")?
        .into_iter()
        .filter(|ep| {
            ep.field("EndpointId")
                .as_str()
                .is_some_and(|v| v.eq_ignore_ascii_case(id))
        });
    let ep = matches.next().context("output no longer listed")?;
    ensure!(matches.next().is_none(), "ambiguous output id");
    Ok(ep)
}

impl Output {
    pub(super) fn get<'a>(&self, s: &'a Session) -> Result<&'a Object> {
        let z = zone(s, &self.zone_id)?;
        let ep = endpoint(s, &self.output_id)?;
        ensure!(
            ep.reference("Zone") == Some(z.oid),
            "output has changed zones"
        );
        if !z.field("Endpoints").is_null() {
            ensure!(
                members(&s.graph, z.field("Endpoints"), "Endpoint")?
                    .iter()
                    .any(|o| o.oid == ep.oid),
                "output not in zone"
            );
        }
        Ok(ep)
    }
}

fn keyed<'a>(g: &'a Graph, ep: &Object, key: &str) -> Result<&'a Object> {
    ensure!(!key.is_empty(), "empty source control key");
    let mut matches = members(g, ep.field("SourceControls"), "SourceControl")?
        .into_iter()
        .filter(|sc| sc.field("ControlKey").as_str() == Some(key));
    let sc = matches
        .next()
        .context("source control is not on this output")?;
    ensure!(matches.next().is_none(), "ambiguous source control");
    ensure!(
        sc.field("Endpoint").is_null() || sc.reference("Endpoint") == Some(ep.oid),
        "source control belongs to another output"
    );
    Ok(sc)
}

fn status(sc: &Object) -> Option<&str> {
    sc.field("Status").as_str().filter(|v| !v.trim().is_empty())
}

fn standby(sc: &Object) -> bool {
    status(sc).is_some_and(|s| s.eq_ignore_ascii_case("standby"))
}

fn can_mute(ep: &Object) -> bool {
    matches!(number(ep, "VolumeControlType"), 1..=3 | 5)
}

fn volume_target(ep: &Object, value: f64, relative: bool) -> Result<(f64, f64)> {
    ensure!(
        matches!(number(ep, "VolumeControlType"), 1..=3),
        "output has no observable numeric volume"
    );
    // Whole Endpoint pushes elide zeros. A range with both ends missing is
    // not a range; never substitute a nominal 0..100 for a native dB value.
    let read = |name| ep.field(name).as_f64().unwrap_or_default();
    let now = read("VolumeDouble");
    let mut lo = read("MinVolumeDouble");
    let mut hi = read("MaxVolumeDouble");
    ensure!(
        lo < hi && (lo..=hi).contains(&now),
        "unavailable or inconsistent output volume range"
    );
    if flag(ep, "SupportsVolumeLimits") {
        lo = lo.max(read("VolumeHardLimitMin"));
        hi = hi
            .min(read("VolumeHardLimitMax"))
            .min(read("VolumeSoftLimit"));
    }
    let target = if relative { now + value } else { value };
    ensure!(
        target.is_finite() && (lo..=hi).contains(&target),
        "volume outside output limits"
    );
    let step = read("VolumeStepDouble");
    Ok((target, step.max(0.0) / 2.0))
}

pub(super) async fn control(
    s: &mut Session,
    output: &Output,
    command: &OutputCommand,
) -> Result<Value> {
    let ep = output.get(s)?;
    let ep_oid = ep.oid;
    let mut target = ep_oid;
    let mut args = Writer::new();
    let mut old_status = None;
    let mut level = None;
    let mut standby_controls = Vec::new();
    let (method, answered) = match command {
        OutputCommand::Volume(value) | OutputCommand::VolumeBy(value) => {
            ensure!(flag(ep, "IsAvailable"), "output is unavailable");
            let relative = matches!(command, OutputCommand::VolumeBy(_));
            level = Some(volume_target(ep, *value, relative)?);
            args.double(*value);
            (
                if relative {
                    Method::EndpointVolumeBy
                } else {
                    Method::EndpointVolume
                },
                true,
            )
        }
        OutputCommand::Mute(on) => {
            ensure!(flag(ep, "IsAvailable") && can_mute(ep), "mute unavailable");
            args.bool(*on);
            (Method::EndpointMute, false)
        }
        OutputCommand::Standby {
            control_key: Some(key),
        } => {
            let sc = keyed(&s.graph, ep, key)?;
            ensure!(flag(sc, "SupportsStandby"), "source has no standby");
            target = sc.oid;
            (Method::ControlStandby, false)
        }
        OutputCommand::Standby { control_key: None } => {
            standby_controls = members(&s.graph, ep.field("SourceControls"), "SourceControl")?
                .into_iter()
                .filter(|sc| flag(sc, "SupportsStandby"))
                .map(|sc| sc.oid)
                .collect();
            ensure!(!standby_controls.is_empty(), "no source supports standby");
            (Method::EndpointStandby, false)
        }
        OutputCommand::ToggleStandby { control_key } => {
            let sc = keyed(&s.graph, ep, control_key)?;
            ensure!(flag(sc, "SupportsStandby"), "source has no standby");
            old_status = Some(status(sc).context("unknown standby state")?.to_owned());
            target = sc.oid;
            (Method::ControlToggle, false)
        }
        OutputCommand::ConvenienceSwitch {
            control_key: Some(key),
        } => {
            target = keyed(&s.graph, ep, key)?.oid;
            (Method::ControlSwitch, true)
        }
        OutputCommand::ConvenienceSwitch { control_key: None } => (Method::EndpointSwitch, true),
    };
    if answered {
        s.call(target, method, args.finish()).await?;
    } else {
        s.send(target, method, args.finish()).await?;
    }
    observe(s, answered, |s| {
        let Ok(ep) = output.get(s) else {
            return false;
        };
        if ep.oid != ep_oid {
            return false;
        }
        let source = |key: &str| keyed(&s.graph, ep, key).ok().filter(|sc| sc.oid == target);
        let selected = |sc: &Object| status(sc).is_some_and(|v| v.eq_ignore_ascii_case("selected"));
        match command {
            OutputCommand::Volume(_) | OutputCommand::VolumeBy(_) => {
                level.is_some_and(|(value, tolerance)| {
                    matches!(number(ep, "VolumeControlType"), 1..=3)
                        && (ep.field("VolumeDouble").as_f64().unwrap_or_default() - value).abs()
                            <= tolerance
                })
            }
            OutputCommand::Mute(on) => can_mute(ep) && flag(ep, "IsMuted") == *on,
            OutputCommand::Standby {
                control_key: Some(key),
            } => source(key).is_some_and(standby),
            OutputCommand::Standby { control_key: None } => {
                flag(ep, "IsStandby")
                    || members(&s.graph, ep.field("SourceControls"), "SourceControl").is_ok_and(
                        |controls| {
                            standby_controls
                                .iter()
                                .all(|oid| controls.iter().any(|sc| sc.oid == *oid && standby(sc)))
                        },
                    )
            }
            OutputCommand::ToggleStandby { control_key } => source(control_key)
                .and_then(status)
                .zip(old_status.as_deref())
                .is_some_and(|(now, was)| !now.eq_ignore_ascii_case(was)),
            OutputCommand::ConvenienceSwitch {
                control_key: Some(key),
            } => source(key).is_some_and(selected),
            OutputCommand::ConvenienceSwitch { control_key: None } => {
                members(&s.graph, ep.field("SourceControls"), "SourceControl").is_ok_and(
                    |controls| !controls.is_empty() && controls.into_iter().all(selected),
                )
            }
        }
    })
    .await
}

pub(super) async fn mute_all(s: &mut Session, muted: bool) -> Result<Value> {
    let oids: Vec<_> = listed(s, "Endpoints", "Endpoint")?
        .into_iter()
        .filter(|ep| flag(ep, "IsAvailable") && can_mute(ep))
        .map(|ep| ep.oid)
        .collect();
    ensure!(!oids.is_empty(), "no available outputs support mute");
    for (n, oid) in oids.iter().enumerate() {
        s.send(
            *oid,
            Method::EndpointMute,
            Writer::new().bool(muted).finish(),
        )
        .await
        .with_context(|| format!("mute failed after {n} submissions"))?;
    }
    observe(s, false, |s| {
        listed(s, "Endpoints", "Endpoint").is_ok_and(|outputs| {
            oids.iter().all(|oid| {
                outputs
                    .iter()
                    .any(|ep| ep.oid == *oid && can_mute(ep) && flag(ep, "IsMuted") == muted)
            })
        })
    })
    .await
}

pub(super) async fn group(s: &mut Session, outputs: &[Output], link: bool) -> Result<Value> {
    ensure!(
        outputs.len() >= if link { 2 } else { 1 },
        "not enough outputs"
    );
    let t = s.root("Transport")?;
    let leader = outputs[0].get(s)?;
    let zone = leader.reference("Zone").context("output has no zone")?;
    let candidates = if link {
        members(&s.graph, leader.field("LinkCandidates"), "Endpoint")?
    } else {
        Vec::new()
    };
    let mut oids = Vec::new();
    let mut joining = false;
    for output in outputs {
        let ep = output.get(s)?;
        ensure!(flag(ep, "IsAvailable"), "output is unavailable");
        ensure!(!oids.contains(&ep.oid), "duplicate output");
        if ep.reference("Zone") != Some(zone) {
            ensure!(link, "cannot unlink outputs from different zones");
            ensure!(
                candidates.iter().any(|c| c.oid == ep.oid),
                "output not a link candidate"
            );
            joining = true;
        }
        oids.push(ep.oid);
    }
    let mut w = Writer::new();
    let method = if link {
        ensure!(joining, "outputs are already grouped");
        w.long(zone);
        Method::LinkEndpoints
    } else {
        let all = listed(s, "Endpoints", "Endpoint")?;
        ensure!(
            all.iter()
                .filter(|ep| ep.reference("Zone") == Some(zone))
                .count()
                > 1,
            "output is not grouped"
        );
        Method::UnlinkEndpoints
    };
    s.call(t, method, w.refs(&oids).finish()).await?;
    // Regrouping can replace both Zone and Endpoint objects. Read back by
    // live endpoint IDs, never by the objects that happened to be sent.
    observe(s, true, |s| {
        let Ok(all) = listed(s, "Endpoints", "Endpoint") else {
            return false;
        };
        let Ok(zones) = listed(s, "Zones", "Zone") else {
            return false;
        };
        let mut first = None;
        for output in outputs {
            let Ok(ep) = endpoint(s, &output.output_id) else {
                return false;
            };
            let Some(z) = ep.reference("Zone") else {
                return false;
            };
            if !zones.iter().any(|o| o.oid == z) {
                return false;
            }
            if link {
                if *first.get_or_insert(z) != z {
                    return false;
                }
            } else if all
                .iter()
                .any(|other| other.oid != ep.oid && other.reference("Zone") == Some(z))
            {
                return false;
            }
        }
        true
    })
    .await
}

pub(super) async fn transfer(s: &mut Session, from: &str, to: &str) -> Result<Value> {
    let t = s.root("Transport")?;
    let source = zone(s, from)?;
    let dest = zone(s, to)?;
    ensure!(source.oid != dest.oid, "source and destination must differ");
    let item = source.reference("NowPlaying");
    let queue = source.reference("Queue");
    let args = Writer::new().long(source.oid).long(dest.oid).finish();
    s.call(t, Method::TransferZone, args).await?;
    observe(s, true, |s| {
        let (Ok(a), Ok(b)) = (zone(s, from), zone(s, to)) else {
            return false;
        };
        let transferred = |field: &str, oid: Option<u64>| {
            oid.is_some() && a.reference(field) != oid && b.reference(field) == oid
        };
        transferred("Queue", queue) || transferred("NowPlaying", item)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absolute_and_relative_levels_respect_the_native_ceiling() {
        let mut ep = Object { oid: 20, type_id: 1, kind: "Endpoint".into(), loaded: true, fields: json!({
            "VolumeControlType":1, "VolumeDouble":-30.5, "VolumeStepDouble":0.5, "MinVolumeDouble":-80.0,
            "SupportsVolumeLimits":true, "VolumeHardLimitMin":-65.0,"VolumeHardLimitMax":-10.0,"VolumeSoftLimit":-20.0
        }).as_object().unwrap().clone() };
        assert_eq!(volume_target(&ep, 10.5, true).unwrap(), (-20.0, 0.25));
        assert!(volume_target(&ep, 11.0, true).is_err());
        assert!(volume_target(&ep, -66.0, false).is_err());
        assert!(volume_target(&ep, f64::NAN, false).is_err());
        ep.fields.insert("VolumeControlType".into(), json!(4));
        assert!(volume_target(&ep, -25.0, false).is_err());
    }
}
