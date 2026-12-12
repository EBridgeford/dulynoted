//! The `serve.lock` advisory lock beside the database.
//!
//! Two things depend on it. `serve` holds it for its whole lifetime, so a second service on
//! the same file fails loudly instead of splitting writes. `pair` takes it for the instant of
//! a check and lets go: a database nobody serves can never redeem a pairing code, and that is
//! exactly the mistake that leaves a code in a store the service never opens.
//!
//! The lock is the kernel's (`flock`, through [`std::fs::File::try_lock`]), so it disappears
//! with the process: there is no pid file that can go stale. The file itself is empty and is
//! never deleted, because deleting it would let a second service take a fresh one while the
//! first still holds the old.
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

use crate::Error;

/// The lock file's name, beside the database.
pub const LOCK_FILE: &str = "serve.lock";

/// `<db dir>/serve.lock`.
pub fn lock_path(db: &Path) -> PathBuf {
    db.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .join(LOCK_FILE)
}

/// The service's side of the lock: it is held for as long as this value lives.
#[derive(Debug)]
pub struct ServeLock {
    // Holding the descriptor open is what holds the lock.
    _file: File,
}

impl ServeLock {
    /// Take the lock, or fail when another process is serving the same database.
    pub fn acquire(db: &Path) -> Result<ServeLock, Error> {
        let file = open_lock(&lock_path(db))?;
        match file.try_lock() {
            Ok(()) => Ok(ServeLock { _file: file }),
            Err(std::fs::TryLockError::WouldBlock) => Err(Error::ServeBusy {
                path: db.display().to_string(),
            }),
            Err(std::fs::TryLockError::Error(error)) => Err(Error::Io(error)),
        }
    }
}

/// Is a service holding the lock for `db`?
///
/// The probe takes the lock for the instant of the check and releases it immediately, so a
/// `serve` starting at the same moment only has to retry for a moment.
pub fn served(db: &Path) -> std::io::Result<bool> {
    let file = open_lock(&lock_path(db))?;
    match file.try_lock() {
        Ok(()) => {
            file.unlock()?;
            Ok(false)
        }
        Err(std::fs::TryLockError::WouldBlock) => Ok(true),
        Err(std::fs::TryLockError::Error(error)) => Err(error),
    }
}

/// Open (creating) the lock file, 0600 like the database itself.
fn open_lock(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}
