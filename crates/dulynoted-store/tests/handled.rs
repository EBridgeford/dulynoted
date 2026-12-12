//! The handled register: compare-and-set outcomes, trimming, a persisted clock and state
//! that survives close/reopen.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use dulynoted_store::{MAX_OUTCOME, SetHandled, Store};

use common::{EPOCH, Scratch};

fn store_with_note() -> (Store, String) {
    let mut store = Store::open_in_memory("amd").expect("open");
    store
        .put("n1", "buy milk", EPOCH, "cli", EPOCH)
        .expect("put");
    (store, "n1".to_owned())
}

#[test]
fn handling_sets_the_register_and_bumps_only_the_rev() {
    let (mut store, id) = store_with_note();
    let before = store.get(&id).expect("get").expect("note");
    assert_eq!(
        store
            .set_handled(&id, Some("bought milk"), EPOCH + 100)
            .expect("handle"),
        SetHandled::Changed
    );
    let after = store.get(&id).expect("get").expect("note");
    assert_eq!(after.handled_ms, Some(EPOCH + 100));
    assert_eq!(after.handled_outcome.as_deref(), Some("bought milk"));
    assert!(
        after.handled > before.handled,
        "the handled stamp is a fresh event"
    );
    assert_eq!(after.text, before.text);
    assert_eq!(after.origin, before.origin);
    assert_eq!(after.edited_ms, before.edited_ms);
    assert_eq!(
        after.edit, before.edit,
        "handling leaves the content register alone"
    );
    assert_eq!(store.head_rev().expect("rev"), 2);
}

#[test]
fn handling_twice_is_unchanged_and_keeps_the_first_outcome() {
    let (mut store, id) = store_with_note();
    store
        .set_handled(&id, Some("first"), EPOCH + 100)
        .expect("handle");
    let handled = store.get(&id).expect("get").expect("note");
    assert_eq!(
        store
            .set_handled(&id, Some("second"), EPOCH + 200)
            .expect("handle"),
        SetHandled::Unchanged
    );
    let after = store.get(&id).expect("get").expect("note");
    assert_eq!(after.handled_outcome.as_deref(), Some("first"));
    assert_eq!(after.handled_ms, Some(EPOCH + 100));
    assert_eq!(after.handled, handled.handled);
    assert_eq!(
        store.head_rev().expect("rev"),
        2,
        "an unchanged handle takes no rev"
    );
}

#[test]
fn unhandling_clears_the_register_and_repeats_as_unchanged() {
    let (mut store, id) = store_with_note();
    store
        .set_handled(&id, Some("done"), EPOCH + 100)
        .expect("handle");
    let handled = store.get(&id).expect("get").expect("note");
    assert_eq!(
        store.set_handled(&id, None, EPOCH + 200).expect("unhandle"),
        SetHandled::Changed
    );
    let undone = store.get(&id).expect("get").expect("note");
    assert_eq!(undone.handled_ms, None);
    assert_eq!(undone.handled_outcome, None);
    assert!(undone.handled > handled.handled, "an undo is a fresh event");
    assert_eq!(
        store.set_handled(&id, None, EPOCH + 300).expect("unhandle"),
        SetHandled::Unchanged
    );
    // Handled again after an undo, this time without text.
    assert_eq!(
        store
            .set_handled(&id, Some(""), EPOCH + 400)
            .expect("handle"),
        SetHandled::Changed
    );
    let handled = store.get(&id).expect("get").expect("note");
    assert_eq!(handled.handled_ms, Some(EPOCH + 400));
    assert_eq!(
        handled.handled_outcome.as_deref(),
        Some(""),
        "an empty outcome means handled"
    );
}

#[test]
fn the_outcome_is_trimmed_and_capped() {
    let (mut store, id) = store_with_note();
    store
        .set_handled(&id, Some("  spaced  "), EPOCH + 1)
        .expect("handle");
    assert_eq!(
        store
            .get(&id)
            .expect("get")
            .expect("note")
            .handled_outcome
            .as_deref(),
        Some("spaced")
    );
    let mut store = Store::open_in_memory("amd").expect("open");
    store.put("n2", "x", EPOCH, "cli", EPOCH).expect("put");
    let long = "o".repeat(MAX_OUTCOME + 1);
    assert!(store.set_handled("n2", Some(&long), EPOCH).is_err());
    assert_eq!(
        store.get("n2").expect("get").expect("note").handled_ms,
        None,
        "nothing written"
    );
}

#[test]
fn set_handled_reports_not_found_for_absent_and_deleted_notes() {
    let (mut store, id) = store_with_note();
    assert_eq!(
        store.set_handled("nope", Some("x"), EPOCH).expect("handle"),
        SetHandled::NotFound
    );
    store.delete(&id, "cli", EPOCH + 10).expect("delete");
    assert_eq!(
        store
            .set_handled(&id, Some("x"), EPOCH + 20)
            .expect("handle"),
        SetHandled::NotFound
    );
    assert_eq!(
        store.set_handled(&id, None, EPOCH + 30).expect("unhandle"),
        SetHandled::NotFound
    );
}

#[test]
fn the_handled_stamp_strictly_increases_even_when_the_clock_goes_backwards() {
    let (mut store, id) = store_with_note();
    let mut seen = store.get(&id).expect("get").expect("note").edit;
    for (index, now) in [EPOCH + 100, EPOCH - 1_000, EPOCH - 2_000, EPOCH + 1]
        .into_iter()
        .enumerate()
    {
        // Alternate handle/unhandle so each call actually changes something.
        let outcome = if index % 2 == 0 { Some("done") } else { None };
        assert_eq!(
            store.set_handled(&id, outcome, now).expect("set_handled"),
            SetHandled::Changed
        );
        let stamp = store.get(&id).expect("get").expect("note").handled;
        assert!(
            stamp > seen,
            "step {index}: {stamp:?} must be greater than {seen:?}"
        );
        seen = stamp;
    }
}

#[test]
fn the_handled_clock_and_rev_survive_close_and_reopen() {
    let scratch = Scratch::new("persisted-clock");
    let db = scratch.db();
    let (first_stamp, first_rev);
    {
        let mut store = Store::open(&db, Some("amd")).expect("open");
        store
            .put("n1", "one", EPOCH, "cli", EPOCH + 10_000)
            .expect("put");
        store
            .set_handled("n1", Some("done"), EPOCH + 10_000)
            .expect("handle");
        first_stamp = store.get("n1").expect("get").expect("note").handled;
        first_rev = store.head_rev().expect("rev");
        assert_eq!(first_rev, 2);
    }
    let mut store = Store::open(&db, None).expect("reopen");
    assert_eq!(store.head_rev().expect("rev"), first_rev, "rev survives");
    // A clock two hours behind the persisted one still has to tick up.
    store
        .put("n2", "two", EPOCH, "cli", EPOCH - 7_200_000)
        .expect("put");
    let stamp = store.get("n2").expect("get").expect("note").edit;
    assert!(
        stamp > first_stamp,
        "{stamp:?} must be greater than persisted {first_stamp:?}"
    );
    assert_eq!(store.head_rev().expect("rev"), first_rev + 1);
}
