//! Test fixtures: a scratch directory, stores opened as files, note builders, and the two
//! halves of a session driven against each other over an in-memory pipe. Nothing here
//! touches a socket.
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use dulynoted_store::{Delete, Hlc, Note, Put, SetHandled, Status, Store};
use dulynoted_sync::session::{Report, Session};

/// A fixed wall clock: every store write takes its time from the caller, so the tests own it.
pub const EPOCH: i64 = 1_767_000_000_000;

/// Wide enough for the 1000-note page test to read every row in one go.
const ALL_ROWS: usize = 1_000_000;

static NEXT: AtomicU64 = AtomicU64::new(0);

/// A per-test directory under the system temp dir, removed on drop.
pub struct Scratch {
    pub path: PathBuf,
}

impl Scratch {
    pub fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "dulynoted-sync-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::remove_dir_all(&path).ok();
        fs::create_dir_all(&path).expect("scratch dir");
        Self { path }
    }

    /// A database path one directory deeper, so the store creates the parent (and the
    /// daemon's state directory is that new directory).
    pub fn db(&self) -> PathBuf {
        self.path.join("nested").join("notes.db")
    }

    pub fn at(&self, name: &str) -> PathBuf {
        self.path.join(name).join("notes.db")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.path).ok();
    }
}

pub fn open(path: &Path, node: &str) -> Store {
    Store::open(path, Some(node)).expect("open")
}

/// Write text under `id` with origin `cli`, created at `EPOCH`.
pub fn put(store: &mut Store, id: &str, text: &str, now: i64) -> Put {
    store.put(id, text, EPOCH, "cli", now).expect("put")
}

/// `put` that must create the note (the tests' default first write).
pub fn create(store: &mut Store, id: &str, text: &str, now: i64) {
    assert_eq!(put(store, id, text, now), Put::Created, "creating {id}");
}

pub fn delete(store: &mut Store, id: &str, now: i64) -> Delete {
    store.delete(id, "cli", now).expect("delete")
}

pub fn handle(store: &mut Store, id: &str, outcome: &str, now: i64) -> SetHandled {
    store
        .set_handled(id, Some(outcome), now)
        .expect("set_handled")
}

/// Every row the store holds, tombstones included, by id.
pub fn all(store: &Store) -> Vec<Note> {
    let (changes, _) = store.changes_since(0, ALL_ROWS).expect("changes_since");
    let mut notes: Vec<Note> = changes.into_iter().map(|change| change.note).collect();
    notes.sort_by(|a, b| a.id.cmp(&b.id));
    notes
}

/// Every live note, by id (tombstones are not in a listing).
pub fn live(store: &Store) -> Vec<Note> {
    let mut notes = store.list(Status::All, ALL_ROWS).expect("list");
    notes.sort_by(|a, b| a.id.cmp(&b.id));
    notes
}

pub fn ids(notes: &[Note]) -> Vec<&str> {
    notes.iter().map(|note| note.id.as_str()).collect()
}

pub fn note(id: &str, text: &str) -> Note {
    Note {
        id: id.to_owned(),
        created_ms: EPOCH,
        text: text.to_owned(),
        deleted: false,
        origin: "cli".to_owned(),
        edited_ms: EPOCH,
        edit: Hlc::new(EPOCH, 0, "amd"),
        handled_ms: None,
        handled_outcome: None,
        handled: Hlc::new(EPOCH, 0, "amd"),
    }
}

/// Run one full session: `dialer` (keyed as `dialer_peer` on the other side) dials
/// `acceptor`, both over a duplex pipe. Returns (dialed, accepted).
///
/// `tokio::join!` rather than two tasks: both halves are polled in this task, so the
/// pipe's backpressure cannot deadlock and nothing needs to be `Send`.
pub async fn pair(
    dialer: &Mutex<Store>,
    dialer_peer: &str,
    acceptor: &Mutex<Store>,
    acceptor_peer: &str,
    now: i64,
) -> (Report, Report) {
    let (left, right) = tokio::io::duplex(1 << 16);
    let (mut left_read, mut left_write) = tokio::io::split(left);
    let (mut right_read, mut right_write) = tokio::io::split(right);
    let accepting = Session::new(acceptor, acceptor_peer);
    let accepted = accepting.accept(&mut right_write, &mut right_read, now);
    let dialing = Session::new(dialer, dialer_peer);
    let dialed = dialing.dial(&mut left_write, &mut left_read, now);
    let (accepted, dialed) = tokio::join!(accepted, dialed);
    (dialed.expect("dial"), accepted.expect("accept"))
}

/// Live notes in the store behind the lock.
pub fn count(store: &Mutex<Store>) -> u64 {
    store.lock().expect("lock").stats().expect("stats").total
}

/// Tombstoned notes in the store behind the lock.
pub fn deleted(store: &Mutex<Store>) -> u64 {
    store.lock().expect("lock").stats().expect("stats").deleted
}
