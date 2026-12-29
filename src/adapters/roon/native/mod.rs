//! Native Roon operations for the reliable in-process request router. The extension
//! retains pairing, discovery and canonical zone ownership. No native socket or raw
//! method call is available to consumers. Based on Rouen v2.1.1 (see LICENSE).

pub mod audio;
mod graph;
pub mod library;
mod paging;
pub mod personal;
pub mod playback;
pub mod playlists;
mod protocol;
mod session;
pub mod streaming;
mod transport;
mod wire;

use anyhow::{ensure, Context, Result};
use graph::{Graph, Object};
use protocol::{Method, Schema};
use serde_json::{json, Map, Value};
pub(super) use session::Session;
use wire::{Reader, Writer};

/// A remoting reference has no meaning on another connection, including one to
/// the same Core. Only this adapter can turn one into a wire argument.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize)]
pub struct Handle {
    epoch: u64,
    oid: u64,
}

impl Handle {
    /// Recover a reference from an item in a committed router response.
    pub fn from_item(item: &Value) -> Option<Self> {
        let h = item.get("handle")?;
        Some(Self {
            epoch: h.get("epoch")?.as_u64()?,
            oid: h.get("oid")?.as_u64()?,
        })
    }
}

/// A committed response, not a claim that a device has confirmed a write.
#[derive(Debug)]
pub struct Response {
    pub revision: u64,
    pub epoch: u64,
    pub data: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// Safe identifiers for subsequent requests. No account or credential objects.
    Inventory,
    Library(library::Action),
    Streaming(streaming::Action),
    Personal(personal::Action),
    Playlists(playlists::Action),
    Playback(playback::Action),
    Audio(audio::Action),
}

impl Request {
    /// Temporary playback never authorizes library mutations or queue edits.
    pub(crate) fn is_session_playback(&self) -> bool {
        use playback::Action;
        matches!(
            self,
            Self::Playback(
                Action::Control { .. } | Action::ControlOutput { .. } | Action::Play { .. }
            ) | Self::Audio(audio::Action::SetZone {
                setting: audio::ZoneSetting::SleepMinutes(_),
                ..
            })
        )
    }

    pub(crate) fn is_write(&self) -> bool {
        match self {
            Self::Inventory => false,
            Self::Library(a) => a.is_write(),
            Self::Streaming(a) => a.is_write(),
            Self::Personal(a) => a.is_write(),
            Self::Playlists(a) => a.is_write(),
            Self::Playback(a) => a.is_write(),
            Self::Audio(a) => a.is_write(),
        }
    }

    pub(super) async fn execute(&self, session: &mut Session) -> Result<Value> {
        match self {
            Self::Inventory => session.inventory(),
            Self::Library(a) => a.execute(session).await,
            Self::Streaming(a) => a.execute(session).await,
            Self::Personal(a) => a.execute(session).await,
            Self::Playlists(a) => a.execute(session).await,
            Self::Playback(a) => a.execute(session).await,
            Self::Audio(a) => a.execute(session).await,
        }
    }
}

impl Session {
    fn handle(&self, oid: u64) -> Handle {
        Handle {
            epoch: self.epoch,
            oid,
        }
    }

    fn resolve(&self, handle: Handle, allowed: &[&str]) -> Result<u64> {
        ensure!(
            handle.epoch == self.epoch,
            "stale Roon reference; refresh the selection"
        );
        let o = self
            .graph
            .get(handle.oid)
            .context("Roon object no longer held")?;
        ensure!(
            o.loaded && allowed.contains(&o.kind.as_str()),
            "wrong kind of Roon object or object not loaded"
        );
        Ok(o.oid)
    }

    fn unique(&self, kind: &str, matches: impl Fn(&Object) -> bool) -> Result<u64> {
        let mut objects = self.graph.of_type(kind).filter(|o| o.loaded && matches(o));
        let id = objects
            .next()
            .with_context(|| format!("no matching Roon {kind}"))?
            .oid;
        ensure!(objects.next().is_none(), "ambiguous Roon {kind}");
        Ok(id)
    }

    fn root(&self, kind: &str) -> Result<u64> {
        self.unique(kind, |_| true)
    }

    fn profile(&self, id: &str) -> Result<(u64, Vec<u8>)> {
        ensure!((2..=256).contains(&id.len()), "invalid Roon profile ID");
        let bytes = hex::decode(id).context("invalid Roon profile ID")?;
        let account_profiles = self.graph.of_type("Account").find_map(|a| {
            self.graph
                .get(a.reference("Profiles")?)?
                .field("$items")
                .as_array()
        });
        let oid = self.unique("Profile", |o| {
            o.field("ProfileId")
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(id))
                && account_profiles.is_none_or(|profiles| {
                    profiles.iter().any(|p| p["$ref"].as_u64() == Some(o.oid))
                })
        })?;
        Ok((oid, bytes))
    }

    fn zone(&self, id: &str) -> Result<u64> {
        let id = id.strip_prefix("roon:").unwrap_or(id);
        ensure!(!id.is_empty(), "empty Roon zone ID");
        self.unique("Zone", |o| {
            o.field("ZoneId")
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(id))
        })
    }

    fn inventory(&self) -> Result<Value> {
        let entries = |kind: &str, id: &str| {
            self.graph.of_type(kind).filter(|o| o.loaded && o.field(id).is_string())
                .map(|o| json!({ "handle": self.handle(o.oid), (id): o.field(id), "Name": o.field("Name") }))
                .collect::<Vec<_>>()
        };
        Ok(
            json!({"profiles":entries("Profile", "ProfileId"), "zones":entries("Zone", "ZoneId"),
            "endpoints":entries("Endpoint", "EndpointId"), "locations":entries("Location", "LocationId")}),
        )
    }

    fn describe(&self, oid: u64, depth: usize) -> Result<Value> {
        self.project_object(oid, depth, &mut ProjectionBudget::default())
    }

    fn view(&self, value: &Value, depth: usize) -> Result<Value> {
        self.project(value, depth, &mut ProjectionBudget::default())
    }

    fn project_object(
        &self,
        oid: u64,
        depth: usize,
        budget: &mut ProjectionBudget,
    ) -> Result<Value> {
        let object = self.graph.get(oid).context("Roon result was not loaded")?;
        let mut fields = Map::new();
        if object.loaded
            && !matches!(
                object.kind.as_str(),
                "Account" | "Broker" | "Library" | "Transport" | "Tidal" | "Qobuz"
            )
        {
            for (k, value) in &object.fields {
                if object.kind == "Profile"
                    && !matches!(k.as_str(), "ProfileId" | "Name" | "ImageKey")
                {
                    continue;
                }
                if visible(k) {
                    fields.insert(k.clone(), self.project(value, depth, budget)?);
                }
            }
        }
        fields.insert("handle".into(), json!(self.handle(oid)));
        fields.insert("kind".into(), json!(object.kind));
        Ok(Value::Object(fields))
    }

    // Expand only requested paths and bound fan-out even for cyclic remote graphs.
    fn project(&self, value: &Value, depth: usize, budget: &mut ProjectionBudget) -> Result<Value> {
        budget.consume(value)?;
        if let Some(oid) = value.get("$ref").and_then(Value::as_u64) {
            if depth == 0 || self.graph.get(oid).is_none() {
                return Ok(json!({"handle": self.handle(oid)}));
            }
            return self.project_object(oid, depth - 1, budget);
        }
        match value {
            Value::Array(values) => values
                .iter()
                .map(|v| self.project(v, depth, budget))
                .collect::<Result<Vec<_>>>()
                .map(Value::Array),
            Value::Object(map) => {
                let mut out = Map::new();
                for (k, v) in map {
                    if visible(k) {
                        out.insert(k.clone(), self.project(v, depth, budget)?);
                    }
                }
                Ok(Value::Object(out))
            }
            v => Ok(v.clone()),
        }
    }
}

pub(crate) fn plain_credit(text: &str) -> std::borrow::Cow<'_, str> {
    static CREDIT: std::sync::LazyLock<Result<regex::Regex, regex::Error>> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\[\[\d+\|([^\]]*)\]\]"));
    match CREDIT.as_ref() {
        Ok(re) => re.replace_all(text, "$1"),
        Err(_) => text.into(),
    }
}

fn visible(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    ![
        "token",
        "password",
        "secret",
        "credential",
        "auth",
        "login",
        "email",
        "birthdate",
        "cookie",
        "apikey",
        "privatekey",
    ]
    .iter()
    .any(|s| lower.contains(s))
}

#[derive(Default)]
struct ProjectionBudget {
    nodes: usize,
    bytes: usize,
}
impl ProjectionBudget {
    fn consume(&mut self, value: &Value) -> Result<()> {
        self.nodes += 1;
        if let Some(s) = value.as_str() {
            self.bytes += s.len();
        }
        ensure!(
            self.nodes <= 32_768 && self.bytes <= 2 * 1024 * 1024,
            "Roon result too large; request a smaller selection"
        );
        Ok(())
    }
}
