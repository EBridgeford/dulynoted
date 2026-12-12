//! Opening the database: pragmas, permissions, DDL, and the small pieces of state shared by
//! every operation (meta, the persisted clock, the local rev).
//!
//! Why one open: the CLI, the HTTP server, MCP and sync all reach the same file, so every
//! connection must agree on WAL + FULL synchronous + a 5 s busy timeout or one of them
//! turns a cold start into SQLITE_BUSY. busy_timeout is per connection, which is why it is
//! set here and not in the DDL.
use std::fs::{self, OpenOptions};
use std::path::Path;
use std::sync::OnceLock;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior};

use crate::hlc::Hlc;
use crate::secret::random_hex;
use crate::{Error, Note, valid_name};

/// One open connection to a notes database. Every process opens its own; WAL plus the busy
/// timeout makes that safe.
pub struct Store {
    pub(crate) conn: Connection,
    pub(crate) node: String,
    pub(crate) store_id: String,
    /// The row cap. Tests lower it instead of creating fifty thousand notes.
    pub(crate) max_notes: usize,
}

#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

/// The schema, created when missing. There is no version row and no migration: a changed
/// shape means the database is recreated.
const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL) STRICT;
CREATE TABLE IF NOT EXISTS notes(
  id TEXT PRIMARY KEY,
  created_ms INTEGER NOT NULL,
  text TEXT NOT NULL,
  deleted INTEGER NOT NULL,
  origin TEXT NOT NULL,
  edited_ms INTEGER NOT NULL,
  edit_wall INTEGER NOT NULL, edit_counter INTEGER NOT NULL, edit_node TEXT NOT NULL,
  handled_ms INTEGER,
  handled_outcome TEXT,
  handled_wall INTEGER NOT NULL, handled_counter INTEGER NOT NULL, handled_node TEXT NOT NULL,
  rev INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS notes_rev ON notes(rev);
CREATE INDEX IF NOT EXISTS notes_inbox ON notes(created_ms) WHERE deleted = 0 AND handled_ms IS NULL;
CREATE TABLE IF NOT EXISTS devices(
  name TEXT PRIMARY KEY,
  sha256 TEXT NOT NULL,
  created_ms INTEGER NOT NULL,
  last_seen_ms INTEGER
) STRICT;
CREATE TABLE IF NOT EXISTS pairings(
  code_sha256 TEXT PRIMARY KEY,
  device TEXT NOT NULL UNIQUE,
  expires_ms INTEGER NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS peers(
  peer TEXT PRIMARY KEY,
  pulled_rev INTEGER NOT NULL DEFAULT 0,
  pushed_rev INTEGER NOT NULL DEFAULT 0,
  last_ok_ms INTEGER
) STRICT;
"#;

/// Every column of `notes`, in read and bind order. Every statement that names note columns
/// is built from this one list, so a column cannot drift between them.
pub(crate) const NOTE_COLUMNS: &str = "id, created_ms, text, deleted, origin, edited_ms, \
    edit_wall, edit_counter, edit_node, handled_ms, handled_outcome, handled_wall, \
    handled_counter, handled_node, rev";

impl Store {
    /// Open (creating if needed) the database at `path`.
    ///
    /// `node` names this machine in every local stamp. A database remembers its node, so
    /// opening it under another name is an error rather than a silent mix of two clocks.
    /// `None` takes the stored node, or the hostname on a fresh file.
    pub fn open(path: &Path, node: Option<&str>) -> Result<Store, Error> {
        create_parent(path)?;
        // The file is created 0600 before SQLite sees it; chmod also covers a file that was
        // copied around with a looser mode.
        #[cfg(unix)]
        {
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                // The database is SQLite's to rewrite; this open only fixes the mode.
                .truncate(false)
                .mode(0o600)
                .open(path)?;
            private_file(path)?;
        }
        connect(path, node)
    }

    /// Open a database that must already exist. A read or a modify command uses this, so a
    /// typo in `--db` is an error instead of a new empty store.
    pub fn open_existing(path: &Path, node: Option<&str>) -> Result<Store, Error> {
        if !path.exists() {
            return Err(Error::Missing(path.to_path_buf()));
        }
        #[cfg(unix)]
        if path.is_file() {
            private_file(path)?;
        }
        connect(path, node)
    }

    /// In-memory store for tests and short-lived readers. No WAL (an in-memory database has
    /// no other reader), but the same synchronous/foreign-key/timeout settings.
    pub fn open_in_memory(node: &str) -> Result<Store, Error> {
        let conn = Connection::open_in_memory()?;
        configure(&conn, false)?;
        finish(conn, Some(node))
    }

    /// Test hook: lower the row cap so a test does not have to create [`crate::MAX_NOTES`]
    /// notes to reach it.
    #[doc(hidden)]
    pub fn set_max_notes(&mut self, limit: usize) {
        self.max_notes = limit;
    }

    /// Test hook: how many pairing codes are pending. `pair` must leave none behind in a
    /// database no service is serving.
    #[doc(hidden)]
    pub fn pairing_rows(&self) -> Result<i64, Error> {
        Ok(self
            .conn
            .query_row("SELECT count(*) FROM pairings", [], |row| row.get(0))?)
    }

    pub fn node(&self) -> &str {
        &self.node
    }

    /// Sixteen random hex characters made when the database was created. The page sends it
    /// back with a sync request so the server can tell a rebuilt database from the same
    /// one.
    pub fn store_id(&self) -> &str {
        &self.store_id
    }

    /// The highest local rev handed out so far.
    pub fn head_rev(&self) -> Result<i64, Error> {
        meta_i64(&self.conn, "rev")
    }

    /// Read a numeric connection pragma. Kept small and public because the gate asserts
    /// that every connection really got WAL/FULL/foreign keys/timeout; the name is checked
    /// to stay a plain pragma identifier.
    #[doc(hidden)]
    pub fn pragma_i64(&self, name: &str) -> Result<i64, Error> {
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_uppercase() || b == b'_') {
            return Err(Error::Invalid(
                "a pragma name must be uppercase letters and underscores".to_owned(),
            ));
        }
        Ok(self
            .conn
            .query_row(&format!("PRAGMA {name}"), [], |row| row.get(0))?)
    }
}

/// Open a connection to `path` and finish its first-run state.
fn connect(path: &Path, node: Option<&str>) -> Result<Store, Error> {
    check_owner(path)?;
    let conn = Connection::open(path)?;
    configure(&conn, true)?;
    finish(conn, node)
}

/// Refuse a database another user owns.
///
/// Why: the person running the command may read the file but not write WAL beside it as its
/// owner, so `sudo dulynoted add ...` would either fail halfway or leave root-owned sidecars
/// in the service's directory. The effective uid comes from `/proc/self`, which needs no libc
/// and no unsafe; elsewhere this check is skipped.
#[cfg(target_os = "linux")]
fn check_owner(path: &Path) -> Result<(), Error> {
    use std::os::unix::fs::MetadataExt;
    let me = fs::metadata("/proc/self")?.uid();
    let owner = fs::metadata(path)?.uid();
    if owner != me {
        return Err(Error::OtherOwner { uid: owner });
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn check_owner(_path: &Path) -> Result<(), Error> {
    Ok(())
}

/// The file holds transcripts: it is for this user only, however it was copied around.
#[cfg(unix)]
fn private_file(path: &Path) -> Result<(), Error> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

fn finish(mut conn: Connection, node: Option<&str>) -> Result<Store, Error> {
    // The first open of a fresh database is a race: two processes may arrive at once. One
    // IMMEDIATE transaction creates the schema and the meta rows, and every opener reads the
    // node and store id back inside it, so all of them agree on whichever one won.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(SCHEMA)?;
    let stored = meta(&tx, "node")?;
    let node = match (stored, node) {
        (Some(stored), Some(given)) => {
            if stored != given {
                return Err(Error::NodeMismatch {
                    stored,
                    given: given.to_owned(),
                });
            }
            stored
        }
        (Some(stored), None) => stored,
        (None, Some(given)) => {
            if !valid_name(given) {
                return Err(Error::Invalid(
                    "a node name must be 1 to 64 characters of letters, digits, '.', '_' or '-'"
                        .to_owned(),
                ));
            }
            create_meta(&tx, given)?;
            given.to_owned()
        }
        (None, None) => {
            let node = hostname();
            create_meta(&tx, &node)?;
            node
        }
    };
    let Some(store_id) = meta(&tx, "store")? else {
        return Err(Error::Invalid("the database has no store id".to_owned()));
    };
    tx.commit()?;
    Ok(Store {
        conn,
        node,
        store_id,
        max_notes: crate::MAX_NOTES,
    })
}

/// First-run state: the node, a fresh store id and a zeroed clock and rev.
fn create_meta(conn: &Connection, node: &str) -> Result<(), Error> {
    set_meta(conn, "node", node)?;
    set_meta(conn, "store", &random_hex(8)?)?;
    set_meta(conn, "clock_wall", "0")?;
    set_meta(conn, "clock_counter", "0")?;
    set_meta(conn, "rev", "0")?;
    Ok(())
}

fn configure(conn: &Connection, wal: bool) -> Result<(), Error> {
    // One batch: none of these may drift between connections.
    conn.execute_batch(
        "PRAGMA synchronous = FULL; PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;",
    )?;
    #[cfg(target_os = "macos")]
    conn.execute_batch("PRAGMA fullfsync = ON;")?;
    if wal {
        enable_wal(conn)?;
    }
    Ok(())
}

/// Switch the file to WAL (a no-op once it is).
///
/// Why the wait: on a fresh file two processes can open at the same moment, and SQLite
/// refuses the mode change with SQLITE_BUSY while the other connection is mid-transaction,
/// without consulting the busy timeout. The other one is switching the same file, so "wal"
/// is the answer here whatever order they arrive in; a cold start must not fail on it.
fn enable_wal(conn: &Connection) -> Result<(), Error> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let problem = match conn.query_row("PRAGMA journal_mode = WAL", [], |row| {
            row.get::<_, String>(0)
        }) {
            Ok(mode) if mode.eq_ignore_ascii_case("wal") => return Ok(()),
            // SQLite answers with the mode it kept when another connection holds the file:
            // that connection is switching the same database, so try again.
            Ok(mode) => format!("the journal mode is {mode:?}, not WAL"),
            Err(error) => {
                let busy = matches!(
                    &error,
                    rusqlite::Error::SqliteFailure(code, _)
                        if matches!(
                            code.code,
                            rusqlite::ErrorCode::DatabaseBusy
                                | rusqlite::ErrorCode::DatabaseLocked
                        )
                );
                if !busy {
                    return Err(Error::Invalid(format!(
                        "the journal mode could not be set to WAL: {error}"
                    )));
                }
                format!("the journal mode could not be set to WAL: {error}")
            }
        };
        if std::time::Instant::now() >= deadline {
            return Err(Error::Invalid(problem));
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn create_parent(path: &Path) -> Result<(), Error> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    if parent.as_os_str().is_empty() || parent.exists() {
        return Ok(());
    }
    fs::create_dir_all(parent)?;
    // The database holds transcripts; its directory is for this user only.
    #[cfg(unix)]
    fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// The node name for a fresh database: the kernel hostname, sanitized to `valid_name`. The
/// env fallback is for containers without /proc.
fn hostname() -> String {
    let raw = fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_default();
    sanitize_node(&raw)
}

fn sanitize_node(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .take(64)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "node".to_owned()
    } else {
        cleaned
    }
}

pub(crate) fn meta(conn: &Connection, key: &str) -> Result<Option<String>, Error> {
    Ok(conn
        .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
            row.get(0)
        })
        .optional()?)
}

fn set_meta(conn: &Connection, key: &str, value: &str) -> Result<(), Error> {
    conn.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES (?1, ?2)",
        [key, value],
    )?;
    Ok(())
}

pub(crate) fn meta_i64(conn: &Connection, key: &str) -> Result<i64, Error> {
    Ok(meta(conn, key)?
        .and_then(|value| value.parse().ok())
        .unwrap_or(0))
}

/// The persisted clock. Persisting it is what makes stamps strictly increase even when the
/// wall clock goes backwards across a restart.
pub(crate) fn read_clock(conn: &Connection) -> Result<Hlc, Error> {
    let node = meta(conn, "node")?.unwrap_or_default();
    Ok(Hlc::new(
        meta_i64(conn, "clock_wall")?,
        meta_i64(conn, "clock_counter")? as u32,
        node,
    ))
}

pub(crate) fn write_clock(conn: &Connection, clock: &Hlc) -> Result<(), Error> {
    set_meta(conn, "clock_wall", &clock.wall_millis.to_string())?;
    set_meta(conn, "clock_counter", &clock.counter.to_string())?;
    Ok(())
}

/// Tick the persisted clock, write it back and return the stamp for the event being
/// written.
pub(crate) fn tick(conn: &Connection, node: &str, now_ms: i64) -> Result<Hlc, Error> {
    let clock = read_clock(conn)?;
    let clock = Hlc::tick(
        &Hlc {
            node: node.to_owned(),
            ..clock
        },
        now_ms,
    );
    write_clock(conn, &clock)?;
    Ok(clock)
}

/// Reserve the next local change number. Called in the same transaction as the row write,
/// so a rev is never handed out for a change that rolled back.
pub(crate) fn next_rev(conn: &Connection) -> Result<i64, Error> {
    let rev = meta_i64(conn, "rev")? + 1;
    set_meta(conn, "rev", &rev.to_string())?;
    Ok(rev)
}

pub(crate) fn begin(store: &mut Store) -> Result<rusqlite::Transaction<'_>, Error> {
    // IMMEDIATE: writers queue on the busy timeout instead of failing when a read
    // transaction would have to upgrade mid-write. Transactions are short.
    Ok(store
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)?)
}

/// Read one row by column order (see NOTE_COLUMNS).
pub(crate) fn read_note(row: &rusqlite::Row<'_>) -> rusqlite::Result<Note> {
    Ok(Note {
        id: row.get(0)?,
        created_ms: row.get(1)?,
        text: row.get(2)?,
        deleted: row.get(3)?,
        origin: row.get(4)?,
        edited_ms: row.get(5)?,
        edit: Hlc::new(
            row.get::<_, i64>(6)?,
            row.get::<_, u32>(7)?,
            row.get::<_, String>(8)?,
        ),
        handled_ms: row.get(9)?,
        handled_outcome: row.get(10)?,
        handled: Hlc::new(
            row.get::<_, i64>(11)?,
            row.get::<_, u32>(12)?,
            row.get::<_, String>(13)?,
        ),
    })
}

/// The whole row for `id`, tombstones included; `None` when there is no such row.
pub(crate) fn read_row(conn: &Connection, id: &str) -> Result<Option<Note>, Error> {
    Ok(conn
        .query_row(
            &format!("SELECT {NOTE_COLUMNS} FROM notes WHERE id = ?1"),
            [id],
            read_note,
        )
        .optional()?)
}

/// How many note rows the database holds, tombstones included: the number the row cap
/// counts.
pub(crate) fn note_rows(conn: &Connection) -> Result<usize, Error> {
    let count: i64 = conn.query_row("SELECT count(*) FROM notes", [], |row| row.get(0))?;
    Ok(usize::try_from(count).unwrap_or(usize::MAX))
}

/// One write statement for both a new row and a changed row, built from NOTE_COLUMNS so the
/// column list appears once.
fn upsert_sql() -> &'static str {
    static SQL: OnceLock<String> = OnceLock::new();
    SQL.get_or_init(|| {
        let columns: Vec<&str> = NOTE_COLUMNS.split(", ").collect();
        let marks: Vec<String> = (1..=columns.len())
            .map(|index| format!("?{index}"))
            .collect();
        let updates: Vec<String> = columns[1..]
            .iter()
            .map(|column| format!("{column} = excluded.{column}"))
            .collect();
        format!(
            "INSERT INTO notes({NOTE_COLUMNS}) VALUES ({}) ON CONFLICT(id) DO UPDATE SET {}",
            marks.join(", "),
            updates.join(", ")
        )
    })
}

/// Write `note` with local change number `rev`, inserting or replacing the row.
pub(crate) fn write_note(conn: &Connection, note: &Note, rev: i64) -> Result<(), Error> {
    conn.execute(
        upsert_sql(),
        rusqlite::params![
            note.id,
            note.created_ms,
            note.text,
            note.deleted,
            note.origin,
            note.edited_ms,
            note.edit.wall_millis,
            note.edit.counter,
            note.edit.node,
            note.handled_ms,
            note.handled_outcome,
            note.handled.wall_millis,
            note.handled.counter,
            note.handled.node,
            rev,
        ],
    )?;
    Ok(())
}
