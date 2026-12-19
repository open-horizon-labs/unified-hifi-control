//! Official extension playback settings. A send receipt is not a readback.

use super::{moo_request_id, roon_zone_id, RoonAdapter, RoonState, RoonZone};
use anyhow::{bail, ensure, Context, Result};
use roon_api::transport::{Repeat, Setting, Settings};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::sync::{oneshot, RwLock};

pub(super) enum Read {
    #[cfg(feature = "standalone")]
    Rooms,
    Mode(String, Setting),
}

pub(super) struct ZoneRead {
    kind: Read,
    reply: oneshot::Sender<Result<()>>,
}

fn finish(reply: oneshot::Sender<Result<()>>, result: Result<()>) {
    if reply.send(result).is_err() {
        tracing::debug!("Roon zone read cancelled");
    }
}

// Only the event loop sends get_zones. It installs the request ID before
// consuming another callback, without holding adapter state across SDK I/O.
pub(super) async fn dispatch(state: &RwLock<RoonState>) {
    let (request, transport) = {
        let mut s = state.write().await;
        let Some(request) = s.zone_read.take() else {
            return;
        };
        if request.reply.is_closed() {
            return;
        }
        if let Err(error) = s.ensure_zone_read_available() {
            finish(request.reply, Err(error));
            return;
        }
        match &request.kind {
            #[cfg(feature = "standalone")]
            Read::Rooms => {}
            Read::Mode(zone, _) if !s.zones.contains_key(zone) => {
                return finish(request.reply, Err(anyhow::anyhow!("Unknown Roon zone")));
            }
            Read::Mode(..) => {}
        }
        (request, s.transport.clone())
    };
    let ZoneRead { kind, mut reply } = request;
    let submit = async {
        let transport = transport.context("Not connected to Roon")?;
        match &kind {
            #[cfg(feature = "standalone")]
            Read::Rooms => {}
            Read::Mode(zone, setting) => {
                transport
                    .change_setting(zone, setting.clone())
                    .await
                    .context("Could not submit Roon zone setting")?;
            }
        }
        transport
            .get_zones_request()
            .await
            .context("Could not request Roon rooms")
    };
    let id = tokio::select! {
        biased;
        _ = reply.closed() => return,
        result = submit => match result {
            Ok(id) => id,
            Err(error) => return finish(reply, Err(error)),
        },
    };
    let mut s = state.write().await;
    if !s.connected {
        return;
    }
    match kind {
        #[cfg(feature = "standalone")]
        Read::Rooms => s.zone_snapshot = Some((id, reply)),
        Read::Mode(zone_id, setting) => {
            s.pending_mode = Some(PendingMode {
                zone_id,
                setting,
                read_id: Some(id),
                reply,
            });
        }
    }
}

pub(super) struct PendingMode {
    zone_id: String,
    setting: Setting,
    // Only the snapshot requested after this write opens the fence. If it
    // predates the effect, subsequent subscription events may confirm it.
    read_id: Option<usize>,
    reply: oneshot::Sender<Result<()>>,
}

impl PendingMode {
    fn matches(&self, settings: &Settings) -> bool {
        match &self.setting {
            Setting::Repeat(mode) => settings.repeat == *mode,
            Setting::Shuffle(enabled) => settings.shuffle == *enabled,
            Setting::AutoRadio(enabled) => settings.auto_radio == *enabled,
        }
    }
}

impl RoonState {
    // The SDK tracks just one get_zones request. Never replace a live
    // caller's read, but cancellation or timeout releases the slot immediately.
    pub(super) fn request_zones(&mut self, kind: Read) -> Result<oneshot::Receiver<Result<()>>> {
        self.ensure_zone_read_available()?;
        let (reply, receiver) = oneshot::channel();
        self.zone_read = Some(ZoneRead { kind, reply });
        self.zone_read_notify.notify_one();
        Ok(receiver)
    }

    fn ensure_zone_read_available(&self) -> Result<()> {
        if self
            .zone_read
            .as_ref()
            .is_some_and(|r| !r.reply.is_closed())
        {
            bail!("Roon is already requesting its rooms.");
        }
        #[cfg(feature = "standalone")]
        if self
            .zone_snapshot
            .as_ref()
            .is_some_and(|(_, tx)| !tx.is_closed())
        {
            bail!("Roon is already refreshing rooms.");
        }
        if self
            .pending_mode
            .as_ref()
            .is_some_and(|p| !p.reply.is_closed())
        {
            bail!("Roon is already confirming a zone setting.");
        }
        Ok(())
    }

    pub(super) fn mode_zone_removed(&mut self, zone_id: &str) {
        if let Some(pending) = self.pending_mode.take_if(|p| p.zone_id == zone_id) {
            finish(
                pending.reply,
                Err(anyhow::anyhow!(
                    "Roon zone disappeared before its setting was confirmed"
                )),
            );
        }
    }

    pub(super) fn observe_modes(&mut self, raw: &Value, zones: &[RoonZone]) {
        let Some(pending) = self.pending_mode.as_mut() else {
            return;
        };
        if pending.reply.is_closed() {
            self.pending_mode = None;
            return;
        }
        let snapshot = raw["name"] == "Success";
        if snapshot {
            if pending.read_id.is_none() || pending.read_id != moo_request_id(raw) {
                return;
            }
            pending.read_id = None;
        } else if pending.read_id.is_some() {
            return;
        }
        let result = match zones.iter().find(|z| z.zone_id == pending.zone_id) {
            Some(zone) if pending.matches(&zone.settings) => {
                if let Some(current) = self.zones.get_mut(&pending.zone_id) {
                    current.settings = Some(zone.settings.clone());
                }
                Ok(())
            }
            None if snapshot => Err(anyhow::anyhow!("Roon zone missing from settings readback")),
            _ => return,
        };
        if let Some(pending) = self.pending_mode.take() {
            finish(pending.reply, result);
        }
    }
}

fn parse_setting(params: &Value) -> Result<Setting> {
    ensure!(
        params.as_object().is_some_and(|fields| fields.len() == 3),
        "A Roon zone setting requires zone_id, action and exactly one value"
    );
    let enabled = || {
        params["enabled"]
            .as_bool()
            .context("Expected boolean enabled")
    };
    Ok(match params["action"].as_str() {
        Some("set_repeat") => Setting::Repeat(match params["mode"].as_str() {
            Some("off") => Repeat::Off,
            Some("all") => Repeat::All,
            Some("one") => Repeat::One,
            _ => bail!("Roon repeat mode must be off, all or one"),
        }),
        Some("set_shuffle") => Setting::Shuffle(enabled()?),
        Some("set_auto_radio") => Setting::AutoRadio(enabled()?),
        _ => bail!("Unsupported Roon zone setting"),
    })
}

impl RoonAdapter {
    pub(super) async fn zone_status(&self, params: &Value) -> Result<Value> {
        let id = roon_zone_id(
            params["zone_id"].as_str().context("Missing zone_id")?,
            "zone_id",
        )?;
        let state = self.state.read().await;
        ensure!(state.connected, "Not connected to Roon");
        let zone = state.zones.get(&id).context("Unknown Roon zone")?;
        let mut data = serde_json::to_value(zone)?;
        data["settings"] = json!(zone.settings);
        data["is_seek_allowed"] = json!(zone.is_seek_allowed);
        data["queue_items_remaining"] = json!(zone.queue_items_remaining);
        data["queue_time_remaining"] = json!(zone.queue_time_remaining);
        Ok(data)
    }

    pub(super) async fn zone_setting(&self, params: &Value) -> Result<Value> {
        let zone_id = roon_zone_id(
            params["zone_id"].as_str().context("Missing zone_id")?,
            "zone_id",
        )?;
        let setting = parse_setting(params)?;
        tokio::time::timeout(Duration::from_secs(5), async {
            let reply = {
                let mut state = self.state.write().await;
                ensure!(state.transport.is_some(), "Not connected to Roon");
                state.request_zones(Read::Mode(zone_id, setting))?
            };
            reply
                .await
                .context("Roon disconnected before confirming the zone setting")?
        })
        .await
        .context("Timed out waiting for Roon to confirm the zone setting")??;
        Ok(json!({"status":"confirmed"}))
    }
}
