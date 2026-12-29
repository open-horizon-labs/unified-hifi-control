//! Independent remoting peer. Never implemented in terms of the adapter's encoder.

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

#[path = "roon_native/history.rs"]
mod history;

async fn read_number(peer: &mut TcpStream) -> std::io::Result<u32> {
    let mut n = 0;
    loop {
        let b = peer.read_u8().await?;
        n = n << 7 | u32::from(b & 127);
        if b < 128 {
            return Ok(n);
        }
    }
}

pub(super) async fn read_frame(peer: &mut TcpStream) -> std::io::Result<(u8, u8, Vec<u8>)> {
    let header = peer.read_u8().await?;
    let id = if header & 0xc0 != 0 {
        read_number(peer).await? as u8
    } else {
        0
    };
    let len = read_number(peer).await? as usize;
    // TrackQueryCriteria's inline type declaration is larger than a typical call.
    let limit = if header & 63 == 5 { 64 * 1024 } else { 8192 };
    assert!(len <= limit, "oversized frame {header}: {len} bytes");
    let mut body = vec![0; len];
    peer.read_exact(&mut body).await?;
    Ok((header & 63, id, body))
}

pub(super) fn number(out: &mut Vec<u8>, n: u64) {
    let mut shift = n.max(1).ilog2() / 7 * 7;
    while shift > 0 {
        out.push((n >> shift) as u8 | 0x80);
        shift -= 7;
    }
    out.push(n as u8 & 0x7f);
}

pub(super) fn define(out: &mut Vec<u8>, id: u8, name: &str, fields: &[(&str, u8)]) {
    let mut body = vec![id, name.len() as u8];
    body.extend_from_slice(name.as_bytes());
    body.push(fields.len() as u8);
    for &(member, kind) in fields {
        body.push(member.len() as u8);
        body.extend_from_slice(member.as_bytes());
        body.push(kind);
    }
    out.push(7);
    number(out, body.len() as u64);
    out.extend(body);
}

pub(super) fn inventory(out: &mut Vec<u8>, delayed: bool) {
    define(out, 2, "Library", &[]);
    define(
        out,
        3,
        "Profile",
        &[
            ("System.Sooid Profile::ProfileId", 4),
            ("string Profile::Name", 20),
            ("string Profile::ScrobblerToken", 20),
        ],
    );
    define(
        out,
        4,
        "Zone",
        &[
            ("System.Sooid Zone::ZoneId", 4),
            ("string Zone::Name", 20),
            ("bool Zone::IsPauseAllowed", 2),
            ("int Zone::State", 0),
            ("bool Zone::IsSleepTimerEnabled", 2),
            ("int Zone::SleepTimerDurationMinutes", 0),
            ("System.DateTime Zone::SleepTimerExpiration", 8),
            ("int Zone::CrossFade", 0),
            ("Zone::Queue", 23),
            ("Zone::NowPlaying", 23),
        ],
    );
    define(
        out,
        5,
        "Transport",
        &[("Transport::Zones", 23), ("Transport::Endpoints", 23)],
    );
    define(out, 6, "DataList<Zone>", &[]);
    define(out, 7, "DataList<Endpoint>", &[]);
    define(
        out,
        8,
        "Endpoint",
        &[
            ("Endpoint::EndpointId", 4),
            ("Endpoint::Zone", 23),
            ("Endpoint::IsAvailable", 2),
            ("Endpoint::Name", 20),
        ],
    );
    out.extend([3, 3, 2, 2, 0]);
    out.extend_from_slice(b"\x03\x11\x03\x03\x01\x02\x11\x22\x02\x03Sam\x03\x03key\x00");
    // Playing (default state) zone af, with one available output be.
    out.extend_from_slice(b"\x03\x0e\x04\x04\x01\x01\xaf\x02\x04Desk\x03\x01\x00");
    if !delayed {
        out.extend_from_slice(ENDPOINT);
    }
    out.extend([3, 4, 6, 6, 1, 4]); // Zones = [4]
    out.extend([3, 4, 7, 7, 1, 8]); // Endpoints = [8]
    out.extend([3, 7, 5, 5, 1, 6, 2, 7, 0]); // Transport
}

const ENDPOINT: &[u8] = b"\x03\x10\x08\x08\x01\x01\xbe\x02\x04\x03\x01\x04\x04Desk\x00";

pub(super) async fn handshake(peer: &mut TcpStream) -> std::io::Result<()> {
    let mut hello = [0; 38];
    peer.read_exact(&mut hello).await?;
    assert_eq!(&hello[..6], b"ROON\x01\x04");
    assert_eq!(&hello[6..22], &[17; 16]);
    peer.write_all(b"ROON\x01\x80").await?;
    peer.read_exact(&mut hello[..6]).await?;
    assert_eq!(&hello[..6], b"ROON\x01\x02");
    peer.write_all(b"ROON\x01\x82").await?;
    peer.write_all(&[5; 16]).await?;
    let (cmd, rid, _) = read_frame(peer).await?;
    assert_eq!(cmd, 7);
    peer.write_all(&[0xc0, rid, 0]).await
}

async fn native_peer(
    mut peer: TcpStream,
    pauses: &mut usize,
    delayed: bool,
    history: Option<&mut history::History>,
) -> std::io::Result<()> {
    handshake(&mut peer).await?;
    let mut pause_method = None;
    let mut sleep_method = None;
    let mut fade_method = None;
    let mut expiry = 5_250_969_802_705_036_672;
    loop {
        let (cmd, id, body) = read_frame(&mut peer).await?;
        match cmd {
            1 => peer.write_all(&[0xc0, id, 0]).await?,
            2 => {
                assert_eq!(hex::encode(body), "bcd36e8478a3e111b2725b4a6188709b");
                let mut out = Vec::new();
                inventory(&mut out, delayed);
                if history.is_some() {
                    // Alex follows Sam; a client selecting the first profile gets no plays.
                    out.extend_from_slice(b"\x03\x0d\x09\x03\x01\x02\x33\x44\x02\x04Alex\x00");
                }
                out.extend([0xc0, id, 2, 0, 2]);
                peer.write_all(&out).await?;
                if let Some(history) = history {
                    return history.serve(&mut peer).await;
                }
                if delayed {
                    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
                    peer.write_all(ENDPOINT).await?;
                }
            }
            6 if &body[2..] == b"Sooloos.Broker.Api.Zone::SetCrossFade(int)" => {
                fade_method = Some(body[0]);
            }
            3 if Some(body[1]) == fade_method => {
                assert!(matches!(body.as_slice(), [4, _, 0..=30]));
                peer.write_all(&[5, 5, 4, 4, 8, body[2], 0]).await?;
            }
            6 if &body[2..]
                == b"Sooloos.Broker.Api.Zone::SetSleepTimer(bool?, int?, Base.ResultCallback)" =>
            {
                sleep_method = Some(body[0]);
            }
            6 => {
                assert_eq!(&body[2..], b"Sooloos.Broker.Api.Zone::Pause()");
                pause_method = Some(body[0]);
            }
            3 if Some(body[1]) == sleep_method => {
                assert_eq!(body[0], 4);
                // A callback alone is not confirmation: follow it with the zone delta.
                peer.write_all(&[0xc0, id, 1, 0]).await?;
                let mut update = vec![4, 4, 5];
                match &body[2..] {
                    [0, 0] => update.push(0), // preserve the last duration
                    [1, 1, minutes @ 1..=127] => {
                        update.extend([1, 6, *minutes, 7]);
                        number(&mut update, expiry);
                        expiry += 10_000_000;
                    }
                    args => panic!("unexpected timer arguments: {args:?}"),
                }
                update.push(0);
                peer.write_all(&[5, update.len() as u8]).await?;
                peer.write_all(&update).await?;
            }
            3 => {
                assert_eq!(body, [4, pause_method.expect("undeclared Zone::Pause")]);
                *pauses += 1;
                // No RPC reply: push a sparse State=Paused update for zone 4.
                peer.write_all(&[5, 5, 4, 4, 4, 2, 0]).await?;
            }
            _ => panic!("unexpected native command: {cmd}"),
        }
    }
}

/// Serve until the engine retires the session and count actual wire writes.
pub(super) async fn serve(peer: TcpStream) -> usize {
    serve_with_delay(peer, false).await
}

pub(super) async fn serve_with_delay(peer: TcpStream, delayed: bool) -> usize {
    serve_peer(peer, delayed, None).await
}

/// Return the queried profile, or None if the client disconnected without querying.
pub(super) async fn serve_history(peer: TcpStream, now: u64) -> Option<String> {
    let mut history = history::History::new(now);
    assert_eq!(serve_peer(peer, false, Some(&mut history)).await, 0);
    history.finish()
}

async fn serve_peer(
    peer: TcpStream,
    delayed: bool,
    history: Option<&mut history::History>,
) -> usize {
    let mut pauses = 0;
    let err = native_peer(peer, &mut pauses, delayed, history)
        .await
        .unwrap_err();
    assert!(matches!(
        err.kind(),
        std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
    ));
    pauses
}
