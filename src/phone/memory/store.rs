//! Private, atomic persistence for the local journal. The file holds listening evidence
//! only (no provider reference, URL or credential) and is readable by its owner alone.
use super::journal::{clean, Event, Feedback, Recording, Source};
use serde::{ser::SerializeSeq as _, Serialize, Serializer};
use serde_json::Value;
use std::{
    io::{self, BufRead as _, BufReader, BufWriter, Write as _},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Mutex,
    },
};

const VERSION: u64 = 1;
pub(super) const FILE: &str = "dj-journal.json";

pub(super) struct Store {
    path: PathBuf,
    /// Highest revision on disk, so a slow older writer can never replace a newer file.
    written: Mutex<Written>,
    /// Writing would destroy an existing file this build couldn't read.
    locked: AtomicBool,
}

#[derive(Default)]
struct Written {
    revision: u64,
    durable: bool,
}

static TEMPORARY: AtomicU64 = AtomicU64::new(0);

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Record<'a> {
    started_at: i64,
    #[serde(rename = "roomID")]
    room: &'a str,
    title: &'a str,
    artist: &'a str,
    album: Option<&'a str>,
    genre: Option<&'a str>,
    observed_seconds: u64,
    feedback: Option<&'static str>,
}

struct Records<I>(I);

impl<'a, I: Clone + Iterator<Item = &'a Event>> Serialize for Records<I> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(None)?;
        for e in self
            .0
            .clone()
            .filter(|e| e.source == Source::Local && e.evidence())
        {
            if let Some(started_at) = e.started_at {
                seq.serialize_element(&Record {
                    started_at,
                    room: &e.room,
                    title: &e.recording.title,
                    artist: &e.recording.artist,
                    album: e.recording.album.as_deref(),
                    genre: e.recording.genre.as_deref(),
                    observed_seconds: e.observed,
                    feedback: e.feedback.map(Feedback::name),
                })?;
            }
        }
        seq.end()
    }
}

fn encode<'a>(
    writer: impl io::Write,
    events: impl Clone + Iterator<Item = &'a Event>,
) -> io::Result<()> {
    #[derive(Serialize)]
    struct Document<I> {
        version: u64,
        events: I,
    }
    serde_json::to_writer(
        writer,
        &Document {
            version: VERSION,
            events: Records(events),
        },
    )
    .map_err(io::Error::from)
}

fn record(row: &Value) -> Option<Event> {
    let text = |name: &str| row[name].as_str();
    Some(Event {
        room: clean(text("roomID")?)?,
        started_at: Some(row["startedAt"].as_i64()?),
        recording: Recording::new(
            text("title")?,
            text("artist").unwrap_or_default(),
            text("album"),
            text("genre"),
        )?,
        feedback: match row.get("feedback") {
            None | Some(Value::Null) => None,
            Some(value) => Some(Feedback::parse(value.as_str()?)?),
        },
        observed: row["observedSeconds"].as_u64().unwrap_or(0),
        source: Source::Local,
    })
}

/// `None` when the document isn't one this build understands.
fn decode(reader: impl io::Read) -> Option<Vec<Event>> {
    #[derive(serde::Deserialize)]
    struct Document {
        version: u64,
        events: Vec<Row>,
    }
    struct Row(Option<Event>);
    impl<'de> serde::Deserialize<'de> for Row {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            let value = <Value as serde::Deserialize>::deserialize(deserializer)?;
            Ok(Self(record(&value)))
        }
    }
    let mut reader = BufReader::new(reader);
    loop {
        let bytes = reader.fill_buf().ok()?;
        if bytes.is_empty() {
            return None;
        }
        if let Some(first) = bytes.iter().find(|c| !c.is_ascii_whitespace()) {
            if *first != b'{' {
                return None;
            }
            break;
        }
        let consumed = bytes.len();
        reader.consume(consumed);
    }
    let Document { version, events } = serde_json::from_reader(reader).ok()?;
    // A single damaged row costs that row, not the rest of the history.
    (version == VERSION).then(|| events.into_iter().filter_map(|row| row.0).collect())
}

impl Store {
    pub(super) fn new(path: PathBuf) -> Self {
        Self {
            path,
            written: Mutex::default(),
            locked: AtomicBool::new(false),
        }
    }

    #[cfg(test)]
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    /// A missing file is an empty journal. Do not copy or move one we can't understand.
    pub(super) fn load(&self) -> Vec<Event> {
        let file = match std::fs::File::open(&self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Vec::new(),
            Err(error) => {
                tracing::warn!(%error, path = %self.path.display(), "Listening journal is unreadable; keeping it untouched");
                self.locked.store(true, Ordering::Relaxed);
                return Vec::new();
            }
        };
        if let Some(events) = decode(file) {
            return events;
        }
        tracing::warn!("Listening journal was not understood; keeping it untouched");
        self.locked.store(true, Ordering::Relaxed);
        Vec::new()
    }

    /// An explicit clear authorizes erasure even when we can't decode the old file.
    /// Call under the writer lane, with a snapshot taken after the clear.
    pub(super) fn allow_replacement_after_clear(&self) {
        self.locked.store(false, Ordering::Relaxed);
    }

    /// Returns whether this write advanced durability (`false`: already superseded or saved).
    pub(super) fn write<'a>(
        &self,
        revision: u64,
        events: impl Clone + Iterator<Item = &'a Event>,
    ) -> io::Result<bool> {
        self.write_and_sync(revision, events, sync_directory)
    }

    fn write_and_sync<'a>(
        &self,
        revision: u64,
        events: impl Clone + Iterator<Item = &'a Event>,
        sync: impl FnOnce(&Path) -> io::Result<()>,
    ) -> io::Result<bool> {
        if self.locked.load(Ordering::Relaxed) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the existing listening journal could not be read, so it was left untouched",
            ));
        }
        let mut written = self.written.lock().unwrap_or_else(|e| e.into_inner());
        if revision < written.revision || (revision == written.revision && written.durable) {
            return Ok(false);
        }
        let parent = directory(&self.path);
        if revision > written.revision {
            atomic_private_write(&self.path, parent, |file| encode(file, events))?;
            // Replacement already happened. Even if directory sync fails, no stale
            // revision may resurrect a vote or history the replacement just erased.
            *written = Written {
                revision,
                durable: false,
            };
        }
        sync(parent)?;
        written.durable = true;
        Ok(true)
    }
}

fn directory(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn sync_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    std::fs::File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn atomic_private_write(
    path: &Path,
    parent: &Path,
    write: impl FnOnce(&mut BufWriter<std::fs::File>) -> io::Result<()>,
) -> io::Result<()> {
    let mut directories = std::fs::DirBuilder::new();
    directories.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        directories.mode(0o700);
    }
    directories.create(parent)?;
    let temporary = path.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        TEMPORARY.fetch_add(1, Ordering::Relaxed)
    ));
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }

    // Only remove a temporary file we successfully created ourselves.
    let mut file = BufWriter::new(options.open(&temporary)?);
    let result = (|| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            file.get_ref()
                .set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        write(&mut file)?;
        file.flush()?;
        file.get_ref().sync_all()?;
        drop(file);
        std::fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn vote(title: &str, at: i64) -> Event {
        Event {
            room: "roon:desk".into(),
            started_at: Some(at),
            recording: Recording::new(title, "Player", Some("Record"), Some("Jazz")).unwrap(),
            feedback: Some(Feedback::Like),
            observed: 0,
            source: Source::Local,
        }
    }

    #[test]
    fn round_trips_only_local_evidence_with_no_provider_reference() {
        let mut aggregator = vote("Seen", 5);
        aggregator.source = Source::Aggregator;
        let mut bytes = Vec::new();
        encode(&mut bytes, [vote("Song", 10), aggregator].iter()).unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        assert!(!text.contains("Seen") && !text.contains("\"id\""));
        assert_eq!(decode(bytes.as_slice()).unwrap(), [vote("Song", 10)]);
    }

    #[test]
    fn one_damaged_row_does_not_cost_the_rest_and_unknown_documents_are_refused() {
        let good = json!({"startedAt": 1, "roomID": "r", "title": "T", "artist": "A", "observedSeconds": 3, "feedback": null});
        let document = json!({"version": 1, "events": [good, {"title": 4}, {"startedAt": 2, "roomID": "r", "title": "T", "feedback": "love"}]});
        assert_eq!(decode(document.to_string().as_bytes()).unwrap().len(), 1);
        assert!(decode(br#"{"version":2,"events":[]}"#.as_slice()).is_none());
        assert!(decode(b" [1,[]]".as_slice()).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn writes_are_private_atomic_and_never_roll_back() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("nested").join(FILE));
        assert!(store.load().is_empty());
        assert!(store.write(2, [vote("New", 2)].iter()).unwrap());
        assert!(!store.write(1, [vote("Old", 1)].iter()).unwrap());
        let mode = std::fs::metadata(store.path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        let reread = Store::new(store.path().to_owned()).load();
        assert_eq!(reread, [vote("New", 2)]);
        let leftovers = std::fs::read_dir(store.path().parent().unwrap())
            .unwrap()
            .count();
        assert_eq!(leftovers, 1);
    }

    #[test]
    fn an_unknown_file_is_not_overwritten_or_copied() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let unknown = br#"{"version":2,"events":[]}"#;
        std::fs::write(&path, unknown).unwrap();
        let store = Store::new(path.clone());
        assert!(store.load().is_empty());
        assert!(store.write(1, std::iter::empty()).is_err());
        assert_eq!(std::fs::read(path).unwrap(), unknown);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn unsynced_clear_cannot_be_rolled_back_by_an_older_writer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let store = Store::new(path.clone());
        assert!(store.write(1, [vote("Old", 1)].iter()).unwrap());
        assert!(store
            .write_and_sync(3, std::iter::empty(), |_| {
                Err(io::Error::other("simulated directory sync failure"))
            })
            .is_err());
        assert!(!store.write(2, [vote("Stale", 2)].iter()).unwrap());
        assert_eq!(
            std::fs::read(&path).unwrap(),
            br#"{"version":1,"events":[]}"#
        );
        assert!(store.write(3, std::iter::empty()).unwrap());
    }
}
