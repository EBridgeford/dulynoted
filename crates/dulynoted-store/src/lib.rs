//! The SQLite store for dulynoted notes: the only crate in the workspace that speaks SQL.
//!
//! A note carries two last-writer-wins registers. The content register (created_ms, text,
//! deleted, origin, edited_ms) is ordered by `edit`, and the handled register (handled_ms,
//! handled_outcome) by `handled`. Every local write ticks the store's persisted hybrid
//! logical clock, so an edit made later in wall time, but on a machine whose clock is
//! behind, still orders after the one it follows.
//!
//! `rev` is a LOCAL change counter, bumped for every row a local write or a merge actually
//! changed, so `changes_since` can hand a peer exactly what it has not read yet. It is
//! never synced. Tombstones stay: a delete must reach a peer that has not seen it.
//!
//! [`merge_notes`] resolves each register to the greater stamp, which makes it
//! commutative, associative and idempotent: a sync session cut anywhere can simply be
//! repeated.
//!
//! Why SQLite: the CLI, the HTTP server, MCP and the sync daemon are separate processes
//! over one file, and WAL plus a 5 s busy timeout makes that safe without a daemon. There
//! are no migrations and no schema version: [`Store::open`] creates the schema when it is
//! missing, and a changed schema means recreating the database.
pub mod hlc;
pub mod location;

mod devices;
mod notes;
mod schema;
mod secret;
mod serve;
mod sync;

pub use devices::{Device, Paired, Seen};
pub use hlc::Hlc;
pub use location::{Location, Source, built_in_default, locate, resolve};
pub use notes::merge_notes;
pub use schema::Store;
pub use secret::normalize_code;
pub use serve::{LOCK_FILE, ServeLock, lock_path, served};

/// Hard caps shared with the HTTP and CLI layers (bytes, not chars).
pub const MAX_TEXT: usize = 65_536;
pub const MAX_ID: usize = 128;
pub const MAX_OUTCOME: usize = 2_000;

/// The most note rows one store holds, tombstones included. Past it a new note is refused
/// with [`Error::Full`], so one stolen credential (or one peer) cannot fill the disk.
pub const MAX_NOTES: usize = 50_000;

/// Maximum length of a device, node or origin name.
const MAX_NAME: usize = 64;

/// A note id: ^[A-Za-z0-9._-]{1,128}$.
pub fn valid_id(id: &str) -> bool {
    valid_token(id, MAX_ID)
}

/// A device, node or origin name: ^[A-Za-z0-9._-]{1,64}$.
pub fn valid_name(name: &str) -> bool {
    valid_token(name, MAX_NAME)
}

fn valid_token(text: &str, max: usize) -> bool {
    !text.is_empty()
        && text.len() <= max
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

/// One note exactly as stored. `rev` is deliberately absent: it is local.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Note {
    pub id: String,
    pub created_ms: i64,
    pub text: String,
    pub deleted: bool,
    pub origin: String,
    pub edited_ms: i64,
    pub edit: Hlc,
    pub handled_ms: Option<i64>,
    pub handled_outcome: Option<String>,
    pub handled: Hlc,
}

/// Outcome of [`Store::put`]. `Unchanged` writes nothing, so it neither ticks the clock
/// nor bumps a rev.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Put {
    Created,
    Edited,
    Unchanged,
}

/// Outcome of [`Store::delete`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delete {
    Deleted,
    NotFound,
    Unchanged,
}

/// Outcome of [`Store::set_handled`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetHandled {
    NotFound,
    Unchanged,
    Changed,
}

/// Which notes [`Store::list`] returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Unhandled,
    Handled,
    All,
}

/// Counters over the whole database. `total` counts live notes only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stats {
    pub total: u64,
    pub unhandled: u64,
    pub handled: u64,
    pub deleted: u64,
    pub head_rev: i64,
    pub node: String,
    pub store_id: String,
}

/// One row of the local change feed: the row's current state and the rev it was last
/// changed at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Changed {
    pub note: Note,
    pub rev: i64,
}

/// What a merge did to this store.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MergeStats {
    pub inserted: u64,
    pub updated: u64,
    pub unchanged: u64,
}

impl MergeStats {
    /// True when the merge changed nothing.
    pub fn quiet(&self) -> bool {
        self.inserted == 0 && self.updated == 0
    }
}

/// Errors as a readable enum (no anyhow): every caller formats them into a response or an
/// exit message.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Invalid(String),
    #[error("the database belongs to node {stored:?}, not {given:?}")]
    NodeMismatch { stored: String, given: String },
    #[error("the database file does not exist (nothing was created)")]
    Missing(std::path::PathBuf),
    #[error("no database: pass --db PATH")]
    NoDatabase,
    #[error("owned by another user (uid {uid}); run this as that user")]
    OtherOwner { uid: u32 },
    #[error("{path}: another dulynoted serve already has this database")]
    ServeBusy { path: String },
    #[error("the store is full: it already holds {} note rows", MAX_NOTES)]
    Full,
}
