//! A native page contains 100 rows even when the caller projects only four.

use super::{define, number};
use std::collections::HashSet;

const QUERY: &str = "Sooloos.Broker.Api.Library::VirtualTrackQuery(System.Sooid, Sooloos.Broker.Api.TrackQueryCriteria, Sooloos.Broker.Api.VirtualQueryParameters, Base.ResultCallback<Sooloos.Broker.Api.VirtualTrackLiteQuery>)";
const RETAIN: &str =
    "Sooloos.Broker.Api.VirtualTrackLiteQuery::RetainPage(int, Base.ResultCallback)";
const RELEASE: &str =
    "Sooloos.Broker.Api.VirtualTrackLiteQuery::ReleasePage(int, Base.ResultCallback)";
const DISPOSE: &str = "Sooloos.Broker.Api.VirtualTrackLiteQuery::Dispose()";

const QUERY_OID: u8 = 50;
const FIRST_TRACK: u64 = 1000;
const PAGE_SIZE: u64 = 100;
const TOTAL: u64 = 10_000;

#[derive(Default)]
pub(crate) struct Catalog {
    held: HashSet<u64>,
    pages: usize,
    retained_page: Option<u8>,
    declared: bool,
}

impl Catalog {
    pub fn held(&self) -> usize {
        self.held.len()
    }

    pub fn pages(&self) -> usize {
        self.pages
    }

    pub fn call(&mut self, out: &mut Vec<u8>, signature: &str, rid: u8, body: &[u8]) {
        match signature {
            QUERY => {
                // Library, profile 1122, inline criteria, inline parameters (PageSize=100).
                assert!(matches!(
                    body,
                    [2, _, 2, 0x11, 0x22, 1, _, .., 1, _, 3, 1, 100, 0]
                ));
                if !self.declared {
                    define(out, 30, "VirtualTrackLiteQuery", &[("Count", 0)]);
                    define(out, 31, "TrackLite", &[("Title", 20), ("TrackId", 1)]);
                    define(out, 32, "VirtualQueryElement<TrackLite>", &[("Data", 23)]);
                    self.declared = true;
                }
                out.extend([3, 6, QUERY_OID, 30, 1]);
                number(out, TOTAL);
                out.extend([0, 0xc0, rid, 2, 0, QUERY_OID]);
            }
            RETAIN => {
                let &[QUERY_OID, _, page] = body else {
                    panic!("invalid RetainPage: {body:?}");
                };
                assert!(self.retained_page.replace(page).is_none());
                self.pages += 1;
                let start = u64::from(page) * PAGE_SIZE;
                // The callback may arrive as soon as the four requested rows
                // are ready. The remaining page can still be in the socket.
                let split = if page == 2 {
                    start + 4
                } else {
                    start + PAGE_SIZE
                };
                self.rows(out, start..split);
                out.extend([0xc0, rid, 1, 0]);
                self.rows(out, split..start + PAGE_SIZE);
            }
            RELEASE => {
                let page = self.retained_page.take().expect("unretained page");
                assert_eq!(&body[2..], [page]);
                assert_eq!(body[0], QUERY_OID);
            }
            DISPOSE => {
                assert!(matches!(body, [QUERY_OID, _]));
                assert!(self.retained_page.is_none());
            }
            _ => panic!("unexpected catalog method: {signature}"),
        }
    }

    fn rows(&mut self, out: &mut Vec<u8>, range: std::ops::Range<u64>) {
        assert!(range.end <= TOTAL);
        let mut body = Vec::with_capacity(32);
        for index in range {
            let oid = FIRST_TRACK + index;
            // Repeated pages can refer to previously sent tracks through Data.
            // Only a GC of that track requires a fresh copy of its fields.
            number(&mut body, oid + TOTAL);
            body.extend([32, 1]);
            number(&mut body, oid);
            push(out, &mut body);
            if self.held.insert(oid) {
                let id = index + 1;
                let title = format!("Track {id}");
                number(&mut body, oid);
                body.extend([31, 1]);
                number(&mut body, title.len() as u64);
                body.extend_from_slice(title.as_bytes());
                body.push(2);
                number(&mut body, id);
                push(out, &mut body);
            }
        }
    }

    // ReleasePage and Dispose do not imply GC of the referenced TrackLite.
    pub fn gc(&mut self, mut body: &[u8]) {
        let count = take_number(&mut body);
        for _ in 0..count {
            self.held.remove(&take_number(&mut body));
        }
        assert!(body.is_empty(), "trailing GCOBJS data");
    }
}

fn push(out: &mut Vec<u8>, body: &mut Vec<u8>) {
    body.push(0);
    out.push(3);
    number(out, body.len() as u64);
    out.extend_from_slice(body);
    body.clear();
}

fn take_number(body: &mut &[u8]) -> u64 {
    let mut n = 0;
    loop {
        let (&b, rest) = body.split_first().expect("truncated GCOBJS");
        *body = rest;
        n = n << 7 | u64::from(b & 127);
        if b < 128 {
            return n;
        }
    }
}
