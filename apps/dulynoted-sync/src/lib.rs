//! dulynoted-sync - the iroh daemon that replicates the notes database between machines.
//!
//! Why a separate process: iroh is async (tokio) and long-lived, while the store, the HTTP
//! service and the MCP server are blocking; keeping tokio and the QUIC endpoint out of them
//! means a wedged or crashing sync daemon cannot take the notes service down. The two sides
//! of a session talk over one bidirectional stream, u32-big-endian length-prefixed JSON
//! frames, and the store's merge is idempotent, so a session cut anywhere is safe to repeat.
//!
//! One machine (the always-on box) runs `run` and the others dial it. Peers are named by
//! their endpoint id, which is the only identity that is authorized: discovery merely finds
//! an address for an id, it never grants access.
//!
//! Layout: `config` parses the command line, `node` owns everything that talks to
//! the network (key file, endpoint, allowlist, dialer), `session` owns the protocol
//! over a pair of stream halves and knows nothing about iroh, and `protocol` owns the
//! frames. Only `node` can reach outside the machine, and with relays disabled the only
//! thing that leaves it is link-local multicast for mDNS discovery.
pub mod config;
pub mod node;
pub mod protocol;
pub mod session;

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// The one protocol this daemon speaks.
pub const ALPN: &[u8] = b"dulynoted/sync";

/// Wall clock as Unix milliseconds. Every store write takes its time from the caller, so
/// the daemon passes this in instead of the store reading a clock.
pub fn now_ms() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(elapsed) => i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX),
        Err(_) => 0,
    }
}

/// The database path when `--db` is absent: `$DULYNOTED_DB`, else
/// `$XDG_DATA_HOME/dulynoted/notes.db`, else `~/.local/share/dulynoted/notes.db`.
///
/// The same lookup lives in the `dulynoted` binary. It is repeated here because this
/// daemon must not depend on that crate (a five-line path is not worth the coupling).
pub fn default_db_path() -> PathBuf {
    if let Some(path) = std::env::var_os("DULYNOTED_DB").filter(|path| !path.is_empty()) {
        return PathBuf::from(path);
    }
    let data = std::env::var_os("XDG_DATA_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local").join("share"))
        });
    match data {
        Some(dir) => dir.join("dulynoted").join("notes.db"),
        None => PathBuf::from("notes.db"),
    }
}
