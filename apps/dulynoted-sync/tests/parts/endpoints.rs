//! Real iroh on loopback: two endpoints and their temp key files, one full session, an
//! endpoint outside the allowlist, the key file being private and stable, and (ignored) the
//! mDNS lookup that needs multicast on the LAN.
//!
//! Relays are disabled and the endpoint is bound to 127.0.0.1, so nothing here leaves the
//! machine. The one test that does send multicast is the ignored mDNS test.
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};

use dulynoted_store::Store;
use dulynoted_sync::config::Discovery;
use dulynoted_sync::node;

use crate::support::{EPOCH, Scratch, all, count, create, handle, ids, open};

fn loopback() -> std::net::SocketAddr {
    "127.0.0.1:0".parse().expect("loopback")
}

async fn endpoint(db: &Path, discovery: Discovery) -> iroh::Endpoint {
    let key = node::load_or_create_key(&node::key_path(db)).expect("key");
    node::bind(key, discovery, loopback()).await.expect("bind")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_loopback_round_converges_two_stores() {
    let scratch = Scratch::new("loopback");
    let a_db = scratch.at("a");
    let b_db = scratch.at("b");
    let mut a = open(&a_db, "amd");
    let mut b = open(&b_db, "mac");
    create(&mut a, "X", "from amd", EPOCH);
    create(&mut a, "Y", "also from amd", EPOCH + 1);
    handle(&mut a, "Y", "done", EPOCH + 2);
    create(&mut b, "Z", "from mac", EPOCH + 3);
    let store_a = Arc::new(Mutex::new(a));
    let store_b = Arc::new(Mutex::new(b));

    let endpoint_a = endpoint(&a_db, Discovery::Off).await;
    let endpoint_b = endpoint(&b_db, Discovery::Off).await;
    assert_ne!(
        endpoint_a.id(),
        endpoint_b.id(),
        "separate key files, separate ids"
    );
    let addr_a = node::bound_addr(&endpoint_a).expect("bound address");
    assert!(
        addr_a.ip().is_loopback(),
        "test endpoint must stay on loopback"
    );

    let router = node::serve(&endpoint_a, store_a.clone(), vec![endpoint_b.id()]);
    let report = node::dial(&endpoint_b, endpoint_a.id(), Some(addr_a), store_b.as_ref())
        .await
        .expect("dial");
    // B pulls X and Y, then pushes Z and the echoes of X and Y.
    assert_eq!(
        (report.pulled, report.pushed),
        (2, 3),
        "B pulls X and Y, pushes Z"
    );

    let notes_a = all(&store_a.lock().expect("lock"));
    let notes_b = all(&store_b.lock().expect("lock"));
    assert_eq!(ids(&notes_a), ["X", "Y", "Z"]);
    assert_eq!(notes_a, notes_b);

    // A repeat over the wire transfers nothing.
    let report = node::dial(&endpoint_b, endpoint_a.id(), Some(addr_a), store_b.as_ref())
        .await
        .expect("repeat dial");
    assert!(report.quiet(), "idle repeat pulled/pushed: {report:?}");

    router.shutdown().await.expect("shutdown");
    endpoint_a.close().await;
    endpoint_b.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_endpoint_outside_the_allowlist_gets_nothing() {
    let scratch = Scratch::new("allowlist");
    let a_db = scratch.at("a");
    let mut a = open(&a_db, "amd");
    create(&mut a, "X", "private note", EPOCH);
    let store_a = Arc::new(Mutex::new(a));
    let store_outside = Arc::new(Mutex::new(
        Store::open(&scratch.at("outside"), Some("phone")).expect("open"),
    ));
    {
        let mut guard = store_outside.lock().expect("lock");
        create(&mut guard, "E", "an outsider's note", EPOCH + 1);
    }

    let endpoint_a = endpoint(&a_db, Discovery::Off).await;
    let addr_a = node::bound_addr(&endpoint_a).expect("bound address");
    // The allowlist names the dialer that never comes; the outsider is not it.
    let allowed_but_absent = iroh::SecretKey::generate().public();
    let router = node::serve(&endpoint_a, store_a.clone(), vec![allowed_but_absent]);

    let outsider = endpoint(&scratch.at("outside"), Discovery::Off).await;
    let before = all(&store_a.lock().expect("lock"));
    let result = node::dial(
        &outsider,
        endpoint_a.id(),
        Some(addr_a),
        store_outside.as_ref(),
    )
    .await;
    assert!(
        result.is_err(),
        "an endpoint outside the allowlist must fail: {result:?}"
    );

    // Nothing crossed in either direction, and nothing was written.
    assert_eq!(all(&store_a.lock().expect("lock")), before);
    assert_eq!(count(&store_a), 1);
    assert_eq!(count(&store_outside), 1);

    router.shutdown().await.expect("shutdown");
    endpoint_a.close().await;
    outsider.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_key_file_is_private_and_the_id_is_stable() {
    let scratch = Scratch::new("key");
    let db = scratch.db();
    let path = node::key_path(&db);
    assert_eq!(path.file_name().expect("file name"), "sync.key");

    let first = node::load_or_create_key(&path).expect("create");
    let mode = std::fs::metadata(&path)
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "key file mode");
    assert_eq!(std::fs::metadata(&path).expect("metadata").len(), 32);

    // A restart is just another load: same bytes, same EndpointId.
    let second = node::load_or_create_key(&path).expect("load");
    assert_eq!(first.public(), second.public());
    let endpoint = node::bind(second, Discovery::Off, loopback())
        .await
        .expect("bind");
    assert_eq!(endpoint.id(), first.public());
    endpoint.close().await;
}

/// The real thing: B knows nothing but A's endpoint id and finds it through mDNS.
///
/// Ignored by default because it sends multicast on the local network. Both endpoints are
/// still bound to loopback, so the QUIC connection never leaves the machine.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "sends mDNS multicast on the local network"]
async fn mdns_finds_a_peer_from_its_id_alone() {
    let scratch = Scratch::new("mdns");
    let a_db = scratch.at("a");
    let b_db = scratch.at("b");
    let mut a = open(&a_db, "amd");
    create(&mut a, "X", "found without an address", EPOCH);
    let mut b = open(&b_db, "mac");
    create(&mut b, "Y", "written on the other machine", EPOCH + 1);
    let store_a = Arc::new(Mutex::new(a));
    let store_b = Arc::new(Mutex::new(b));

    let endpoint_a = endpoint(&a_db, Discovery::Local).await;
    let endpoint_b = endpoint(&b_db, Discovery::Local).await;
    let router = node::serve(&endpoint_a, store_a.clone(), vec![endpoint_b.id()]);

    // B is told A's id and nothing else.
    let report = node::dial(&endpoint_b, endpoint_a.id(), None, store_b.as_ref())
        .await
        .expect("mDNS dial");
    assert!(report.pushed >= 1, "A's note came over: {report:?}");

    assert_eq!(
        all(&store_a.lock().expect("lock")),
        all(&store_b.lock().expect("lock"))
    );
    assert!(
        store_b
            .lock()
            .expect("lock")
            .get("X")
            .expect("get")
            .is_some()
    );

    router.shutdown().await.expect("shutdown");
    endpoint_a.close().await;
    endpoint_b.close().await;
}

/// The key is the machine's identity: a directory this call did not create is left as it
/// was, and a key copied in with a loose mode is tightened before it is used.
#[test]
fn the_key_directory_is_left_alone_and_an_existing_key_is_tightened() {
    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777
    }

    let scratch = Scratch::new("key-modes");
    let shared = scratch.path.join("shared");
    std::fs::create_dir_all(&shared).expect("shared dir");
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let key = shared.join("sync.key");

    let first = node::load_or_create_key(&key).expect("create");
    assert_eq!(
        mode(&shared),
        0o755,
        "an existing directory is not chmodded"
    );
    assert_eq!(mode(&key), 0o600, "a new key is private");

    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let again = node::load_or_create_key(&key).expect("load");
    assert_eq!(again.public(), first.public());
    assert_eq!(mode(&key), 0o600, "an existing key is tightened");

    // A directory this call creates is its own, and private.
    let fresh = scratch.path.join("fresh");
    let created = node::load_or_create_key(&fresh.join("sync.key")).expect("create");
    assert_eq!(mode(&fresh), 0o700);
    assert_eq!(created.public().to_string().len(), 64);
}
