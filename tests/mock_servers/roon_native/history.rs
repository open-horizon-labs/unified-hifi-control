//! One fresh Library query: Sam has no history, Alex replayed the same track.

use super::{define, number, read_frame};
use std::collections::HashMap;
use tokio::{io::AsyncWriteExt, net::TcpStream};

const QUERY: &str = "Sooloos.Broker.Api.Library::VirtualHistoryQuery(System.Sooid, Sooloos.Broker.Api.HistoryQueryCriteria, Sooloos.Broker.Api.VirtualQueryParameters, Base.ResultCallback<Sooloos.Broker.Api.VirtualHistoryPlayQuery>)";
const RETAIN: &str =
    "Sooloos.Broker.Api.VirtualHistoryPlayQuery::RetainPage(int, Base.ResultCallback)";
const RELEASE: &str =
    "Sooloos.Broker.Api.VirtualHistoryPlayQuery::ReleasePage(int, Base.ResultCallback)";
const DISPOSE: &str = "Sooloos.Broker.Api.VirtualHistoryPlayQuery::Dispose()";

pub(super) struct History {
    now: u64,
    profile: Option<String>,
    expected: Option<&'static str>,
}

impl History {
    pub(super) fn new(now: u64) -> Self {
        Self {
            now,
            profile: None,
            expected: Some(QUERY),
        }
    }

    pub(super) fn finish(self) -> Option<String> {
        if self.profile.is_some() {
            assert_eq!(self.expected, None, "incomplete query lifecycle");
        }
        self.profile
    }

    pub(super) async fn serve(&mut self, peer: &mut TcpStream) -> std::io::Result<()> {
        let mut methods = HashMap::new();
        let mut criteria = None;
        let mut params = None;
        loop {
            let (cmd, rid, body) = read_frame(peer).await?;
            match cmd {
                1 => peer.write_all(&[0xc0, rid, 0]).await?,
                4 => continue, // release object references
                5 => {
                    let (id, name, fields) = declaration(&body);
                    match name {
                        "Sooloos.Broker.Api.HistoryQueryCriteria" => {
                            assert_eq!(fields, [0]);
                            criteria = Some(id);
                        }
                        "Sooloos.Broker.Api.VirtualQueryParameters" => {
                            let (_, field, rest) = declaration(fields);
                            assert_eq!(
                                field,
                                "int Sooloos.Broker.Api.VirtualQueryParameters::PageSize"
                            );
                            assert_eq!(rest[0], 0);
                            params = Some(id);
                        }
                        _ => panic!("unexpected history type: {name}"),
                    }
                }
                6 => {
                    let (id, name, rest) = declaration(&body);
                    assert!(rest.is_empty());
                    let signature = [QUERY, RETAIN, RELEASE, DISPOSE]
                        .into_iter()
                        .find(|&s| s == name)
                        .unwrap_or_else(|| panic!("unexpected history method: {name}"));
                    assert!(methods.insert(id, signature).is_none());
                }
                3 => {
                    let method = methods[&body[1]];
                    assert_eq!(Some(method), self.expected);
                    match method {
                        QUERY => {
                            let [2, _, 2, a, b, 1, c, 1, 0, 1, p, len, 1, size @ .., 0] =
                                body.as_slice()
                            else {
                                panic!("invalid Library query arguments: {body:?}");
                            };
                            assert_eq!(Some(*c), criteria);
                            assert_eq!(Some(*p), params);
                            assert_eq!(usize::from(*len), size.len() + 2);
                            assert!(matches!(size, [2..=127] | [128..=255, .., 0..=127]));
                            let count = match [*a, *b] {
                                [0x11, 0x22] => 0,
                                [0x33, 0x44] => 2,
                                _ => panic!("query for unknown profile"),
                            };
                            self.profile = Some(hex::encode([*a, *b]));
                            self.expected = Some(if count == 0 { DISPOSE } else { RETAIN });
                            let mut out = Vec::new();
                            define(
                                &mut out,
                                10,
                                "VirtualHistoryPlayQuery",
                                &[("int VirtualHistoryPlayQuery::Count", 0)],
                            );
                            out.extend([3, 5, 10, 10, 1, count, 0]);
                            out.extend([0xc0, rid, 2, 0, 10]);
                            peer.write_all(&out).await?;
                        }
                        RETAIN => {
                            assert_eq!(&body[2..], [0]);
                            self.expected = Some(RELEASE);
                            let mut out = vec![0xc0, rid, 1, 0];
                            page(&mut out, self.now);
                            peer.write_all(&out).await?;
                        }
                        RELEASE => {
                            assert_eq!(&body[2..], [0]);
                            self.expected = Some(DISPOSE);
                        }
                        DISPOSE => {
                            assert_eq!(body.len(), 2);
                            self.expected = None;
                        }
                        _ => unreachable!(),
                    }
                    if method != QUERY {
                        assert_eq!(body[0], 10, "incorrect query target");
                    }
                }
                _ => panic!("unexpected history command: {cmd}"),
            }
        }
    }
}

// Client-local IDs are small. The query signature needs a two-byte length.
fn declaration(body: &[u8]) -> (u8, &str, &[u8]) {
    let (len, bytes) = if body[1] < 128 {
        (usize::from(body[1]), &body[2..])
    } else {
        (
            usize::from(body[1] & 127) * 128 + usize::from(body[2]),
            &body[3..],
        )
    };
    let (name, rest) = bytes.split_at(len);
    (body[0], std::str::from_utf8(name).unwrap(), rest)
}

fn push(out: &mut Vec<u8>, body: &[u8]) {
    out.push(3);
    number(out, body.len() as u64);
    out.extend_from_slice(body);
}

fn page(out: &mut Vec<u8>, now: u64) {
    define(
        out,
        11,
        "Album",
        &[("Album::Title", 20), ("Album::PerformedBy", 20)],
    );
    define(
        out,
        12,
        "Track",
        &[
            ("Track::Title", 20),
            ("Track::Album", 23),
            ("Track::LengthSeconds", 0),
        ],
    );
    define(out, 13, "TrackLink", &[("TrackLink::TrackId", 1)]);
    define(
        out,
        14,
        "HistoryPlay",
        &[
            ("HistoryPlay::HistoryPlayId", 1),
            ("HistoryPlay::Time", 8),
            ("HistoryPlay::Track", 23),
            ("HistoryPlay::SecondsPlayed", 0),
            ("HistoryPlay::TrackBase", 23),
        ],
    );
    // Oldest first, before either display reference is hydrated. DateTime has the UTC bit set.
    for (oid, id, age, seconds) in [(14, 101, 3600, 30), (15, 102, 60, 60)] {
        let mut play = vec![oid, 14, 1, id, 2];
        let ticks = 621_355_968_000_000_000 + (now - age) * 10_000_000;
        number(&mut play, ticks | (1 << 62));
        play.extend([3, 12, 4, seconds, 5, 1, 13, 3, 1, 42, 0, 0]);
        push(out, &play);
    }
    push(out, b"\x0c\x0c\x01\x0aBlue Train\x02\x0b\x03\x3c\x00");
    push(out, b"\x0b\x0b\x01\x0aBlue Train\x02\x0dJohn Coltrane\x00");
}
