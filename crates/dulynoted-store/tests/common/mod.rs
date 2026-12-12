//! Shared fixtures for the store's integration tests: a scratch directory, note builders,
//! the wire-shaped pull the sync daemon will do, and whole-table reads.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use dulynoted_store::{Hlc, MergeStats, Note, Store};

pub const EPOCH: i64 = 1_767_000_000_000;

static NEXT: AtomicU64 = AtomicU64::new(0);

/// A per-test directory under the system temp dir, removed on drop.
pub struct Scratch {
    pub path: PathBuf,
}

impl Scratch {
    pub fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "dulynoted-store-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        drop(fs::remove_dir_all(&path));
        fs::create_dir_all(&path).expect("scratch dir");
        Self { path }
    }

    pub fn db(&self) -> PathBuf {
        self.path.join("nested").join("notes.db")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.path));
    }
}

/// A remote row as a peer would send it, with both registers stamped at `wall`.
pub fn remote_note(id: &str, text: &str, origin: &str, node: &str, wall: i64) -> Note {
    Note {
        id: id.to_owned(),
        created_ms: EPOCH,
        text: text.to_owned(),
        deleted: false,
        origin: origin.to_owned(),
        edited_ms: wall,
        edit: Hlc::new(wall, 0, node),
        handled_ms: None,
        handled_outcome: None,
        handled: Hlc::new(wall, 0, node),
    }
}

/// Every row the store holds, tombstones included, sorted by id. The change feed is the
/// only read that sees tombstones.
pub fn all_notes(store: &Store) -> Vec<Note> {
    let (mut rows, _) = store.changes_since(0, 10_000).expect("changes_since");
    rows.sort_by(|a, b| a.note.id.cmp(&b.note.id));
    rows.into_iter().map(|row| row.note).collect()
}

pub fn ids(notes: Vec<Note>) -> Vec<String> {
    notes.into_iter().map(|note| note.id).collect()
}

/// One sync direction exactly as the daemon does it: read from `from` since `cursor`,
/// merge into `to`, store the cursor after every page.
pub fn pull(from: &Store, to: &mut Store, cursor: &mut i64, now: i64, page: usize) -> MergeStats {
    let mut total = MergeStats::default();
    loop {
        let (rows, next) = from.changes_since(*cursor, page).expect("changes_since");
        if rows.is_empty() {
            break;
        }
        let done = rows.len() < page;
        let notes: Vec<Note> = rows.into_iter().map(|row| row.note).collect();
        let stats = to.merge(&notes, now).expect("merge");
        total.inserted += stats.inserted;
        total.updated += stats.updated;
        total.unchanged += stats.unchanged;
        *cursor = next;
        if done {
            break;
        }
    }
    total
}

/// Every byte of the database family (main file, WAL and SHM) so a test can prove a secret
/// was never written.
pub fn database_bytes(path: &Path) -> Vec<u8> {
    let mut bytes = fs::read(path).unwrap_or_default();
    for suffix in ["-wal", "-shm"] {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        bytes.extend(fs::read(path.with_file_name(format!("{name}{suffix}"))).unwrap_or_default());
    }
    bytes
}
