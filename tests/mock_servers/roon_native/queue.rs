//! The Core owns the queue, not the connection. A new connection gets new
//! object references to the same queue items, including any completed edits.
use super::roon_native::{define, handshake, inventory, number, read_frame};
use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex},
};
use tokio::{io::AsyncWriteExt, net::TcpStream};

#[path = "catalog.rs"]
mod catalog;

const GET: &str = "Sooloos.Broker.Api.Queue::GetItems(Base.ResultCallback<System.Collections.Generic.IList<Sooloos.Broker.Api.TransportItem>>)";
const REMOVE: &str = "Sooloos.Broker.Api.Queue::RemoveItems(System.Collections.Generic.IEnumerable<Sooloos.Broker.Api.TransportItem>)";
const MOVE: &str = "Sooloos.Broker.Api.Queue::MoveItems(System.Collections.Generic.IEnumerable<Sooloos.Broker.Api.TransportItem>, Sooloos.Broker.Api.InsertionPoint, Sooloos.Broker.Api.TransportItem, Base.ResultCallback)";
const JUMP: &str = "Sooloos.Broker.Api.Queue::PlayFromHere(long)";
const PLAY: &str = "Sooloos.Broker.Api.Transport::PlayTrack(Sooloos.Broker.Api.Zone, System.Sooid, Sooloos.Broker.Api.PlayParameters, Sooloos.Broker.Api.TrackBase, Base.ResultCallback<Sooloos.Broker.Api.PlayFeedback>)";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Fault {
    None,
    GraphBeforeRemove,
    GraphAfterRemove,
    DropReadback,
    IgnoreAndDropReadback,
    RemoveNeighbour,
    IgnoreSecond,
    PartialClear,
    RefuseMove,
    DropMoveReply,
    IgnoreJump,
    DropAppendReply,
}

pub(super) struct Core {
    pub items: Vec<u8>,
    pub submissions: Vec<u8>,
    pub reads: usize,
    pub held: usize,
    pub pages: usize,
    pub fault: Fault,
}

impl Core {
    pub fn new() -> Self {
        Self {
            items: vec![101, 102, 103],
            submissions: Vec::new(),
            reads: 0,
            held: 0,
            pages: 0,
            fault: Fault::None,
        }
    }

    fn queue(&self, out: &mut Vec<u8>, base: u8) {
        // All entries deliberately share a recording. Matching on title or
        // even track identity instead of TransportItemId is unsafe.
        out.extend([3, 9, 10, 10, 1, 4, 2, self.items.len() as u8, 3, 0, 0]);
        for &id in &self.items {
            out.extend([3, 7, base + id - 100, 11, 1, id, 2, 12, 0]);
        }
    }

    fn bootstrap(&self, out: &mut Vec<u8>, base: u8) {
        inventory(out, false);
        define(
            out,
            10,
            "Queue",
            &[("Zone", 23), ("Count", 0), ("CurrentItemIndex", 0)],
        );
        define(
            out,
            11,
            "TransportItem",
            &[("TransportItemId", 1), ("Tracks", 23)],
        );
        define(out, 12, "DataList<TransportTrack>", &[]);
        define(out, 13, "TransportTrack", &[("Track", 23)]);
        define(out, 14, "Track", &[("Title", 20), ("Album", 23)]);
        define(out, 15, "Album", &[("Title", 20)]);
        define(out, 16, "DataList<Track>", &[]);
        out.extend([3, 4, 12, 12, 1, 13]);
        out.extend([3, 5, 13, 13, 1, 14, 0]);
        out.extend_from_slice(b"\x03\x0c\x0e\x0e\x01\x05Track\x02\x0f\x00");
        out.extend_from_slice(b"\x03\x0a\x0f\x0f\x01\x05Album\x00");
        self.queue(out, base);
        out.extend([5, 9, 4, 4, 4, 2, 9, 10, 10, base + 1, 0]);
    }

    fn call(
        &mut self,
        out: &mut Vec<u8>,
        base: u8,
        method: &str,
        rid: u8,
        body: &[u8],
        catalog: &mut catalog::Catalog,
    ) -> bool {
        match method {
            GET => {
                assert!(matches!(body, [10, _]));
                self.reads += 1;
                if matches!(
                    self.fault,
                    Fault::DropReadback | Fault::IgnoreAndDropReadback
                ) && !self.submissions.is_empty()
                {
                    self.fault = Fault::None;
                    return false;
                }
                if matches!(
                    self.fault,
                    Fault::GraphBeforeRemove | Fault::GraphAfterRemove
                ) && self.submissions.is_empty()
                {
                    // Fill most of the real graph budget during preflight. Each
                    // list occupies ~125 MiB in the estimator but 120 KB on wire.
                    pressure(out, 17, 120_000);
                    pressure(out, 18, 120_000);
                    if self.fault == Fault::GraphBeforeRemove {
                        self.fault = Fault::None;
                        pressure(out, 19, 12_000);
                    }
                }
                let count = self.items.len() as u8;
                out.extend([0xc0, rid, count + 2, 0, count]);
                out.extend(self.items.iter().map(|id| base + id - 100));
            }
            REMOVE => {
                let &[10, _, 2, 1, oid] = body else {
                    panic!("bad RemoveItems: {body:?}")
                };
                assert_eq!(rid, 0, "one-way call");
                let id = oid - base + 100;
                self.submissions.push(id);
                let victim = match self.fault {
                    Fault::RemoveNeighbour => 102,
                    Fault::IgnoreAndDropReadback => return true,
                    Fault::IgnoreSecond | Fault::PartialClear if self.submissions.len() == 2 => {
                        return true
                    }
                    _ => id,
                };
                let at = self
                    .items
                    .iter()
                    .position(|&item| item == victim)
                    .expect("duplicate or stale removal");
                assert_ne!(at, 0, "current item removed");
                self.items.remove(at);
                self.queue(out, base);
                if self.fault == Fault::GraphAfterRemove {
                    self.fault = Fault::None;
                    pressure(out, 19, 12_000);
                }
            }
            MOVE => {
                // Move item 103 immediately after the current item, 101.
                assert_eq!(body, [10, body[1], 2, 1, base + 3, 2, base + 1]);
                self.submissions.push(103);
                if self.fault == Fault::RefuseMove {
                    out.extend([0xc0, rid, 8, 7]);
                    out.extend_from_slice(b"Failure");
                } else {
                    assert_eq!(self.fault, Fault::DropMoveReply);
                    self.items.swap(1, 2);
                    return false;
                }
            }
            JUMP => {
                assert_eq!(self.fault, Fault::IgnoreJump);
                assert_eq!(body, [10, body[1], 103]);
                self.submissions.push(103);
            }
            PLAY => {
                // Track 1 from the first virtual page, even after paging ahead.
                assert!(matches!(body, [5, _, 4, 2, 0x11, 0x22, .., 0x87, 0x68]));
                self.items.push(104);
                if self.fault == Fault::DropAppendReply {
                    self.submissions.push(104);
                    return false;
                }
                self.queue(out, base);
                out.extend([0xc0, rid, 1, 0]);
            }
            _ => catalog.call(out, method, rid, body),
        }
        true
    }
}

fn pressure(out: &mut Vec<u8>, oid: u8, count: u64) {
    let mut prefix = vec![oid, 16];
    number(&mut prefix, count);
    out.push(3);
    number(out, count + prefix.len() as u64);
    out.extend(prefix);
    out.resize(out.len() + count as usize, 14);
}

pub(super) async fn serve(mut peer: TcpStream, core: Arc<Mutex<Core>>, base: u8) -> io::Result<()> {
    handshake(&mut peer).await?;
    let mut methods = HashMap::new();
    let mut catalog = catalog::Catalog::default();
    loop {
        let (cmd, rid, body) = match read_frame(&mut peer).await {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::ConnectionReset | io::ErrorKind::UnexpectedEof
                ) =>
            {
                return Ok(())
            }
            result => result?,
        };
        let mut out = Vec::new();
        {
            let mut state = core.lock().unwrap();
            match cmd {
                1 => out.extend([0xc0, rid, 0]),
                2 => {
                    state.bootstrap(&mut out, base);
                    out.extend([0xc0, rid, 2, 0, 2]);
                }
                3 => {
                    let method: &String = &methods[&body[1]];
                    if !state.call(&mut out, base, method, rid, &body, &mut catalog) {
                        return Ok(());
                    }
                }
                4 => catalog.gc(&body),
                5 => continue, // client-side inline type declaration
                6 => {
                    let start = if body[1] < 128 { 2 } else { 3 };
                    methods.insert(body[0], String::from_utf8(body[start..].to_vec()).unwrap());
                }
                _ => panic!("unexpected native command {cmd}"),
            }
            state.held = catalog.held();
            state.pages = catalog.pages();
        }
        peer.write_all(&out).await?;
    }
}
