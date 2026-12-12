//! Local writes: put, delete and their validation, stamps and rev accounting.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use dulynoted_store::{Delete, Error, MAX_ID, MAX_TEXT, Put, Store};

use common::{EPOCH, remote_note};

fn open() -> Store {
    Store::open_in_memory("amd").expect("open")
}

#[test]
fn put_creates_a_note_with_matching_content_and_handled_stamps() {
    let mut store = open();
    assert_eq!(
        store
            .put("n1", "buy milk", EPOCH, "cli", EPOCH)
            .expect("put"),
        Put::Created
    );
    let note = store.get("n1").expect("get").expect("note");
    assert_eq!(note.id, "n1");
    assert_eq!(note.text, "buy milk");
    assert!(!note.deleted);
    assert_eq!(note.created_ms, EPOCH);
    assert_eq!(note.edited_ms, EPOCH);
    assert_eq!(note.origin, "cli");
    assert_eq!(note.edit.node, "amd");
    assert_eq!(note.handled_ms, None);
    assert_eq!(note.handled_outcome, None);
    assert_eq!(
        note.edit, note.handled,
        "a new note starts with the handled stamp equal to its edit stamp"
    );
    assert_eq!(store.head_rev().expect("rev"), 1);
}

#[test]
fn put_with_the_same_text_is_unchanged_and_touches_nothing() {
    let mut store = open();
    store.put("n1", "keep", EPOCH, "cli", EPOCH).expect("put");
    let before = store.get("n1").expect("get").expect("note");
    // A retry from another clock, origin and creation time: still the same text.
    assert_eq!(
        store
            .put("n1", "keep", EPOCH + 5_000, "mcp", EPOCH + 9_000)
            .expect("put"),
        Put::Unchanged
    );
    assert_eq!(store.get("n1").expect("get").expect("note"), before);
    assert_eq!(
        store.head_rev().expect("rev"),
        1,
        "an unchanged put takes no rev"
    );
}

#[test]
fn put_with_new_text_edits_in_place_and_keeps_created_ms() {
    let mut store = open();
    store.put("n1", "first", EPOCH, "cli", EPOCH).expect("put");
    let before = store.get("n1").expect("get").expect("note");
    assert_eq!(
        store
            .put("n1", "second", EPOCH + 8_000, "mcp", EPOCH + 2_000)
            .expect("put"),
        Put::Edited
    );
    let after = store.get("n1").expect("get").expect("note");
    assert_eq!(after.text, "second");
    assert_eq!(
        after.created_ms, before.created_ms,
        "an existing note keeps created_ms"
    );
    assert_eq!(after.edited_ms, EPOCH + 2_000);
    assert_eq!(after.origin, "mcp");
    assert!(after.edit > before.edit, "the edit stamp must advance");
    assert_eq!(
        after.handled, before.handled,
        "an edit leaves the handled register alone"
    );
    assert_eq!(store.head_rev().expect("rev"), 2);
}

#[test]
fn put_revives_a_deleted_note() {
    let mut store = open();
    store.put("n1", "one", EPOCH, "cli", EPOCH).expect("put");
    store.delete("n1", "cli", EPOCH + 1_000).expect("delete");
    let deleted = store.changes_since(0, 10).expect("changes").0.remove(0);
    assert!(deleted.note.deleted);
    assert_eq!(
        store
            .put("n1", "two", EPOCH + 9_000, "cli", EPOCH + 2_000)
            .expect("put"),
        Put::Edited
    );
    let note = store.get("n1").expect("get").expect("live note");
    assert!(!note.deleted);
    assert_eq!(note.text, "two");
    assert_eq!(
        note.created_ms, EPOCH,
        "the original creation time survives a revival"
    );
    assert!(
        note.edit > deleted.note.edit,
        "the revival is a later content write"
    );
    assert_eq!(store.head_rev().expect("rev"), 3);
}

#[test]
fn put_validates_id_text_and_origin() {
    let mut store = open();
    let long_id = "a".repeat(MAX_ID + 1);
    for id in ["", "has space", "semi;", "tab\t", long_id.as_str()] {
        assert!(
            store.put(id, "text", EPOCH, "cli", EPOCH).is_err(),
            "id {id:?}"
        );
    }
    let long_text = "x".repeat(MAX_TEXT + 1);
    for text in ["", long_text.as_str(), "   \n\t "] {
        assert!(
            store.put("n1", text, EPOCH, "cli", EPOCH).is_err(),
            "text {text:?}"
        );
    }
    let long_origin = "o".repeat(65);
    for origin in ["", "two words", "semi;", long_origin.as_str()] {
        assert!(
            store.put("n1", "text", EPOCH, origin, EPOCH).is_err(),
            "origin {origin:?}"
        );
    }
    assert_eq!(
        store.stats().expect("stats").total,
        0,
        "nothing was written"
    );
    assert_eq!(store.head_rev().expect("rev"), 0);
}

#[test]
fn put_accepts_the_largest_text() {
    let mut store = open();
    let text = "x".repeat(MAX_TEXT);
    assert_eq!(
        store.put("n1", &text, EPOCH, "cli", EPOCH).expect("put"),
        Put::Created
    );
    assert_eq!(
        store.get("n1").expect("get").expect("note").text.len(),
        MAX_TEXT
    );
}

#[test]
fn delete_clears_the_text_and_keeps_the_tombstone() {
    let mut store = open();
    store.put("n1", "one", EPOCH, "cli", EPOCH).expect("put");
    let before = store.get("n1").expect("get").expect("note");
    assert_eq!(
        store.delete("n1", "mcp", EPOCH + 1_000).expect("delete"),
        Delete::Deleted
    );
    assert_eq!(
        store.get("n1").expect("get"),
        None,
        "a tombstone is not a live note"
    );
    let (rows, cursor) = store.changes_since(0, 10).expect("changes");
    assert_eq!(rows.len(), 1);
    assert_eq!(cursor, 2);
    let note = &rows[0].note;
    assert!(note.deleted);
    assert_eq!(note.text, "", "the transcript is cleared");
    assert_eq!(note.origin, "mcp");
    assert_eq!(note.edited_ms, EPOCH + 1_000);
    assert!(note.edit > before.edit);
    assert_eq!(note.handled, before.handled);
    assert_eq!(store.head_rev().expect("rev"), 2);
}

#[test]
fn deleting_twice_is_unchanged_and_a_missing_note_is_not_found() {
    let mut store = open();
    store.put("n1", "one", EPOCH, "cli", EPOCH).expect("put");
    assert_eq!(
        store.delete("n1", "cli", EPOCH + 10).expect("delete"),
        Delete::Deleted
    );
    assert_eq!(
        store.delete("n1", "cli", EPOCH + 20).expect("delete"),
        Delete::Unchanged
    );
    assert_eq!(
        store.head_rev().expect("rev"),
        2,
        "an unchanged delete takes no rev"
    );
    assert_eq!(
        store.delete("nope", "cli", EPOCH).expect("delete"),
        Delete::NotFound
    );
    assert_eq!(store.head_rev().expect("rev"), 2);
}

#[test]
fn delete_validates_its_arguments() {
    let mut store = open();
    store.put("n1", "one", EPOCH, "cli", EPOCH).expect("put");
    assert!(store.delete("", "cli", EPOCH).is_err());
    assert!(store.delete("has space", "cli", EPOCH).is_err());
    assert!(store.delete("n1", "two words", EPOCH).is_err());
    assert!(
        store.get("n1").expect("get").is_some(),
        "nothing was deleted"
    );
}

#[test]
fn the_handled_register_survives_content_edits_and_deletion() {
    let mut store = open();
    store.put("n1", "one", EPOCH, "cli", EPOCH).expect("put");
    store
        .set_handled("n1", Some("done"), EPOCH + 100)
        .expect("handle");
    let handled = store.get("n1").expect("get").expect("note");
    store
        .put("n1", "two", EPOCH + 9_000, "cli", EPOCH + 200)
        .expect("edit");
    assert_eq!(
        store.get("n1").expect("get").expect("note").handled,
        handled.handled
    );
    store.delete("n1", "cli", EPOCH + 300).expect("delete");
    let (rows, _) = store.changes_since(0, 10).expect("changes");
    assert_eq!(rows[0].note.handled_outcome.as_deref(), Some("done"));
    assert_eq!(rows[0].note.handled, handled.handled);
}

#[test]
fn the_row_cap_counts_tombstones_and_refuses_a_new_row() {
    let mut store = open();
    store.set_max_notes(3);
    for id in ["n1", "n2", "n3"] {
        assert_eq!(
            store.put(id, "text", EPOCH, "cli", EPOCH).expect("put"),
            Put::Created
        );
    }
    // An edit reuses its row, so it still fits at the cap.
    assert_eq!(
        store
            .put("n1", "changed", EPOCH, "cli", EPOCH + 1)
            .expect("edit"),
        Put::Edited
    );
    // A tombstone still counts: it is a row, and it is kept forever.
    assert_eq!(
        store.delete("n3", "cli", EPOCH + 2).expect("delete"),
        Delete::Deleted
    );
    assert!(matches!(
        store.put("n4", "text", EPOCH, "cli", EPOCH + 3),
        Err(Error::Full)
    ));
    assert_eq!(store.stats().expect("stats").total, 2);

    // A merge that would cross the cap is refused whole; one that fits is applied.
    let row = remote_note("m1", "from a peer", "peer", "peer", EPOCH);
    assert!(matches!(
        store.merge(std::slice::from_ref(&row), EPOCH),
        Err(Error::Full)
    ));
    assert!(store.get("m1").expect("get").is_none());
    // An incoming update of a row that exists needs no new row.
    let row = remote_note("n1", "newer", "peer", "peer", EPOCH + 10);
    assert_eq!(store.merge(&[row], EPOCH + 10).expect("merge").updated, 1);
}
