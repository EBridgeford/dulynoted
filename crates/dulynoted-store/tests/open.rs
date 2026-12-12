//! Opening a file: pragmas, permissions, node identity, store id and two processes.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::os::unix::fs::PermissionsExt;

use dulynoted_store::{Error, Store};

use common::Scratch;

#[test]
fn a_file_store_has_wal_full_synchronous_foreign_keys_and_busy_timeout() {
    let scratch = Scratch::new("pragmas");
    let db = scratch.db();
    let store = Store::open(&db, Some("amd")).expect("open");
    // journal_mode is a property of the file, so a plain connection sees it.
    let raw = rusqlite::Connection::open(&db).expect("raw open");
    let mode: String = raw
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .expect("mode");
    assert_eq!(mode, "wal");
    assert_eq!(store.pragma_i64("SYNCHRONOUS").expect("synchronous"), 2);
    assert_eq!(store.pragma_i64("FOREIGN_KEYS").expect("foreign_keys"), 1);
    assert_eq!(
        store.pragma_i64("BUSY_TIMEOUT").expect("busy_timeout"),
        5000
    );
}

#[test]
fn an_in_memory_store_has_the_same_writer_settings() {
    let store = Store::open_in_memory("amd").expect("open");
    assert_eq!(store.pragma_i64("SYNCHRONOUS").expect("synchronous"), 2);
    assert_eq!(store.pragma_i64("FOREIGN_KEYS").expect("foreign_keys"), 1);
    assert_eq!(
        store.pragma_i64("BUSY_TIMEOUT").expect("busy_timeout"),
        5000
    );
}

#[test]
fn database_file_and_directory_are_private() {
    let scratch = Scratch::new("perms");
    let db = scratch.db();
    let _store = Store::open(&db, Some("amd")).expect("open");
    let file_mode = std::fs::metadata(&db).expect("file").permissions().mode() & 0o777;
    let dir_mode = std::fs::metadata(db.parent().expect("parent"))
        .expect("dir")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(file_mode, 0o600, "database file mode");
    assert_eq!(dir_mode, 0o700, "database parent dir mode");
}

#[test]
fn the_store_id_is_sixteen_hex_chars_and_survives_reopen() {
    let scratch = Scratch::new("store-id");
    let db = scratch.db();
    let first = {
        let store = Store::open(&db, Some("amd")).expect("open");
        store.store_id().to_owned()
    };
    assert_eq!(first.len(), 16);
    assert!(first.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let store = Store::open(&db, None).expect("reopen");
    assert_eq!(store.store_id(), first);
}

#[test]
fn two_fresh_databases_get_different_store_ids() {
    let a = Store::open_in_memory("amd").expect("a");
    let b = Store::open_in_memory("amd").expect("b");
    assert_ne!(a.store_id(), b.store_id());
    assert_eq!(a.store_id().len(), 16);
}

#[test]
fn fresh_open_without_a_node_uses_a_valid_hostname() {
    let scratch = Scratch::new("hostname");
    let store = Store::open(&scratch.db(), None).expect("open");
    assert!(
        dulynoted_store::valid_name(store.node()),
        "node {:?}",
        store.node()
    );
}

#[test]
fn reopening_keeps_the_node_and_another_node_is_an_error() {
    let scratch = Scratch::new("node-mismatch");
    let db = scratch.db();
    {
        let _store = Store::open(&db, Some("amd")).expect("open");
    }
    let store = Store::open(&db, None).expect("reopen");
    assert_eq!(store.node(), "amd");
    drop(store);
    match Store::open(&db, Some("laptop")) {
        Err(Error::NodeMismatch { stored, given }) => {
            assert_eq!(stored, "amd");
            assert_eq!(given, "laptop");
        }
        Ok(_) => panic!("expected NodeMismatch, got a store"),
        Err(other) => panic!("expected NodeMismatch, got {other}"),
    }
}

#[test]
fn an_invalid_node_name_is_rejected() {
    let scratch = Scratch::new("bad-node");
    assert!(matches!(
        Store::open(&scratch.db(), Some("two words")),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn pragma_i64_refuses_names_that_are_not_plain_pragmas() {
    let store = Store::open_in_memory("amd").expect("open");
    assert!(matches!(
        store.pragma_i64("synchronous"),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        store.pragma_i64("SYNCHRONOUS; DROP TABLE notes"),
        Err(Error::Invalid(_))
    ));
    assert!(matches!(store.pragma_i64(""), Err(Error::Invalid(_))));
}

#[test]
fn a_fresh_database_is_empty_and_head_rev_starts_at_zero() {
    let scratch = Scratch::new("fresh");
    let db = scratch.db();
    drop(Store::open(&db, Some("amd")).expect("open"));
    let store = Store::open(&db, Some("amd")).expect("reopen");
    let stats = store.stats().expect("stats");
    assert_eq!(stats.total, 0);
    assert_eq!(stats.deleted, 0);
    assert_eq!(store.head_rev().expect("rev"), 0);
    assert_eq!(stats.node, "amd");
    assert_eq!(stats.store_id, store.store_id());
}

#[test]
fn two_stores_on_one_file_see_each_others_writes() {
    let scratch = Scratch::new("two-conns");
    let db = scratch.db();
    let mut a = Store::open(&db, Some("amd")).expect("open a");
    let mut b = Store::open(&db, Some("amd")).expect("open b");
    let epoch = common::EPOCH;
    a.put("from-a", "one", epoch, "cli", epoch).expect("a put");
    b.put("from-b", "two", epoch, "cli", epoch + 1)
        .expect("b put");
    assert!(
        b.get("from-a").expect("b get").is_some(),
        "b must see a's row"
    );
    assert!(
        a.get("from-b").expect("a get").is_some(),
        "a must see b's row"
    );
    // Both keep writing: WAL plus the busy timeout, no SQLITE_BUSY.
    for index in 0..20 {
        let id = format!("a-{index}");
        a.put(&id, "x", epoch, "cli", epoch + index)
            .expect("a write");
        let id = format!("b-{index}");
        b.put(&id, "y", epoch, "cli", epoch + index)
            .expect("b write");
    }
    assert_eq!(a.stats().expect("stats").total, 42);
    assert_eq!(b.stats().expect("stats").total, 42);
    assert_eq!(a.head_rev().expect("rev"), b.head_rev().expect("rev"));
}

#[test]
fn open_existing_refuses_a_missing_file_and_creates_nothing() {
    let scratch = Scratch::new("existing");
    let db = scratch.db();
    match Store::open_existing(&db, Some("amd")) {
        Err(Error::Missing(path)) => assert_eq!(path, db),
        Err(other) => panic!("expected Error::Missing, got {other}"),
        Ok(_) => panic!("expected Error::Missing, got a store"),
    }
    assert!(!db.exists(), "open_existing created {}", db.display());
    assert!(
        !db.parent().expect("parent").exists(),
        "open_existing created the directory"
    );

    // Once the file exists it opens like any other, under the node it remembers.
    {
        let store = Store::open(&db, Some("amd")).expect("open");
        assert_eq!(store.node(), "amd");
    }
    let store = Store::open_existing(&db, None).expect("open existing");
    assert_eq!(store.node(), "amd");
}

#[test]
fn racing_first_opens_agree_on_one_store_id_and_node() {
    let scratch = Scratch::new("race");
    for round in 0..30 {
        let path = scratch.path.join(format!("round-{round}.db"));
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let mut workers = Vec::new();
        for index in 0..8 {
            let path = path.clone();
            let barrier = barrier.clone();
            workers.push(std::thread::spawn(move || {
                // Eight names on a fresh file: exactly one creates it, the rest disagree.
                barrier.wait();
                Store::open(&path, Some(&format!("node{index}")))
                    .map(|store| (store.node().to_owned(), store.store_id().to_owned()))
            }));
        }
        let mut opened: Vec<(String, String)> = Vec::new();
        let mut mismatched = 0;
        for worker in workers {
            match worker.join().expect("the opener thread") {
                Ok(store) => opened.push(store),
                Err(Error::NodeMismatch { .. }) => mismatched += 1,
                Err(other) => panic!("round {round}: unexpected {other}"),
            }
        }
        assert_eq!(opened.len(), 1, "round {round}: {opened:?}");
        assert_eq!(mismatched, 7, "round {round}");
        let store = Store::open_existing(&path, None).expect("reopen");
        assert_eq!(
            (store.node(), store.store_id()),
            (opened[0].0.as_str(), opened[0].1.as_str())
        );
    }
}
