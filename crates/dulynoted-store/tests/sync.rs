//! Two stores syncing through the change feed: convergence, delete versus edit, the handled
//! register, echoes and cursors.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use dulynoted_store::{MergeStats, Put, Store};

use common::{EPOCH, Scratch, all_notes, pull};

fn store(node: &str) -> Store {
    Store::open_in_memory(node).expect("open")
}

#[test]
fn two_stores_merging_edits_both_ways_converge() {
    let mut a = store("a");
    let mut b = store("b");
    a.put("n1", "from a", EPOCH, "cli", EPOCH + 2_000)
        .expect("a put");
    b.put("n1", "from b", EPOCH, "cli", EPOCH + 1_000)
        .expect("b put");
    let mut ab = 0;
    let mut ba = 0;
    pull(&a, &mut b, &mut ab, EPOCH + 3_000, 100);
    pull(&b, &mut a, &mut ba, EPOCH + 3_000, 100);
    let note_a = a.get("n1").expect("get").expect("a note");
    let note_b = b.get("n1").expect("get").expect("b note");
    assert_eq!(note_a, note_b);
    assert_eq!(note_a.text, "from a", "the later edit wins");
    assert_eq!(note_a.edit.node, "a");
    assert_eq!(all_notes(&a), all_notes(&b));
}

#[test]
fn a_later_edit_brings_back_a_deleted_note() {
    let mut a = store("a");
    let mut b = store("b");
    a.put("n1", "one", EPOCH, "cli", EPOCH).expect("put");
    let mut cursor = 0;
    pull(&a, &mut b, &mut cursor, EPOCH, 100);
    a.delete("n1", "cli", EPOCH + 1_000).expect("delete");
    assert_eq!(
        b.put("n1", "revived", EPOCH, "cli", EPOCH + 2_000)
            .expect("put"),
        Put::Edited
    );
    let mut ab = 0;
    let mut ba = 0;
    pull(&a, &mut b, &mut ab, EPOCH + 3_000, 100);
    pull(&b, &mut a, &mut ba, EPOCH + 3_000, 100);
    let note = a.get("n1").expect("get").expect("alive on a");
    assert_eq!(note.text, "revived");
    assert_eq!(a.get("n1").expect("get"), b.get("n1").expect("get"));
}

#[test]
fn a_later_delete_wins_over_an_earlier_edit() {
    let mut a = store("a");
    let mut b = store("b");
    a.put("n1", "one", EPOCH, "cli", EPOCH).expect("put");
    let mut cursor = 0;
    pull(&a, &mut b, &mut cursor, EPOCH, 100);
    assert_eq!(
        b.put("n1", "edited", EPOCH, "cli", EPOCH + 1_000)
            .expect("put"),
        Put::Edited
    );
    a.delete("n1", "cli", EPOCH + 2_000).expect("delete");
    let mut ab = 0;
    let mut ba = 0;
    pull(&a, &mut b, &mut ab, EPOCH + 3_000, 100);
    pull(&b, &mut a, &mut ba, EPOCH + 3_000, 100);
    assert!(a.get("n1").expect("get").is_none());
    assert!(b.get("n1").expect("get").is_none());
    assert_eq!(all_notes(&a), all_notes(&b));
    assert_eq!(all_notes(&a)[0].text, "", "the tombstone survived");
}

#[test]
fn the_handled_register_merges_independently_of_the_content() {
    let mut a = store("a");
    let mut b = store("b");
    a.put("n1", "one", EPOCH, "cli", EPOCH).expect("put");
    let mut cursor = 0;
    pull(&a, &mut b, &mut cursor, EPOCH, 100);
    a.set_handled("n1", Some("old outcome"), EPOCH + 100)
        .expect("handle");
    assert_eq!(
        b.put("n1", "two", EPOCH, "cli", EPOCH + 200).expect("put"),
        Put::Edited
    );
    let mut ab = 0;
    let mut ba = 0;
    pull(&a, &mut b, &mut ab, EPOCH + 300, 100);
    pull(&b, &mut a, &mut ba, EPOCH + 300, 100);
    let note = a.get("n1").expect("get").expect("note");
    assert_eq!(note.text, "two", "content follows the later edit");
    assert_eq!(note.handled_outcome.as_deref(), Some("old outcome"));
    assert_eq!(a.get("n1").expect("get"), b.get("n1").expect("get"));
    assert_eq!(all_notes(&a), all_notes(&b));
}

#[test]
fn an_echo_is_unchanged_and_bumps_no_rev() {
    let mut a = store("a");
    let mut b = store("b");
    a.put("n1", "hello", EPOCH, "cli", EPOCH).expect("put");
    let mut forward = 0;
    assert_eq!(
        pull(&a, &mut b, &mut forward, EPOCH + 1, 100),
        MergeStats {
            inserted: 1,
            updated: 0,
            unchanged: 0
        }
    );
    let head = a.head_rev().expect("rev");
    let mut back = 0;
    assert_eq!(
        pull(&b, &mut a, &mut back, EPOCH + 2, 100),
        MergeStats {
            inserted: 0,
            updated: 0,
            unchanged: 1
        }
    );
    assert_eq!(
        a.head_rev().expect("rev"),
        head,
        "the echo takes no rev on the original"
    );
    assert_eq!(a.get("n1").expect("get"), b.get("n1").expect("get"));
}

#[test]
fn a_row_changed_by_merge_gets_a_new_local_rev_for_a_third_store() {
    let mut a = store("a");
    let mut b = store("b");
    let mut c = store("c");
    a.put("n1", "from a", EPOCH, "cli", EPOCH + 1_000)
        .expect("a put");
    b.put("n1", "from b", EPOCH, "cli", EPOCH + 2_000)
        .expect("b put");
    c.put("n1", "from c", EPOCH, "cli", EPOCH + 500)
        .expect("c put");
    let c_head = c.head_rev().expect("rev");
    let mut bc = 0;
    pull(&b, &mut c, &mut bc, EPOCH + 4_000, 100);
    assert_eq!(c.get("n1").expect("get").expect("note").text, "from b");
    assert_eq!(
        c.head_rev().expect("rev"),
        c_head + 1,
        "the merge change got a new local rev"
    );
    let mut d = store("d");
    let mut cd = 0;
    let stats = pull(&c, &mut d, &mut cd, EPOCH + 5_000, 100);
    assert_eq!(stats.inserted, 1);
    assert_eq!(d.get("n1").expect("get"), c.get("n1").expect("get"));
}

#[test]
fn paged_sync_delivers_every_row_once() {
    let mut a = store("a");
    let mut b = store("b");
    for index in 0..7 {
        let id = format!("n{index}");
        a.put(&id, "text", EPOCH, "cli", EPOCH + index)
            .expect("put");
    }
    let mut cursor = 0;
    let stats = pull(&a, &mut b, &mut cursor, EPOCH + 100, 3);
    assert_eq!(stats.inserted, 7);
    assert_eq!(cursor, 7);
    assert_eq!(all_notes(&a), all_notes(&b));
}

#[test]
fn peer_cursors_start_at_zero_only_move_forward_and_survive_reopen() {
    let scratch = Scratch::new("cursors");
    let db = scratch.db();
    let mut store = Store::open(&db, Some("amd")).expect("open");
    assert_eq!(store.peer_cursors("peer").expect("cursors"), (0, 0));
    store
        .set_peer_cursors("peer", Some(5), Some(2), EPOCH)
        .expect("set");
    assert_eq!(store.peer_cursors("peer").expect("cursors"), (5, 2));
    store
        .set_peer_cursors("peer", Some(3), Some(9), EPOCH + 1)
        .expect("set");
    assert_eq!(
        store.peer_cursors("peer").expect("cursors"),
        (5, 9),
        "only forward"
    );
    store
        .set_peer_cursors("peer", None, None, EPOCH + 2)
        .expect("set");
    assert_eq!(store.peer_cursors("peer").expect("cursors"), (5, 9));
    drop(store);
    let store = Store::open(&db, Some("amd")).expect("reopen");
    assert_eq!(store.peer_cursors("peer").expect("cursors"), (5, 9));
}
