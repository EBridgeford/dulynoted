//! `dulynoted serve`: the HTTP API, the page and the static assets, on axum over a hand-written
//! hyper accept loop.
//!
//! The service sits behind a public tunnel, so every connection is treated as hostile: the
//! checks for `/api/*` run in one fixed order (see `gate`), bodies are capped, rates are token
//! buckets, and every response carries the security headers from `errors`.
//!
//! Only a loopback address is accepted. The tunnel terminates TLS on this machine and forwards to
//! `127.0.0.1`; with `--proxy-protocol` it also prepends the visitor's address, which `proxy`
//! parses.
pub mod api;
pub mod assets;
pub mod errors;
pub mod gate;
pub mod limits;
pub mod proxy;
pub mod router;
pub mod server;

pub use gate::{ApiBody, ClientAddr, Gated};
pub use router::{AppState, Stores, router};
pub use server::{Running, ServerConfig, start};

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dulynoted_store::{Location, ServeLock};

/// How long `serve` keeps retrying the lock: `pair`'s probe holds it for the instant of a
/// check, so losing the race must not fail a service that is starting.
const LOCK_RETRIES: u32 = 40;
const LOCK_RETRY_DELAY: Duration = Duration::from_millis(25);

/// Serve until SIGINT or SIGTERM. The address must be loopback: the public side is the tunnel.
pub fn serve(
    location: &Location,
    node: Option<&str>,
    bind: &str,
    proxy_protocol: bool,
) -> Result<(), String> {
    let addr: SocketAddr = bind
        .parse()
        .map_err(|_| format!("{bind:?} is not an address like 127.0.0.1:8788"))?;
    if !addr.ip().is_loopback() {
        return Err(format!(
            "refusing to serve on {}: only a loopback address is allowed",
            addr.ip()
        ));
    }
    // Open once here so a database that cannot be opened or created fails at startup instead of
    // on the first visitor's request; the pool keeps that connection for reuse. The service is
    // one of the two things that create a database (the other is `init`).
    let stores = Stores::open_file(location, node)?;
    // One service per database, held for the whole lifetime: a second one would write to the
    // same file behind this one's back. The kernel drops the lock when the process ends, so
    // there is no pid file to go stale.
    let _lock = acquire_lock(location)?;
    if let Some(line) = no_proxy_notice(proxy_protocol) {
        eprintln!("{line}");
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|error| format!("cannot start the runtime: {error}"))?;
    runtime.block_on(async move {
        let clock: Arc<dyn Fn() -> i64 + Send + Sync> = Arc::new(crate::now_ms);
        let state = AppState::new(stores, clock);
        let config = ServerConfig::new(addr).with_proxy_protocol(proxy_protocol);
        let running = start(state, config).await?;
        eprintln!("dulynoted: serving on http://{}", running.addr());
        wait_for_stop().await;
        running.stop().await;
        Ok(())
    })
}

/// Take the service's lock, retrying briefly: `pair` probes the same lock and holds it for
/// the instant of the check, so a collision with a starting service resolves itself.
fn acquire_lock(location: &Location) -> Result<ServeLock, String> {
    let mut attempt = 0;
    loop {
        match ServeLock::acquire(&location.path) {
            Ok(lock) => return Ok(lock),
            // Only "another service has it" is worth waiting out: a permission problem will
            // not fix itself.
            Err(dulynoted_store::Error::ServeBusy { .. }) if attempt < LOCK_RETRIES => {
                attempt += 1;
                std::thread::sleep(LOCK_RETRY_DELAY);
            }
            Err(error) => return Err(error.to_string()),
        }
    }
}

/// The one-line notice for `serve` without `--proxy-protocol`: every visitor is then the
/// loopback address for the rate limits, which is fine on loopback and wrong behind a tunnel.
pub fn no_proxy_notice(proxy_protocol: bool) -> Option<&'static str> {
    if proxy_protocol {
        None
    } else {
        Some(
            "dulynoted: serving without --proxy-protocol: every visitor shares one client address \
             for rate limits (fine on loopback; never put a tunnel in front without the flag)",
        )
    }
}

/// Resolve when the service is asked to stop, from either signal.
async fn wait_for_stop() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                drop(tokio::signal::ctrl_c().await);
            }
        }
    }
    #[cfg(not(unix))]
    {
        drop(tokio::signal::ctrl_c().await);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dulynoted_store::Source;

    fn location(path: &str) -> Location {
        Location::new(path, Source::Flag)
    }

    #[test]
    fn a_non_loopback_address_is_refused_before_the_database_is_touched() {
        let missing = "/nonexistent/dulynoted/never-created.db";
        let error = serve(&location(missing), None, "0.0.0.0:8788", false).expect_err("refused");
        assert!(error.contains("loopback"), "{error}");
        let error = serve(&location(missing), None, "[::]:8788", false).expect_err("refused");
        assert!(error.contains("loopback"), "{error}");
        assert!(!std::path::Path::new(missing).exists());
    }

    #[test]
    fn the_no_proxy_notice_is_printed_only_without_the_flag() {
        let notice = no_proxy_notice(false).expect("a notice without the flag");
        assert!(notice.contains("one client address"), "{notice}");
        assert!(notice.contains("--proxy-protocol"), "{notice}");
        assert_eq!(no_proxy_notice(true), None);
    }

    #[test]
    fn an_unparsable_address_is_refused() {
        let missing = "/nonexistent/dulynoted/never-created.db";
        let error = serve(&location(missing), None, "localhost:8788", false).expect_err("refused");
        assert!(error.contains("127.0.0.1:8788"), "{error}");
    }
}
