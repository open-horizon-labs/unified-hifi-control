//! One pinned Core, one TCP session, one outstanding application request.
//! Wire reference: Rouen lib/roon-direct/{connection,frame,remoting}.js
//! (arthursoares/roon-api-reverse-engineering, 8b67208). The owner serializes
//! calls, drives `pump_until` while idle and drops the session on call timeout.

use super::{Graph, Reader, Writer};
use anyhow::{ensure, Context, Result};
use std::{io::Cursor, net::SocketAddr, ops::Range, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
    time::{timeout, timeout_at, Instant},
};

const HANDSHAKE: Duration = Duration::from_secs(10);
const KEEPALIVE: Duration = Duration::from_secs(10);
const MAX_BODY: usize = 32 * 1024 * 1024;
const MAX_HEADER: usize = 1 + 5 + 5; // flags and up to two flex u32s
const PING: u8 = 1;
const SYNC: u8 = 6;
const RESPONSE: u8 = 0x80;
const REPLY_OR_FINAL: u8 = 0x40;
const CONNECT_RESPONSE: &[u8] =
    b"\x00\x00\x00\x01\x00\x01\x2dSooloos.Msg.DistributedBroker.ConnectResponse";

// DistributedBroker protocol 28. The eight-byte client name is UHC's; the
// enclosing field lengths, version and protocol hash are those of the capture.
fn connect_body(client: &[u8; 16]) -> Vec<u8> {
    Writer::new()
        .bytes(b"\x00\x00\x00\x01\x00\x01\x2cSooloos.Msg.DistributedBroker.ConnectRequest")
        .bytes(b"\x24\x84\x0eClientBrokerId")
        .bytes(client)
        .bytes(b"\x22\x81\x10ClientBrokerName\x00\x00\x00\x08UHC-Roon")
        .bytes(b"\x1b\x81\x0fProtocolVersion\x00\x00\x00\x0228")
        .bytes(b"\x3e\x81\x0cProtocolHash\x00\x00\x00\x28aaedd22e2e6e452231e74dd309ffb9d27a9751ed")
        .bytes(b"\x20\x81\x0cClientBranch\x00\x00\x00\x0aproduction\x05\x03\x05\x03")
        .finish()
}

fn header(flags: u8, rid: Option<u32>, len: usize) -> Vec<u8> {
    let mut out = Writer::new();
    out.byte(flags);
    if let Some(id) = rid {
        out.flex(id);
    }
    out.flex(len as u32).finish()
}

enum Kind {
    Reply { id: u32, last: bool },
    Push { cmd: u8, ack: Option<u32> },
}

// Incomplete headers are normal TCP splits. Only give the wire reader a
// complete integer, and never wait for a sixth byte of a u32.
fn flex(input: &mut &[u8]) -> Result<Option<u32>> {
    let Some(end) = input.iter().take(5).position(|b| b & 0x80 == 0) else {
        ensure!(input.len() < 5, "overlong native frame integer");
        return Ok(None);
    };
    ensure!(end < 4 || input[0] <= 0x8f, "native frame integer overflow");
    let (bytes, rest) = input.split_at(end + 1);
    *input = rest;
    Ok(Some(Reader::new(bytes).flex()?))
}

fn parse(input: &[u8]) -> Result<Option<(Kind, Range<usize>)>> {
    let Some((&flags, mut rest)) = input.split_first() else {
        return Ok(None);
    };
    let kind = if flags & RESPONSE != 0 {
        let Some(id) = flex(&mut rest)? else {
            return Ok(None);
        };
        Kind::Reply {
            id,
            last: flags & REPLY_OR_FINAL != 0,
        }
    } else {
        let ack = if flags & REPLY_OR_FINAL != 0 {
            let Some(id) = flex(&mut rest)? else {
                return Ok(None);
            };
            Some(id)
        } else {
            None
        };
        Kind::Push {
            cmd: flags & 0x3f,
            ack,
        }
    };
    let Some(len) = flex(&mut rest)? else {
        return Ok(None);
    };
    let len = len as usize;
    ensure!(len <= MAX_BODY, "native frame exceeds 32 MiB");
    if rest.len() < len {
        return Ok(None);
    }
    let start = input.len() - rest.len();
    Ok(Some((kind, start..start + len)))
}

fn reply_len(previous: usize, chunk: usize) -> Result<usize> {
    ensure!(chunk <= MAX_BODY - previous, "native reply exceeds 32 MiB");
    Ok(previous + chunk)
}

pub(super) struct Transport<S = TcpStream> {
    socket: S,
    input: Vec<u8>,
    consumed: usize,
    // A cancelled idle poll must resume even a partially written ACK or ping.
    control: Cursor<Vec<u8>>,
    last_id: u32,
    ping_due: Instant,
    ping_id: Option<u32>,
    answered: bool,
    missed: u8,
    usable: bool,
}

impl Transport {
    /// The owner supplies the paired Core's exact address and broker wire bytes.
    /// No DNS, discovery, alternate broker IDs or reconnects here.
    pub(super) async fn connect(address: SocketAddr, broker_id: [u8; 16]) -> Result<Self> {
        ensure!(
            address.port() != 0 && !address.ip().is_unspecified() && !address.ip().is_multicast(),
            "invalid pinned Core endpoint"
        );
        ensure!(broker_id != [0; 16], "missing pinned Core broker ID");
        timeout(HANDSHAKE, async {
            let socket = TcpStream::connect(address).await?;
            socket.set_nodelay(true)?;
            Self::handshake(socket, broker_id, rand::random()).await
        })
        .await
        .context("native Core handshake timed out")?
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> Transport<S> {
    async fn handshake(mut socket: S, server: [u8; 16], client: [u8; 16]) -> Result<Self> {
        let mut hello = [0; 38];
        hello[..6].copy_from_slice(b"ROON\x01\x04");
        hello[6..22].copy_from_slice(&server);
        hello[22..].copy_from_slice(&client);
        socket.write_all(&hello).await?;
        let mut record = [0; 6];
        socket.read_exact(&mut record).await?;
        ensure!(
            &record == b"ROON\x01\x80",
            "Core refused native broker handshake"
        );
        socket.write_all(b"ROON\x01\x02").await?;
        socket.read_exact(&mut record).await?;
        ensure!(&record == b"ROON\x01\x82", "Core refused native session");
        let mut session_id = [0; 16];
        socket.read_exact(&mut session_id).await?;

        let mut this = Self {
            socket,
            input: Vec::with_capacity(8192),
            consumed: 0,
            control: Cursor::default(),
            last_id: 1, // ConnectRequest is SENDMSG with request ID 1
            ping_due: Instant::now() + KEEPALIVE,
            ping_id: None,
            answered: false,
            missed: 0,
            usable: true,
        };
        this.write_frame(7 | REPLY_OR_FINAL, Some(1), &connect_body(&client))
            .await?;
        // SENDMSG can open a subscription: the Core sends a complete ConnectResponse
        // in a non-final frame, then keeps ID 1 open for broker notifications. Don't
        // wait for it to close or consume the next frame coalesced in the same read.
        let mut size = 0;
        loop {
            let (kind, body) = this.read_frame().await?;
            let Kind::Reply { id: 1, last } = kind else {
                anyhow::bail!("unexpected native ConnectResponse");
            };
            size = reply_len(size, body.len())?;
            let message = &this.input[body];
            if last || (message.starts_with(CONNECT_RESPONSE) && message.ends_with(&[5, 3, 5, 3])) {
                break;
            }
        }
        this.ping_due = Instant::now();
        this.maintain().await?;
        Ok(this)
    }

    fn new_id(&mut self) -> Result<u32> {
        // Never recycle an ID on a live connection.
        ensure!(self.last_id < 0x7fff_ffff, "native request IDs exhausted");
        self.last_id += 1;
        Ok(self.last_id)
    }

    async fn write_frame(&mut self, flags: u8, id: Option<u32>, body: &[u8]) -> Result<()> {
        ensure!(
            body.len() <= MAX_BODY,
            "outgoing native frame exceeds 32 MiB"
        );
        self.socket
            .write_all(&header(flags, id, body.len()))
            .await?;
        self.socket.write_all(body).await?;
        Ok(())
    }

    async fn flush_control(&mut self) -> Result<()> {
        self.socket.write_all_buf(&mut self.control).await?;
        Ok(())
    }

    async fn maintain(&mut self) -> Result<()> {
        self.flush_control().await?;
        if Instant::now() >= self.ping_due {
            // Like Rouen's link, only infer a dead peer from missing replies
            // if this Core has previously demonstrated it answers pings.
            if self.ping_id.is_some() && self.answered {
                self.missed += 1;
                ensure!(self.missed < 3, "Core stopped answering native keepalives");
            }
            let id = self.new_id()?;
            self.ping_id = Some(id);
            self.ping_due = Instant::now() + KEEPALIVE;
            self.control = Cursor::new(header(PING | REPLY_OR_FINAL, Some(id), 0));
            self.flush_control().await?;
        }
        Ok(())
    }

    // The only await here is cancellation-safe. Progress lives on the socket
    // owner, never in a future dropped at a pump deadline or keepalive tick.
    async fn read_frame(&mut self) -> Result<(Kind, Range<usize>)> {
        loop {
            if let Some((kind, body)) = parse(&self.input[self.consumed..])? {
                let start = self.consumed + body.start;
                self.consumed += body.end;
                return Ok((kind, start..self.consumed));
            }
            if self.consumed != 0 {
                self.input.drain(..self.consumed);
                self.consumed = 0;
            }
            if self.input.len() == self.input.capacity() {
                let room = MAX_BODY + MAX_HEADER - self.input.len();
                self.input.try_reserve_exact(room.min(self.input.len()))?;
            }
            ensure!(
                self.socket.read_buf(&mut self.input).await? != 0,
                "native Core closed the connection"
            );
        }
    }

    /// Deliver a push synchronously before queuing its ACK. Only the response
    /// belonging to the caller is eligible to contribute bytes to its reply.
    async fn receive(
        &mut self,
        graph: &mut Graph,
        waiting: Option<(u32, &mut Vec<u8>)>,
    ) -> Result<bool> {
        let (kind, body) = loop {
            self.maintain().await?;
            if let Ok(frame) = timeout_at(self.ping_due, self.read_frame()).await {
                break frame?;
            }
        };
        match kind {
            Kind::Push { cmd, ack } => {
                // A synchronization marker ends a batch of pushes. Its requested
                // ACK, like a ping's, must follow all preceding graph updates.
                match cmd {
                    PING => {}
                    SYNC => ensure!(body.is_empty(), "unexpected native sync payload"),
                    _ => graph.ingest(cmd, &self.input[body])?,
                }
                if ack.is_some() {
                    self.control = Cursor::new(header(RESPONSE | REPLY_OR_FINAL, ack, 0));
                }
            }
            Kind::Reply { id, last } => {
                if self.ping_id == Some(id) {
                    self.ping_id = None;
                    self.answered = true;
                    self.missed = 0;
                } else if let Some((expected, reply)) = waiting {
                    if id == expected {
                        reply_len(reply.len(), body.len())?;
                        reply.extend_from_slice(&self.input[body]);
                        return Ok(last);
                    }
                }
            }
        }
        Ok(false)
    }

    // A partially sent or unanswered application call is not resumable. Only
    // restore usability after the entire operation succeeds, never on cancel.
    async fn begin(&mut self) -> Result<()> {
        ensure!(self.usable, "native session is no longer usable");
        self.usable = false;
        self.maintain().await
    }

    pub(super) async fn request(
        &mut self,
        cmd: u8,
        body: &[u8],
        graph: &mut Graph,
    ) -> Result<Vec<u8>> {
        ensure!(matches!(cmd, 2 | 3), "expected GETSVC or CALL");
        self.begin().await?;
        let id = self.new_id()?;
        self.write_frame(cmd | REPLY_OR_FINAL, Some(id), body)
            .await?;
        let mut reply = Vec::new();
        while !self.receive(graph, Some((id, &mut reply))).await? {}
        self.usable = true;
        Ok(reply)
    }

    /// No callback: CALL (Dispose/ReleasePage), GCOBJS, DEFTYPE or DEFMETHOD.
    pub(super) async fn send(&mut self, cmd: u8, body: &[u8]) -> Result<()> {
        ensure!(matches!(cmd, 3..=6), "invalid no-reply command");
        self.begin().await?;
        self.write_frame(cmd, None, body).await?;
        self.usable = true;
        Ok(())
    }

    pub(super) async fn pump_until(
        &mut self,
        deadline: Instant,
        graph: &mut Graph,
    ) -> Result<bool> {
        ensure!(self.usable, "native session is no longer usable");
        if deadline <= Instant::now() {
            return Ok(false);
        }
        let result = timeout_at(deadline, self.receive(graph, None)).await;
        let Ok(frame) = result else { return Ok(false) };
        if let Err(e) = frame {
            self.usable = false;
            return Err(e);
        }
        // A frame was consumed, even if its ACK needs the next poll to finish.
        if let Ok(Err(e)) = timeout_at(deadline, self.flush_control()).await {
            self.usable = false;
            return Err(e);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{duplex, DuplexStream};

    const SERVER: [u8; 16] = [0xa1; 16];
    const CLIENT: [u8; 16] = [0x12; 16];
    const ACCEPT: &[u8] = b"ROON\x01\x80ROON\x01\x82abcdefghijklmnop";
    const OPEN_BYTES: usize = 38 + 6 + 235 + 3; // hello, session, SENDMSG, first ping
    const TICK: Duration = Duration::from_millis(50);

    async fn pair(capacity: usize, tail: &[u8]) -> Result<(Transport<DuplexStream>, DuplexStream)> {
        let (client, mut core) = duplex(capacity);
        core.write_all(ACCEPT).await?;
        core.write_all(b"\x80\x01\x01o\xc0\x01\x01k").await?;
        core.write_all(tail).await?;
        let transport = timeout(TICK, Transport::handshake(client, SERVER, CLIENT)).await??;
        Ok((transport, core))
    }

    async fn sent(mut core: DuplexStream) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        core.read_to_end(&mut out).await?;
        Ok(out)
    }

    #[tokio::test(start_paused = true)]
    async fn exact_broker_exchange_preserves_coalesced_server_ping() -> Result<()> {
        let (mut t, core) = pair(512, &[0x41, 9, 0]).await?;
        assert!(
            t.pump_until(Instant::now() + TICK, &mut Graph::default())
                .await?
        );
        drop(t);
        // Rouen wire vector with the same broker ID as the hello and our name.
        let mut expected = b"ROON\x01\x04".to_vec();
        expected.extend(SERVER);
        expected.extend(CLIENT);
        expected.extend_from_slice(b"ROON\x01\x02");
        expected.extend(hex::decode(concat!(
            "470181670000000100012c536f6f6c6f6f732e4d73672e446973747269627574656442726f6b65722e436f6e6e65637452657175657374",
            "24840e436c69656e7442726f6b6572496412121212121212121212121212121212",
            "228110436c69656e7442726f6b65724e616d65000000085548432d526f6f6e",
            "1b810f50726f746f636f6c56657273696f6e000000023238",
            "3e810c50726f746f636f6c48617368000000286161656464323265326536653435323233316537346464333039666662396432376139373531656420",
            "810c436c69656e744272616e63680000000a70726f64756374696f6e05030503"
        ))?);
        expected.extend([0x41, 2, 0, 0xc0, 9, 0]);
        assert_eq!(sent(core).await?, expected);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn open_broker_stream_allows_root_service_and_acknowledges_sync() -> Result<()> {
        let (client, mut core) = duplex(512);
        core.write_all(ACCEPT).await?;
        // ConnectResponse and the next broker notification share a request ID.
        // Neither ends the subscription. The root service has its own final reply.
        core.write_all(b"\x80\x01\x38\x00\x00\x00\x01\x00\x01\x2d")
            .await?;
        core.write_all(b"Sooloos.Msg.DistributedBroker.ConnectResponse\x05\x03\x05\x03")
            .await?;
        core.write_all(&[0x80, 1, 2, 5, 3, 0xc0, 2, 0, 0x46, 1, 0, 0xc0, 3, 2, 0, 2])
            .await?;
        let mut transport = timeout(TICK, Transport::handshake(client, SERVER, CLIENT)).await??;
        let mut graph = Graph::default();
        let reply = timeout(TICK, transport.request(2, &[7; 16], &mut graph)).await??;
        assert_eq!(reply, [0, 2]);
        drop(transport);
        let bytes = sent(core).await?;
        assert_eq!(&bytes[OPEN_BYTES + 3 + 16..], &[0xc0, 1, 0]);
        Ok(())
    }

    #[tokio::test]
    async fn rejects_refused_truncated_or_unrelated_handshake() -> Result<()> {
        for records in [
            b"ROON\x01\x81".as_slice(),
            b"ROON\x02\x80",
            b"ROON\x01\x80ROON\x01\x82short",
            b"ROON\x01\x80ROON\x01\x82abcdefghijklmnop\xc0\x02\x00",
        ] {
            let (client, mut core) = duplex(512);
            core.write_all(records).await?;
            core.shutdown().await?;
            assert!(Transport::handshake(client, SERVER, CLIENT).await.is_err());
        }
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn joins_only_matching_chunks_and_handles_pushes_while_waiting() -> Result<()> {
        let (mut t, mut core) = pair(512, &[]).await?;
        let mut graph = Graph::default();
        t.send(6, &[0xab]).await?;
        core.write_all(&[
            0x80, 3, 2, 4, 5, // first fragment
            0xc0, 2, 0, // initial keepalive reply
            0x41, 9, 0, // ping requiring ACK
            0x47, 10, 4, 1, 1, b'T', 0, // acknowledged DEFTYPE
            3, 3, 77, 1, 0, // PUSHOBJ, no ACK
            0xc0, 1, 1, 99, // stale response
        ])
        .await?;
        let server = async {
            tokio::time::sleep(Duration::from_secs(11)).await;
            core.write_all(&[0xc0, 4, 0, 0xc0, 3, 1, 6]).await
        };
        let (reply, write) = tokio::join!(
            timeout(Duration::from_secs(12), t.request(3, &[0xab], &mut graph)),
            server
        );
        write?;
        assert_eq!(reply??, [4, 5, 6]);
        assert_eq!(graph.get(77).context("missing pushed object")?.kind, "T");
        t.send(3, &[0xff]).await?;
        drop(t);
        assert_eq!(
            &sent(core).await?[OPEN_BYTES..],
            &[6, 1, 0xab, 0x43, 3, 1, 0xab, 0xc0, 9, 0, 0xc0, 10, 0, 0x41, 4, 0, 3, 1, 0xff,]
        );
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn idle_timeouts_preserve_partial_id_length_and_body_across_keepalive() -> Result<()> {
        let (mut t, mut core) = pair(512, &[]).await?;
        let mut graph = Graph::default();
        // DEFTYPE with request id 300, body length 128, name length 125.
        for part in [&[0x47, 0x82][..], &[0x2c, 0x81], &[0, 1, 125, b'T']] {
            core.write_all(part).await?;
            assert!(!t.pump_until(Instant::now() + TICK, &mut graph).await?);
        }
        assert!(!t.pump_until(Instant::now() + KEEPALIVE, &mut graph).await?);
        assert!(graph.types.is_empty());
        core.write_all(&[b'T'; 124]).await?;
        core.write_all(&[0, 0x41, 7, 0]).await?;
        assert!(t.pump_until(Instant::now() + TICK, &mut graph).await?);
        assert_eq!(graph.types[&1].name, "T".repeat(125));
        // The next ping is a separate frame: no ACK yet.
        drop(t);
        assert_eq!(
            &sent(core).await?[OPEN_BYTES..],
            &[0x41, 3, 0, 0xc0, 0x82, 0x2c, 0]
        );
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn blocked_ack_resumes_before_next_send_without_repeating_prefix() -> Result<()> {
        let (mut t, mut core) = pair(OPEN_BYTES + 1, &[0x41, 9, 0]).await?;
        assert!(
            t.pump_until(Instant::now() + TICK, &mut Graph::default())
                .await?
        );
        let mut first = [0; OPEN_BYTES + 1];
        timeout(TICK, core.read_exact(&mut first)).await??;
        assert_eq!(first[OPEN_BYTES], 0xc0);
        t.send(4, &[2]).await?;
        drop(t);
        assert_eq!(sent(core).await?, [9, 0, 4, 1, 2]);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn cancelled_call_cannot_be_reused_even_if_reply_arrives() -> Result<()> {
        let (mut t, mut core) = pair(512, &[]).await?;
        let mut graph = Graph::default();
        assert!(timeout(TICK, t.request(2, &[3; 16], &mut graph))
            .await
            .is_err());
        core.write_all(&[0xc0, 3, 1, 0]).await?;
        assert!(t.send(3, &[1]).await.is_err());
        assert!(t.request(3, &[2], &mut graph).await.is_err());
        drop(t);
        let mut expected = vec![0x42, 3, 16];
        expected.extend([3; 16]);
        assert_eq!(&sent(core).await?[OPEN_BYTES..], expected);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn malformed_header_is_terminal_before_any_body_is_buffered() -> Result<()> {
        for bad in [
            &[3, 0x90, 0x80, 0x80, 1][..],         // 32 MiB + 1
            &[3, 0x90, 0x80, 0x80, 0x80, 0],       // u32 overflow
            &[0x41, 0x80, 0x80, 0x80, 0x80, 0x80], // unterminated ID
        ] {
            let (mut t, _core) = pair(512, bad).await?;
            let mut graph = Graph::default();
            assert!(t
                .pump_until(Instant::now() + TICK, &mut graph)
                .await
                .is_err());
            assert!(t.send(3, &[1]).await.is_err());
        }
        assert_eq!(reply_len(MAX_BODY - 1, 1)?, MAX_BODY);
        assert!(reply_len(MAX_BODY - 1, 2).is_err());
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn repeated_misses_after_an_answer_end_the_session() -> Result<()> {
        let (mut t, _core) = pair(512, &[0xc0, 2, 0]).await?;
        let mut graph = Graph::default();
        assert!(t.pump_until(Instant::now() + TICK, &mut graph).await?);
        assert!(
            !t.pump_until(Instant::now() + Duration::from_secs(35), &mut graph)
                .await?
        );
        assert!(t
            .pump_until(Instant::now() + KEEPALIVE, &mut graph)
            .await
            .is_err());
        assert!(t.send(3, &[0]).await.is_err());
        Ok(())
    }
}
