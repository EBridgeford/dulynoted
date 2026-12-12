//! `dulynoted-sync`: this machine's EndpointId, and the replication loop (or one round)
//! against the peers named on the command line.
//!
//! Why the runtime is built by hand instead of `#[tokio::main]`: the exit code is part
//! of the contract (`once` exits 1 if a peer failed, usage exits 2), and every error on
//! this path is a line of text for stderr, not a panic. Nothing here logs to stdout except
//! `id`'s id, `once`'s one line per peer, and the help/version text.
use std::sync::Arc;
use std::time::Duration;

use dulynoted_store::{Location, Store};
use dulynoted_sync::config::{self, Command, Config, Parsed, Peer};
use dulynoted_sync::node::{self, SharedStore};
use dulynoted_sync::session::Report;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let parsed = match config::parse(args) {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("dulynoted-sync: {message}\n{}", config::USAGE);
            std::process::exit(2);
        }
    };
    let code = match parsed {
        Parsed::Help => {
            println!("{}", config::USAGE);
            0
        }
        Parsed::Version => {
            println!(
                "dulynoted-sync {} rev={} db={}",
                env!("CARGO_PKG_VERSION"),
                option_env!("DULYNOTED_REV").unwrap_or("unknown"),
                dulynoted_store::built_in_default().unwrap_or("per-user")
            );
            0
        }
        Parsed::Run(config) => match run(&config) {
            Ok(code) => code,
            Err(message) => {
                eprintln!("dulynoted-sync: {message}");
                1
            }
        },
    };
    std::process::exit(code);
}

fn run(config: &Config) -> Result<i32, String> {
    let location = resolve_db(config)?;
    match config.command {
        // `id` only reads: minting a key here is how a shell in a stale environment would
        // produce an endpoint id the daemon never presents, so the daemon creates it instead.
        Command::Id => {
            let key = node::load_key(&node::key_path(&location.path))?;
            println!("{}", key.public());
            Ok(0)
        }
        Command::Run => block_on(run_loop(config, &location)),
        Command::Once => block_on(once(config, &location)),
    }
}

/// The database this process uses: `--db`, else this build's default, else the per-user
/// default. The `dulynoted` binary resolves it with the same function.
fn resolve_db(config: &Config) -> Result<Location, String> {
    dulynoted_store::locate(config.db.clone()).map_err(|error| error.to_string())
}

fn block_on(future: impl std::future::Future<Output = Result<i32, String>>) -> Result<i32, String> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("runtime: {error}"))?;
    runtime.block_on(future)
}

/// Open the existing database. The service creates it (and `dulynoted init` does too); a
/// daemon that invented one beside its key would replicate a store nobody reads.
fn open_store(config: &Config, location: &Location) -> Result<SharedStore, String> {
    let store =
        Store::open_existing(&location.path, config.node.as_deref()).map_err(
            |error| match error {
                dulynoted_store::Error::Missing(_) => location.missing(),
                other => format!("{}: {other}", location.describe()),
            },
        )?;
    Ok(Arc::new(std::sync::Mutex::new(store)))
}

async fn endpoint_for(
    config: &Config,
    location: &Location,
) -> Result<(iroh::Endpoint, SharedStore), String> {
    // The database first: `run`/`once` create the key only beside a store that exists.
    let store = open_store(config, location)?;
    let key = node::load_or_create_key(&node::key_path(&location.path))?;
    let endpoint = node::bind(key, config.discovery, config.bind).await?;
    Ok((endpoint, store))
}

/// `run`: answer the allowlisted peers forever, and every interval dial each peer that can
/// be reached.
async fn run_loop(config: &Config, location: &Location) -> Result<i32, String> {
    let (endpoint, store) = endpoint_for(config, location).await?;
    let allowed = config.peers.iter().map(|peer| peer.id).collect();
    let router = node::serve(&endpoint, store.clone(), allowed);
    let listening = node::bound_addr(&endpoint)
        .map(|addr| addr.to_string())
        .unwrap_or_else(|| "-".to_owned());
    eprintln!(
        "dulynoted-sync: id {} listening on {listening} discovery {} interval {}s peers {}",
        endpoint.id(),
        config.discovery,
        config.interval_secs,
        config.peers.len()
    );
    // One line per peer that can never be dialed, at startup: repeating it every interval
    // would bury the rounds that did something.
    for peer in &config.peers {
        if !peer.dialable(config.discovery) {
            eprintln!(
                "dulynoted-sync: peer {} skipped: no address and --discovery {}",
                peer.short(),
                config.discovery
            );
        }
    }

    // One long-lived signal future: creating it inside the loop would leave the process
    // without a SIGTERM subscription while a dial is in flight, and a daemon that ignores
    // SIGTERM has to be killed twice.
    let mut shutdown = std::pin::pin!(shutdown_signal());
    let mut ticker = tokio::time::interval(Duration::from_secs(config.interval_secs));
    'outer: loop {
        tokio::select! {
            _ = ticker.tick() => {
                for peer in config.peers.iter().filter(|peer| peer.dialable(config.discovery)) {
                    // A dial can take a dozen seconds (a peer that is off), so the signal
                    // also cuts a round short.
                    let round = sync_round(&endpoint, &store, peer, config.discovery);
                    tokio::pin!(round);
                    tokio::select! {
                        result = &mut round => log_round(peer, result),
                        _ = &mut shutdown => break 'outer,
                    }
                }
            }
            _ = &mut shutdown => break 'outer,
        }
    }
    eprintln!("dulynoted-sync: shutting down");
    router
        .shutdown()
        .await
        .map_err(|error| format!("router shutdown: {error}"))?;
    endpoint.close().await;
    Ok(0)
}

/// `once`: one round, one stdout line per synced peer, exit 1 if any failed.
async fn once(config: &Config, location: &Location) -> Result<i32, String> {
    let (endpoint, store) = endpoint_for(config, location).await?;
    let mut failed = 0;
    for peer in &config.peers {
        if !peer.dialable(config.discovery) {
            eprintln!(
                "dulynoted-sync: peer {} skipped: no address and --discovery {}",
                peer.short(),
                config.discovery
            );
            // A skip is a failure here: a script running `once` as "sync now" must not read
            // "up to date" from a round that never reached the peer.
            failed += 1;
            continue;
        }
        match sync_round(&endpoint, &store, peer, config.discovery).await {
            Ok(report) => println!("{}", line(peer, &report)),
            Err(error) => {
                eprintln!("dulynoted-sync: peer {} failed: {error}", peer.short());
                failed += 1;
            }
        }
    }
    endpoint.close().await;
    Ok(if failed == 0 { 0 } else { 1 })
}

/// One line for stdout, the shape the automation and a human both read:
/// `peer=<short id> pulled=<n> pushed=<n> cursor=<rev>`.
fn line(peer: &Peer, report: &Report) -> String {
    format!(
        "peer={} pulled={} pushed={} cursor={}",
        peer.short(),
        report.pulled,
        report.pushed,
        report.cursor
    )
}

fn log_round(peer: &Peer, result: Result<Report, String>) {
    match result {
        Ok(report) => {
            if !report.quiet() {
                eprintln!("dulynoted-sync: {}", line(peer, &report));
            }
        }
        // One line per failed peer, and the next tick tries again: a peer that is asleep or
        // off the network is normal, not an error to escalate.
        Err(error) => eprintln!("dulynoted-sync: peer {} failed: {error}", peer.short()),
    }
}

async fn sync_round(
    endpoint: &iroh::Endpoint,
    store: &SharedStore,
    peer: &Peer,
    discovery: config::Discovery,
) -> Result<Report, String> {
    let address = match (&peer.address, discovery) {
        (Some(spec), _) => Some(node::resolve(spec).await?),
        (None, config::Discovery::Local) => None,
        (None, config::Discovery::Off) => {
            return Err("no address (--discovery off dials ENDPOINT@HOST:PORT only)".to_owned());
        }
    };
    node::dial(endpoint, peer.id, address, store.as_ref()).await
}

/// SIGINT or SIGTERM: both shut the daemon down cleanly (one session at a time, and no
/// session is left half-written: the store commits per page).
async fn shutdown_signal() {
    let interrupt = async {
        let _interrupted = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let terminate = signal(SignalKind::terminate());
        match terminate {
            Ok(mut terminate) => {
                tokio::select! {
                    _ = interrupt => {}
                    _ = terminate.recv() => {}
                }
            }
            Err(_) => interrupt.await,
        }
    }
    #[cfg(not(unix))]
    interrupt.await;
}
