//! get/list/stats ordering, filtering and counters.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use dulynoted_store::{Status, Store};

use common::{EPOCH, ids};

fn populated() -> Store {
    let mut store = Store::open_in_memory("amd").expect("open");
    // Inserted out of created order on purpose.
    store
        .put("b", "second", EPOCH + 2_000, "cli", EPOCH)
        .expect("put b");
    store
        .put("a", "first", EPOCH + 1_000, "cli", EPOCH + 1)
        .expect("put a");
    store
        .put("c", "third", EPOCH + 3_000, "cli", EPOCH + 2)
        .expect("put c");
    store
        .set_handled("b", Some("done"), EPOCH + 3)
        .expect("handle b");
    store
        .put("d", "gone", EPOCH + 4_000, "cli", EPOCH + 4)
        .expect("put d");
    store.delete("d", "cli", EPOCH + 5).expect("delete d");
    store
}

#[test]
fn unhandled_is_oldest_first_and_handled_and_all_are_newest_first() {
    let store = populated();
    assert_eq!(
        ids(store.list(Status::Unhandled, 10).expect("list")),
        ["a", "c"]
    );
    assert_eq!(ids(store.list(Status::Handled, 10).expect("list")), ["b"]);
    assert_eq!(
        ids(store.list(Status::All, 10).expect("list")),
        ["c", "b", "a"]
    );
    assert_eq!(
        ids(store.list(Status::All, 2).expect("list")),
        ["c", "b"],
        "limit"
    );
    assert!(
        store.list(Status::All, 0).expect("list").is_empty(),
        "limit 0"
    );
}

#[test]
fn ties_on_created_ms_break_by_id() {
    let mut store = Store::open_in_memory("amd").expect("open");
    for id in ["c", "a", "b"] {
        store.put(id, "same", EPOCH, "cli", EPOCH).expect("put");
    }
    assert_eq!(
        ids(store.list(Status::Unhandled, 10).expect("list")),
        ["a", "b", "c"]
    );
    assert_eq!(
        ids(store.list(Status::All, 10).expect("list")),
        ["a", "b", "c"]
    );
}

#[test]
fn get_returns_none_for_a_missing_or_deleted_note() {
    let store = populated();
    assert!(store.get("nope").expect("get").is_none());
    assert!(
        store.get("d").expect("get").is_none(),
        "deleted notes are not live"
    );
    assert_eq!(store.get("a").expect("get").expect("present").text, "first");
}

#[test]
fn stats_count_live_handled_unhandled_and_deleted() {
    let store = populated();
    let stats = store.stats().expect("stats");
    assert_eq!(stats.total, 3, "live notes only");
    assert_eq!(stats.unhandled, 2);
    assert_eq!(stats.handled, 1);
    assert_eq!(stats.deleted, 1);
    assert_eq!(stats.total, stats.unhandled + stats.handled);
    assert_eq!(stats.node, "amd");
    assert_eq!(stats.store_id, store.store_id());
    // Four puts, one handle, one delete.
    assert_eq!(stats.head_rev, 6);
    assert_eq!(store.head_rev().expect("rev"), 6);
}
