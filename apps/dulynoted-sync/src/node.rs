//! Everything that touches the network: the persistent key, the iroh endpoint, the
//! allowlist handler that answers incoming sessions, and the dialer.
//!
//! Identity: the 32 secret bytes in `sync.key` are the machine. iroh's TLS certificate
//! is bound to that key, so `Connection::remote_id()` is an authenticated EndpointId
//! and an allowlist of ids is a real authorization check, not a claim. The key file is
//! created 0600 in the state directory (the database's directory) on first run;
//! regenerating it changes the id and every peer's allowlist, so it is written once and only
//! read afterwards.
//!
//! Nothing leaves the local network: the endpoint is built on `presets::Minimal` (crypto
//! only) with `RelayMode::Disabled` and the portmapper off, so there is no relay, no n0
//! DNS, no pkarr and no router probe. The only address lookup that can be mounted is mDNS
//! (`MdnsAddressLookup`), which is link-local multicast; discovery finds an address for
//! an id, and the allowlist still decides who is served.
//!
//! `Endpoint::online()` is never called: with relays disabled it waits forever for a home
//! relay that cannot exist.
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dulynoted_store::Store;
use iroh::endpoint::{Connection, PortmapperConfig, presets};
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, SecretKey, TransportAddr};
use iroh_mdns_address_lookup::MdnsAddressLookup;

use crate::ALPN;
use crate::config::Discovery;
use crate::session::{Report, Session};

/// Name of the key file in the state directory.
pub const KEY_FILE: &str = "sync.key";

/// The mDNS service name, so another iroh application on the same LAN is not seen. Must be a
/// valid DNS label.
pub const SERVICE_NAME: &str = "dulynoted";

/// A session that has not finished in this long is abandoned: a peer that stops answering
/// must not wedge the accept task or the dial loop.
pub const SESSION_TIMEOUT: Duration = Duration::from_secs(60);

/// How long the connect may take before the peer counts as absent.
///
/// An mDNS lookup for an id nobody advertises gives up after 10 s, so this bounds a round
/// against a machine that is off without making a reachable one wait.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);

/// How long the accept side keeps a finished connection open so the dialer can read the
/// closing ack before the connection is dropped.
const CLOSE_GRACE: Duration = Duration::from_secs(5);

/// The store as the accept handler shares it. One `Mutex<Store>` per process: every SQL
/// call is short, and no lock is ever held across an await.
pub type SharedStore = Arc<Mutex<Store>>;

/// The key file that belongs to the state directory holding `db`.
pub fn key_path(db: &Path) -> PathBuf {
    let dir = db
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    dir.join(KEY_FILE)
}

/// Read the key beside a database, without creating one.
///
/// Why refuse instead of minting: the key is this machine's network identity, and a command
/// run in a stale environment (a path that has no key) must not invent a second one whose id
/// no peer's allowlist authorizes. The daemon (`run`, `once`) creates it.
pub fn load_key(path: &Path) -> Result<SecretKey, String> {
    match fs::read(path) {
        Ok(bytes) => key_from_bytes(path, &bytes),
        Err(error) if error.kind() == ErrorKind::NotFound => Err(format!(
            "{}: no sync key; the daemon (dulynoted-sync run) creates it beside the database",
            path.display()
        )),
        Err(error) => Err(format!("read {}: {error}", path.display())),
    }
}

/// Read the key, creating the state directory (0700) and the key file (0600) on first run.
/// The bytes, not a serialized form: 32 secret bytes are exactly what `SecretKey::from_bytes`
/// wants.
pub fn load_or_create_key(path: &Path) -> Result<SecretKey, String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        // Only a directory this call creates is made private: chmodding a directory the
        // person already chose (a shared state directory, or /tmp for a one-off --db) would
        // change something this process does not own.
        let created = !parent.exists();
        fs::create_dir_all(parent)
            .map_err(|error| format!("create {}: {error}", parent.display()))?;
        if created {
            restrict_dir(parent)?;
        }
    }
    match fs::read(path) {
        Ok(bytes) => key_from_bytes(path, &bytes),
        Err(error) if error.kind() == ErrorKind::NotFound => create_key(path),
        Err(error) => Err(format!("read {}: {error}", path.display())),
    }
}

fn key_from_bytes(path: &Path, bytes: &[u8]) -> Result<SecretKey, String> {
    // The key is this machine's identity; a file copied in with a looser mode is tightened
    // before it is used.
    tighten(path)?;
    let array: [u8; 32] = bytes.try_into().map_err(|_| {
        format!(
            "{}: expected 32 key bytes, found {}",
            path.display(),
            bytes.len()
        )
    })?;
    Ok(SecretKey::from_bytes(&array))
}

fn create_key(path: &Path) -> Result<SecretKey, String> {
    let key = SecretKey::generate();
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = match options.open(path) {
        Ok(file) => file,
        // Another process won the race: its key is the machine's key.
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            let bytes =
                fs::read(path).map_err(|error| format!("read {}: {error}", path.display()))?;
            return key_from_bytes(path, &bytes);
        }
        Err(error) => return Err(format!("create {}: {error}", path.display())),
    };
    file.write_all(&key.to_bytes())
        .map_err(|error| format!("write {}: {error}", path.display()))?;
    file.sync_all()
        .map_err(|error| format!("sync {}: {error}", path.display()))?;
    Ok(key)
}

/// The state directory holds the key, so it is for this user only.
#[cfg(unix)]
fn restrict_dir(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(|error| format!("chmod {}: {error}", path.display()))
}

#[cfg(not(unix))]
fn restrict_dir(_path: &Path) -> Result<(), String> {
    Ok(())
}

/// Make an existing key file private, whatever mode it arrived with.
#[cfg(unix)]
fn tighten(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .map_err(|error| format!("chmod {}: {error}", path.display()))
}

#[cfg(not(unix))]
fn tighten(_path: &Path) -> Result<(), String> {
    Ok(())
}

/// Bind the endpoint on exactly the requested UDP address.
///
/// `clear_ip_transports` drops iroh's implicit `0.0.0.0:0` and `[::]:0` sockets:
/// with `--bind 127.0.0.1:PORT` (the tests, and the smoke run) the process must not also
/// listen on a wildcard.
///
/// The portmapper is off: it would only send SSDP/NAT-PMP probes to the router, which cannot
/// help a daemon that never uses a relay. With `Discovery::Local` the endpoint also
/// mounts mDNS under `SERVICE_NAME`, advertising its id and its bound addresses and
/// nothing else (no relay URL, no user data).
pub async fn bind(
    secret_key: SecretKey,
    discovery: Discovery,
    bind_addr: SocketAddr,
) -> Result<Endpoint, String> {
    let mut builder = Endpoint::builder(presets::Minimal)
        .secret_key(secret_key)
        .relay_mode(RelayMode::Disabled)
        .portmapper_config(PortmapperConfig::Disabled)
        .clear_ip_transports()
        .bind_addr(bind_addr)
        .map_err(|error| format!("bind {bind_addr}: {error}"))?;
    if discovery == Discovery::Local {
        builder = builder.address_lookup(MdnsAddressLookup::builder().service_name(SERVICE_NAME));
    }
    builder
        .bind()
        .await
        .map_err(|error| format!("bind {bind_addr}: {error}"))
}

/// The address a bound endpoint is listening on, for a log line or a peer spec. `--bind`
/// names one address, so the first is the one.
pub fn bound_addr(endpoint: &Endpoint) -> Option<SocketAddr> {
    endpoint
        .bound_sockets()
        .into_iter()
        .next()
        .or_else(|| endpoint.addr().ip_addrs().next().copied())
}

/// Start answering sync connections from the allowlisted peers.
pub fn serve(endpoint: &Endpoint, store: SharedStore, allowed: Vec<EndpointId>) -> Router {
    Router::builder(endpoint.clone())
        .accept(
            ALPN,
            SyncHandler {
                store,
                allowed: Arc::new(allowed),
            },
        )
        .spawn()
}

/// The accept half of the ALPN. The allowlist is checked before the first frame: a connection
/// from anyone else is closed with an application error code, so an unknown peer learns
/// nothing and transfers nothing.
pub struct SyncHandler {
    store: SharedStore,
    allowed: Arc<Vec<EndpointId>>,
}

impl std::fmt::Debug for SyncHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyncHandler")
            .field("allowed", &self.allowed.len())
            .finish()
    }
}

impl ProtocolHandler for SyncHandler {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let remote = connection.remote_id();
        if !self.allowed.contains(&remote) {
            connection.close(1u32.into(), b"peer not allowlisted");
            return Ok(());
        }
        let peer = remote.to_string();
        let (mut send, mut recv) = connection.accept_bi().await?;
        let session = Session::new(self.store.as_ref(), &peer);
        match tokio::time::timeout(
            SESSION_TIMEOUT,
            session.accept(&mut send, &mut recv, crate::now_ms()),
        )
        .await
        {
            Ok(Ok(report)) => eprintln!(
                "dulynoted-sync: served {} pulled={} pushed={} cursor={}",
                remote.fmt_short(),
                report.pulled,
                report.pushed,
                report.cursor
            ),
            Ok(Err(error)) => {
                eprintln!(
                    "dulynoted-sync: session with {} failed: {error}",
                    remote.fmt_short()
                );
                connection.close(2u32.into(), b"session failed");
            }
            Err(_) => {
                eprintln!(
                    "dulynoted-sync: session with {} timed out",
                    remote.fmt_short()
                );
                connection.close(3u32.into(), b"session timeout");
            }
        }
        // The dialer closes once it has read our frames; the grace bounds a peer that never
        // does, and returning hands the connection back to iroh.
        let _closed = tokio::time::timeout(CLOSE_GRACE, connection.closed()).await;
        Ok(())
    }
}

/// Dial one peer and run one session. `address` is the direct UDP endpoint to use;
/// `None` means "ask the mounted address lookup", which only `Discovery::Local`
/// installs.
pub async fn dial(
    endpoint: &Endpoint,
    peer: EndpointId,
    address: Option<SocketAddr>,
    store: &Mutex<Store>,
) -> Result<Report, String> {
    let target = match address {
        Some(address) => EndpointAddr::from_parts(peer, [TransportAddr::Ip(address)]),
        None => EndpointAddr::new(peer),
    };
    let connecting = tokio::time::timeout(CONNECT_TIMEOUT, endpoint.connect(target, ALPN))
        .await
        .map_err(|_| {
            format!(
                "connect: no answer from {} in {}s",
                peer.fmt_short(),
                CONNECT_TIMEOUT.as_secs()
            )
        })?;
    let connection = connecting.map_err(|error| format!("connect: {error}"))?;
    if connection.remote_id() != peer {
        connection.close(1u32.into(), b"wrong peer");
        return Err(format!(
            "handshake identified {}",
            connection.remote_id().fmt_short()
        ));
    }
    let (mut send, mut recv) = connection
        .open_bi()
        .await
        .map_err(|error| format!("open stream: {error}"))?;
    let peer_key = peer.to_string();
    let session = Session::new(store, &peer_key);
    let outcome = tokio::time::timeout(
        SESSION_TIMEOUT,
        session.dial(&mut send, &mut recv, crate::now_ms()),
    )
    .await;
    match outcome {
        Ok(Ok(report)) => {
            connection.close(0u32.into(), b"done");
            Ok(report)
        }
        Ok(Err(error)) => {
            connection.close(2u32.into(), b"session failed");
            Err(error.to_string())
        }
        Err(_) => {
            connection.close(3u32.into(), b"session timeout");
            Err("session timed out".to_owned())
        }
    }
}

/// Resolve a `host:port` peer address with the system resolver.
///
/// `ToSocketAddrs` blocks (mDNS names can take a moment), so it runs on the blocking
/// pool: the daemon must keep serving while a `.local` name resolves. IPv4 is preferred
/// because the home network is IPv4 and a v6-first answer that is not routable would only add
/// a failure mode.
pub async fn resolve(spec: &str) -> Result<SocketAddr, String> {
    let spec = spec.to_owned();
    tokio::task::spawn_blocking(move || {
        use std::net::ToSocketAddrs;
        let addrs: Vec<SocketAddr> = spec
            .as_str()
            .to_socket_addrs()
            .map_err(|error| format!("resolve {spec}: {error}"))?
            .collect();
        addrs
            .iter()
            .find(|addr| addr.is_ipv4())
            .or_else(|| addrs.first())
            .copied()
            .ok_or_else(|| format!("resolve {spec}: no addresses"))
    })
    .await
    .map_err(|error| format!("resolver task: {error}"))?
}
