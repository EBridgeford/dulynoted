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
