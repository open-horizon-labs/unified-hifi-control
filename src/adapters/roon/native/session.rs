use super::{playback::QueueDispatch, transport::Transport, Graph, Method, Reader, Schema, Writer};
use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;
use std::{collections::HashMap, net::SocketAddr, sync::Arc, time::Duration};
use tokio::time::Instant;

const ROOT_SERVICE: [u8; 16] = [
    0xbc, 0xd3, 0x6e, 0x84, 0x78, 0xa3, 0xe1, 0x11, 0xb2, 0x72, 0x5b, 0x4a, 0x61, 0x88, 0x70, 0x9b,
];
const GET_SERVICE: u8 = 2;
const CALL: u8 = 3;
const DEFINE_TYPE: u8 = 5;
const DEFINE_METHOD: u8 = 6;
const WAIT_MS: u64 = 5000;

struct DeclaredType {
    id: u32,
    members: Vec<(String, u8)>,
}

/// One session per worker. The Core assigns reference IDs per connection, while
/// we assign local method and by-value type IDs. None survive reconnect.
pub(in crate::adapters::roon) struct Session {
    pub(super) graph: Graph,
    pub(super) epoch: u64,
    transport: Transport,
    address: SocketAddr,
    broker_id: [u8; 16],
    pub(super) searches: super::library::Searches,
    methods: HashMap<Method, u32>,
    types: HashMap<String, DeclaredType>,
    declarations: Vec<Vec<u8>>,
    // A lost response is not a refusal. Discard this socket and graph rather
    // than consume a late response as the result of a later command.
    pub(in crate::adapters::roon) broken: bool,
    pub(in crate::adapters::roon) queue_dispatch: Option<Arc<QueueDispatch>>,
}

impl Session {
    pub(in crate::adapters::roon) async fn connect(
        address: SocketAddr,
        broker_id: [u8; 16],
        epoch: u64,
    ) -> Result<Self> {
        let mut session = Self {
            transport: Transport::connect(address, broker_id).await?,
            graph: Graph::default(),
            epoch,
            methods: HashMap::new(),
            types: HashMap::new(),
            declarations: Vec::new(),
            broken: false,
            queue_dispatch: None,
            address,
            broker_id,
            searches: Default::default(),
        };
        let bytes = session
            .transport
            .request(GET_SERVICE, &ROOT_SERVICE, &mut session.graph)
            .await?;
        let payload = success(&bytes)?;
        ensure!(
            Reader::new(payload).long()? >= 2,
            "native Roon service missing"
        );
        session
            .wait_for(WAIT_MS, |g| {
                (g.of_type("Library").any(|o| o.loaded) && g.of_type("Profile").any(|o| o.loaded))
                    .then_some(())
            })
            .await?;
        // Root service pushes are asynchronous, including active zones and account membership.
        session.settle(500).await?;
        Ok(session)
    }

    pub(super) async fn fresh(&self) -> Result<Self> {
        // Private PEQ reads never yield handles to the caller.
        Self::connect(self.address, self.broker_id, 0).await
    }

    pub(in crate::adapters::roon) async fn idle(&mut self) -> Result<()> {
        self.transport
            .pump_until(Instant::now() + Duration::from_secs(10), &mut self.graph)
            .await?;
        Ok(())
    }

    pub(in crate::adapters::roon) async fn room_snapshot(
        &mut self,
    ) -> Result<HashMap<String, crate::bus::Zone>> {
        // Transport and its referenced lists/objects can be sent in separate
        // pushes. Keep the previous snapshot until the graph is coherent.
        let deadline = Instant::now() + Duration::from_millis(WAIT_MS);
        loop {
            match self.direct_rooms() {
                Ok(rooms) => return Ok(rooms),
                Err(error) => {
                    if !self.pump(deadline).await? {
                        return Err(error);
                    }
                }
            }
        }
    }

    pub(super) async fn wait_for<T>(
        &mut self,
        ms: u64,
        mut probe: impl FnMut(&Graph) -> Option<T>,
    ) -> Result<T> {
        let deadline = Instant::now() + Duration::from_millis(ms);
        loop {
            if let Some(value) = probe(&self.graph) {
                return Ok(value);
            }
            if Instant::now() >= deadline || !self.pump(deadline).await? {
                bail!("Roon observation did not arrive before its deadline");
            }
        }
    }

    async fn pump(&mut self, deadline: Instant) -> Result<bool> {
        self.broken = true;
        let received = self.transport.pump_until(deadline, &mut self.graph).await?;
        self.broken = false;
        Ok(received)
    }

    pub(in crate::adapters::roon) async fn settle(&mut self, ms: u64) -> Result<()> {
        self.settle_until(ms, |_| false).await
    }

    pub(super) async fn settle_until(
        &mut self,
        ms: u64,
        mut done: impl FnMut(&Graph) -> bool,
    ) -> Result<()> {
        let deadline = Instant::now() + Duration::from_millis(ms);
        while !done(&self.graph) && Instant::now() < deadline && self.pump(deadline).await? {}
        Ok(())
    }

    pub(super) async fn loaded(&mut self, oid: u64) -> Result<()> {
        self.wait_for(WAIT_MS, |g| g.get(oid)?.loaded.then_some(()))
            .await
    }

    pub(super) fn inline(&mut self, schema: Schema, fields: &[(&str, Vec<u8>)]) -> Result<Vec<u8>> {
        self.inline_type(schema.name(), schema.members(), fields)
    }

    pub(super) fn inline_type(
        &mut self,
        name: &str,
        members: &[(&str, u8)],
        fields: &[(&str, Vec<u8>)],
    ) -> Result<Vec<u8>> {
        let id = if let Some(known) = self.types.get(name) {
            ensure!(
                known
                    .members
                    .iter()
                    .map(|(s, t)| (s.as_str(), *t))
                    .eq(members.iter().copied()),
                "inconsistent Roon type declaration"
            );
            known.id
        } else {
            let id = self.types.len() as u32 + 1;
            let mut def = Writer::new();
            def.flex(id).string(name).flex(members.len() as u32);
            for &(member, ty) in members {
                def.string(member).int(ty.into());
            }
            self.declarations.push(def.finish());
            self.types.insert(
                name.to_owned(),
                DeclaredType {
                    id,
                    members: members.iter().map(|&(s, t)| (s.to_owned(), t)).collect(),
                },
            );
            id
        };
        let mut indexed = Vec::with_capacity(fields.len());
        for (key, bytes) in fields {
            let index = members
                .iter()
                .position(|(m, _)| m == key || m.rsplit("::").next() == Some(*key))
                .with_context(|| format!("unknown member {name}::{key}"))?;
            indexed.push((index + 1, bytes));
        }
        indexed.sort_unstable_by_key(|(index, _)| *index);
        let mut previous = 0;
        let mut body = Writer::new();
        for (index, bytes) in indexed {
            ensure!(index != previous, "duplicate Roon inline member");
            body.flex(index as u32).bytes(bytes);
            previous = index;
        }
        Ok(Writer::new()
            .long(1)
            .flex(id)
            .blob(&body.flex(0).finish())
            .finish())
    }

    pub(super) fn album_links(&mut self, ids: &[u64]) -> Result<Vec<u8>> {
        let broker = self.root("Broker")?;
        ensure!(
            !ids.is_empty() && ids.len() <= 10_000,
            "invalid Roon album selection size"
        );
        let mut body = Writer::new();
        body.flex(ids.len() as u32);
        for &id in ids {
            body.bytes(&self.inline(
                Schema::AlbumLink,
                &[
                    ("AlbumId", Writer::new().long(id).finish()),
                    ("Broker", Writer::new().long(broker).finish()),
                ],
            )?);
        }
        Ok(Writer::new().blob(&body.finish()).finish())
    }

    async fn prepare(&mut self, target: u64, method: Method, args: &[u8]) -> Result<Vec<u8>> {
        ensure!(!self.broken, "Roon session no longer usable");
        ensure!(
            target >= 2 && args.len() <= 8 * 1024 * 1024,
            "invalid native Roon request"
        );
        self.broken = true;
        for def in self.declarations.drain(..) {
            self.transport.send(DEFINE_TYPE, &def).await?;
        }
        let method_id = if let Some(id) = self.methods.get(&method) {
            *id
        } else {
            let id = self.methods.len() as u32 + 1;
            self.transport
                .send(
                    DEFINE_METHOD,
                    &Writer::new().flex(id).string(method.signature()).finish(),
                )
                .await?;
            self.methods.insert(method, id);
            id
        };
        // Method/type declarations and preflight reads cannot mutate a queue.
        // From here on, even a failed socket write may have reached the Core.
        if let Some(dispatch) = self.queue_mutation(method) {
            dispatch.begin()?;
        }
        Ok(Writer::new()
            .long(target)
            .flex(method_id)
            .bytes(args)
            .finish())
    }

    fn queue_mutation(&self, method: Method) -> Option<&QueueDispatch> {
        self.queue_dispatch
            .as_deref()
            .filter(|_| QueueDispatch::mutation(method))
    }

    pub(super) async fn call(
        &mut self,
        target: u64,
        method: Method,
        args: Vec<u8>,
    ) -> Result<Vec<u8>> {
        let body = self.prepare(target, method, &args).await?;
        let bytes = self.transport.request(CALL, &body, &mut self.graph).await?;
        self.broken = false;
        let payload = success(&bytes)
            .inspect_err(|error| {
                if error.is::<CoreRefused>() {
                    if let Some(dispatch) = self.queue_mutation(method) {
                        dispatch.refused();
                    }
                }
            })
            .with_context(|| format!("Roon {method:?} refused"))?;
        Ok(payload.to_vec())
    }

    pub(super) async fn send(&mut self, target: u64, method: Method, args: Vec<u8>) -> Result<()> {
        let body = self.prepare(target, method, &args).await?;
        self.transport.send(CALL, &body).await?;
        self.broken = false;
        Ok(())
    }

    pub(super) async fn object_call(
        &mut self,
        target: u64,
        method: Method,
        args: Vec<u8>,
    ) -> Result<u64> {
        let bytes = self.call(target, method, args).await?;
        let mut reader = Reader::new(&bytes);
        let oid = reader.long()?;
        ensure!(
            oid >= 2 && reader.remaining() == 0,
            "Roon {method:?} returned no object reference"
        );
        self.loaded(oid).await?;
        Ok(oid)
    }

    pub(super) async fn release_objects(&mut self, ids: &[u64]) -> Result<()> {
        let mut released = Vec::new();
        for &id in ids {
            if self.graph.release(id) {
                released.push(id);
            }
        }
        for batch in released.chunks(4096) {
            let mut body = Writer::new();
            body.flex(batch.len() as u32);
            for &id in batch {
                body.long(id);
            }
            self.broken = true;
            self.transport.send(4, &body.finish()).await?;
            self.broken = false;
        }
        Ok(())
    }

    pub(super) async fn list_call(
        &mut self,
        target: u64,
        method: Method,
        args: Vec<u8>,
    ) -> Result<Vec<Value>> {
        let payload = self.call(target, method, args).await?;
        self.graph.list(&payload)
    }
}

#[derive(Debug, thiserror::Error)]
#[error("Core refused native request")]
struct CoreRefused;

fn success(bytes: &[u8]) -> Result<&[u8]> {
    let mut reader = Reader::new(bytes);
    ensure!(
        matches!(reader.string()?, None | Some("" | "Success")),
        CoreRefused
    );
    reader.bytes(reader.remaining())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refusal_and_truncation_are_not_empty_success() -> Result<()> {
        assert_eq!(success(b"\x07Success\x05")?, &[5]);
        assert_eq!(success(b"\x00\x01")?, &[1]);
        assert!(success(b"\x07Failure").is_err());
        assert!(success(b"\x07Su").is_err());
        assert!(success(&[]).is_err());
        Ok(())
    }
}
