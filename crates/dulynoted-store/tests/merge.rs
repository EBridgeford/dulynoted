//! The pure merge of two versions, the batch merge, and the local change feed.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use dulynoted_store::{Error, Hlc, MAX_OUTCOME, MAX_TEXT, MergeStats, Note, Store, merge_notes};

use common::{EPOCH, all_notes, remote_note};

fn store() -> Store {
    Store::open_in_memory("amd").expect("open")
}

#[test]
fn merge_notes_takes_the_greater_edit_stamp() {
    let older = remote_note("n1", "older", "a", "node-a", EPOCH + 100);
    let mut newer = older.clone();
    newer.text = "newer".to_owned();
    newer.edited_ms = EPOCH + 200;
    newer.edit = Hlc::new(EPOCH + 200, 0, "node-b");
    assert_eq!(merge_notes(&older, &newer), newer);
    assert_eq!(merge_notes(&newer, &older), newer);
}

#[test]
fn merge_notes_breaks_equal_edit_stamps_by_value() {
    let a = remote_note("n1", "alpha", "a", "node", EPOCH);
    let mut b = a.clone();
    b.text = "beta".to_owned();
    assert_eq!(merge_notes(&a, &b), b);
    assert_eq!(merge_notes(&b, &a), b);
    // A tombstone outranks live text at the same stamp, so both sides agree.
    let mut deleted = a.clone();
    deleted.text = String::new();
    deleted.deleted = true;
    assert!(merge_notes(&a, &deleted).deleted);
    assert!(merge_notes(&deleted, &a).deleted);
    assert_eq!(merge_notes(&a, &deleted).text, "");
}

#[test]
fn merge_notes_takes_the_greater_handled_stamp_independently() {
    let mut current = remote_note("n1", "old text", "a", "node-a", EPOCH + 100);
    current.handled = Hlc::new(EPOCH + 100, 0, "node-a");
    current.handled_ms = Some(EPOCH + 100);
    current.handled_outcome = Some("old".to_owned());
    let mut remote = current.clone();
    remote.text = "new text".to_owned();
    remote.edited_ms = EPOCH + 200;
    remote.edit = Hlc::new(EPOCH + 200, 0, "node-b");
    remote.handled = Hlc::new(EPOCH + 50, 0, "node-b");
    remote.handled_ms = None;
    remote.handled_outcome = None;
    let merged = merge_notes(&current, &remote);
    assert_eq!(
        merged.text, "new text",
        "content from the greater edit stamp"
    );
    assert_eq!(
        merged.handled_outcome.as_deref(),
        Some("old"),
        "handled from the greater handled stamp"
    );
    assert_eq!(merge_notes(&remote, &current), merged);
}

#[test]
fn merge_notes_breaks_equal_handled_stamps_by_value() {
    let a = remote_note("n1", "text", "a", "node", EPOCH);
    let mut unhandled = a.clone();
    unhandled.handled = Hlc::new(EPOCH + 10, 0, "node");
    unhandled.handled_ms = None;
    unhandled.handled_outcome = None;
    let mut handled = a.clone();
    handled.handled = Hlc::new(EPOCH + 10, 0, "node");
    handled.handled_ms = Some(EPOCH + 5);
    handled.handled_outcome = Some("x".to_owned());
    assert_eq!(
        merge_notes(&unhandled, &handled).handled_ms,
        Some(EPOCH + 5)
    );
    assert_eq!(
        merge_notes(&handled, &unhandled).handled_ms,
        Some(EPOCH + 5)
    );
}

#[test]
fn merge_inserts_updates_and_reports_unchanged() {
    let mut store = store();
    let row = remote_note("n1", "from a peer", "phone", "peer", EPOCH + 1_000);
    assert_eq!(
        store
            .merge(std::slice::from_ref(&row), EPOCH + 2_000)
            .expect("merge"),
        MergeStats {
            inserted: 1,
            updated: 0,
            unchanged: 0
        }
    );
    assert_eq!(store.get("n1").expect("get"), Some(row.clone()));
    let head = store.head_rev().expect("rev");
    assert_eq!(
        store
            .merge(std::slice::from_ref(&row), EPOCH + 2_000)
            .expect("merge"),
        MergeStats {
            inserted: 0,
            updated: 0,
            unchanged: 1
        }
    );
    assert_eq!(
        store.head_rev().expect("rev"),
        head,
        "an unchanged merge takes no rev"
    );

    // A greater edit stamp replaces the content and lands on the feed at a new rev.
    let mut newer = row.clone();
    newer.text = "newer".to_owned();
    newer.edited_ms = EPOCH + 3_000;
    newer.edit = Hlc::new(EPOCH + 3_000, 0, "peer");
    assert_eq!(
        store
            .merge(std::slice::from_ref(&newer), EPOCH + 4_000)
            .expect("merge"),
        MergeStats {
            inserted: 0,
            updated: 1,
            unchanged: 0
        }
    );
    assert_eq!(store.get("n1").expect("get").expect("note").text, "newer");
    let (changed, _) = store.changes_since(head, 10).expect("changes");
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].note.text, "newer");
    // The older row changes nothing now.
    assert_eq!(
        store
            .merge(std::slice::from_ref(&row), EPOCH + 4_000)
            .expect("merge"),
        MergeStats {
            inserted: 0,
            updated: 0,
            unchanged: 1
        }
    );
}

#[test]
fn merge_rejects_the_whole_batch_on_any_invalid_row() {
    let mut store = store();
    let good = remote_note("ok", "fine", "phone", "peer", EPOCH);
    let mut bad_id = remote_note("also-ok", "fine", "phone", "peer", EPOCH);
    bad_id.id = "bad id".to_owned();
    assert!(store.merge(&[good.clone(), bad_id], EPOCH).is_err());
    assert_eq!(store.stats().expect("stats").total, 0, "nothing applied");
    assert_eq!(store.head_rev().expect("rev"), 0, "no rev handed out");
    assert!(store.get("ok").expect("get").is_none());

    let mut empty_text = remote_note("x", "fine", "phone", "peer", EPOCH);
    empty_text.text = String::new();
    assert!(
        store.merge(&[empty_text], EPOCH).is_err(),
        "live note without text"
    );

    let mut huge_text = remote_note("x", "fine", "phone", "peer", EPOCH);
    huge_text.text = "x".repeat(MAX_TEXT + 1);
    assert!(store.merge(&[huge_text], EPOCH).is_err(), "oversized text");

    let mut tombstone_with_text = remote_note("x", "fine", "phone", "peer", EPOCH);
    tombstone_with_text.deleted = true;
    assert!(
        store.merge(&[tombstone_with_text], EPOCH).is_err(),
        "tombstone with text"
    );

    let mut bad_origin = remote_note("x", "fine", "phone", "peer", EPOCH);
    bad_origin.origin = "two words".to_owned();
    assert!(store.merge(&[bad_origin], EPOCH).is_err(), "invalid origin");

    let mut bad_edit_node = remote_note("x", "fine", "phone", "peer", EPOCH);
    bad_edit_node.edit.node = String::new();
    assert!(
        store.merge(&[bad_edit_node], EPOCH).is_err(),
        "invalid edit node"
    );

    let mut bad_handled_node = remote_note("x", "fine", "phone", "peer", EPOCH);
    bad_handled_node.handled.node = "two words".to_owned();
    assert!(
        store.merge(&[bad_handled_node], EPOCH).is_err(),
        "invalid handled node"
    );

    let mut huge_outcome = remote_note("x", "fine", "phone", "peer", EPOCH);
    huge_outcome.handled_ms = Some(EPOCH);
    huge_outcome.handled_outcome = Some("o".repeat(MAX_OUTCOME + 1));
    assert!(
        store.merge(&[huge_outcome], EPOCH).is_err(),
        "oversized outcome"
    );

    assert_eq!(
        store.stats().expect("stats").total,
        0,
        "still nothing applied"
    );
    assert_eq!(store.head_rev().expect("rev"), 0);
}

#[test]
fn changes_since_pages_by_rev_and_returns_the_last_cursor() {
    let mut store = store();
    for index in 0..5 {
        let id = format!("n{index}");
        store
            .put(&id, "text", EPOCH, "cli", EPOCH + index)
            .expect("put");
    }
    let (page, cursor) = store.changes_since(0, 2).expect("page");
    assert_eq!(
        page.iter()
            .map(|row| row.note.id.as_str())
            .collect::<Vec<_>>(),
        ["n0", "n1"]
    );
    assert_eq!(cursor, 2);
    let (page, cursor) = store.changes_since(cursor, 2).expect("page");
    assert_eq!(
        page.iter()
            .map(|row| row.note.id.as_str())
            .collect::<Vec<_>>(),
        ["n2", "n3"]
    );
    assert_eq!(cursor, 4);
    let (page, cursor) = store.changes_since(cursor, 2).expect("page");
    assert_eq!(
        page.iter()
            .map(|row| row.note.id.as_str())
            .collect::<Vec<_>>(),
        ["n4"]
    );
    assert_eq!(cursor, 5);
    let (page, cursor) = store.changes_since(cursor, 2).expect("page");
    assert!(page.is_empty());
    assert_eq!(cursor, 5, "an empty page leaves the cursor alone");
    let (page, cursor) = store.changes_since(0, 0).expect("page");
    assert!(page.is_empty());
    assert_eq!(cursor, 0);
}

#[test]
fn changes_since_includes_tombstones_and_the_latest_state_once() {
    let mut store = store();
    store.put("n1", "one", EPOCH, "cli", EPOCH).expect("put");
    store
        .put("n2", "two", EPOCH, "cli", EPOCH + 1)
        .expect("put");
    store
        .put("n1", "one again", EPOCH, "cli", EPOCH + 2)
        .expect("edit");
    store.delete("n2", "cli", EPOCH + 3).expect("delete");
    let (rows, cursor) = store.changes_since(0, 10).expect("changes");
    assert_eq!(cursor, 4);
    assert_eq!(rows.len(), 2, "each row appears once, at its latest rev");
    assert_eq!(rows[0].note.id, "n1");
    assert_eq!(rows[0].note.text, "one again");
    assert!(rows[1].note.deleted, "tombstones travel on the feed");
    assert_eq!(rows[1].note.text, "");
    assert_eq!(all_notes(&store).len(), 2);
}

#[test]
fn a_merged_stamp_makes_a_later_local_write_win() {
    let mut store = store();
    let remote = remote_note("n1", "remote", "peer", "peer-node", EPOCH + 1_000_000);
    store
        .merge(std::slice::from_ref(&remote), EPOCH)
        .expect("merge");
    // The local clock is far behind, but the merge absorbed the remote stamp.
    assert_eq!(
        store.put("n1", "local", EPOCH, "cli", EPOCH).expect("put"),
        dulynoted_store::Put::Edited
    );
    let note = store.get("n1").expect("get").expect("note");
    assert_eq!(note.text, "local");
    assert!(
        note.edit > remote.edit,
        "{:?} must be greater than {:?}",
        note.edit,
        remote.edit
    );
}

#[test]
fn a_remote_tombstone_replaces_live_text_when_its_stamp_is_greater() {
    let mut store = store();
    store.put("n1", "mine", EPOCH, "cli", EPOCH).expect("put");
    let mut tombstone = remote_note("n1", "", "peer", "peer-node", EPOCH + 5_000);
    tombstone.deleted = true;
    assert_eq!(
        store.merge(&[tombstone], EPOCH).expect("merge"),
        MergeStats {
            inserted: 0,
            updated: 1,
            unchanged: 0
        }
    );
    assert!(store.get("n1").expect("get").is_none());
}
const DAY: i64 = 86_400_000;

/// A peer stamp a day ahead is tolerated; anything past that rejects the whole page and is
/// never absorbed by the clock.
#[test]
fn a_row_stamped_far_in_the_future_is_refused_and_changes_nothing() {
    let mut store = store();
    store.put("n1", "mine", EPOCH, "cli", EPOCH).expect("put");
    let before = store.get("n1").expect("get").expect("note");
    let head = store.head_rev().expect("rev");
    let horizon = EPOCH + DAY;

    let mut poisoned: Vec<Note> = Vec::new();
    let mut row = remote_note("n1", "attacker", "peer", "peer", EPOCH + 1_000);
    row.edit = Hlc::new(horizon + 1, 0, "peer");
    poisoned.push(row);
    let mut row = remote_note("n1", "attacker", "peer", "peer", EPOCH + 1_000);
    row.handled = Hlc::new(horizon + 1, 0, "peer");
    poisoned.push(row);
    let mut row = remote_note("n1", "attacker", "peer", "peer", EPOCH + 1_000);
    row.created_ms = horizon + 1;
    poisoned.push(row);
    let mut row = remote_note("n1", "attacker", "peer", "peer", EPOCH + 1_000);
    row.edited_ms = horizon + 1;
    poisoned.push(row);
    let mut row = remote_note("n1", "attacker", "peer", "peer", EPOCH + 1_000);
    row.handled_ms = Some(horizon + 1);
    row.handled_outcome = Some("done".to_owned());
    poisoned.push(row);
    let mut row = remote_note("n1", "attacker", "peer", "peer", EPOCH + 1_000);
    row.created_ms = -1;
    poisoned.push(row);
    let mut row = remote_note("n1", "attacker", "peer", "peer", EPOCH + 1_000);
    row.edited_ms = -1;
    poisoned.push(row);
    let mut row = remote_note("n1", "attacker", "peer", "peer", EPOCH + 1_000);
    row.handled_ms = Some(-1);
    poisoned.push(row);

    for row in poisoned {
        assert!(
            matches!(
                store.merge(std::slice::from_ref(&row), EPOCH),
                Err(Error::Invalid(_))
            ),
            "{row:?}"
        );
        assert_eq!(
            store.get("n1").expect("get"),
            Some(before.clone()),
            "{row:?} changed the note"
        );
        assert_eq!(store.head_rev().expect("rev"), head, "{row:?} took a rev");
    }

    // The clock absorbed none of it: a local write still stamps at the injected now.
    store
        .put("n2", "after", EPOCH, "cli", EPOCH + 7)
        .expect("put");
    let note = store.get("n2").expect("get").expect("note");
    assert_eq!(note.edit.wall_millis, EPOCH + 7, "{note:?}");
}

#[test]
fn a_row_exactly_at_the_future_horizon_is_accepted() {
    let mut store = store();
    let row = remote_note("n1", "ahead", "peer", "peer", EPOCH + DAY);
    assert_eq!(store.merge(&[row], EPOCH).expect("merge").inserted, 1);
}

#[test]
fn a_month_old_row_is_accepted() {
    let mut store = store();
    let month = EPOCH - 30 * DAY;
    let mut row = remote_note("n1", "old news", "peer", "peer", month);
    row.created_ms = month;
    row.edited_ms = month;
    assert_eq!(store.merge(&[row], EPOCH).expect("merge").inserted, 1);
    assert_eq!(
        store.get("n1").expect("get").expect("note").text,
        "old news"
    );
}
