//! The note model under replication: two machines editing, deleting and reviving one note,
//! and a handled mark that travels on its own register. All over the in-memory session pipe.
use std::sync::Mutex;

use dulynoted_store::Store;
use dulynoted_store::{Delete, Put, SetHandled};

use crate::support::{EPOCH, Scratch, create, delete, handle, open, pair, put};

fn text(store: &Mutex<Store>, id: &str) -> Option<String> {
    store
        .lock()
        .expect("lock")
        .get(id)
        .expect("get")
        .map(|note| note.text)
}

#[tokio::test]
async fn a_later_edit_on_the_other_machine_wins_everywhere() {
    let scratch = Scratch::new("edit");
    let a = Mutex::new(open(&scratch.at("a"), "amd"));
    let b = Mutex::new(open(&scratch.at("b"), "mac"));
    create(&mut a.lock().expect("lock"), "X", "first words", EPOCH);
    pair(&a, "peer-b", &b, "peer-a", EPOCH + 10).await;

    // B rewrites the note after it has seen A's version; the later stamp must win on both.
    assert_eq!(
        put(
            &mut b.lock().expect("lock"),
            "X",
            "second words",
            EPOCH + 1_000
        ),
        Put::Edited
    );
    pair(&a, "peer-b", &b, "peer-a", EPOCH + 2_000).await;

    assert_eq!(text(&a, "X").as_deref(), Some("second words"));
    assert_eq!(text(&b, "X").as_deref(), Some("second words"));
    let (stamp_a, stamp_b) = {
        let a = a.lock().expect("lock");
        let b = b.lock().expect("lock");
        (
            a.get("X").expect("get").expect("note").edit,
            b.get("X").expect("get").expect("note").edit,
        )
    };
    assert_eq!(
        stamp_a, stamp_b,
        "both machines hold the same content register"
    );

    // A edit made afterwards on A wins again, in the other direction.
    assert_eq!(
        put(
            &mut a.lock().expect("lock"),
            "X",
            "third words",
            EPOCH + 3_000
        ),
        Put::Edited
    );
    pair(&a, "peer-b", &b, "peer-a", EPOCH + 4_000).await;
    assert_eq!(text(&a, "X").as_deref(), Some("third words"));
    assert_eq!(text(&b, "X").as_deref(), Some("third words"));
}

#[tokio::test]
async fn an_edit_after_a_delete_brings_the_note_back_on_both() {
    let scratch = Scratch::new("revive");
    let a = Mutex::new(open(&scratch.at("a"), "amd"));
    let b = Mutex::new(open(&scratch.at("b"), "mac"));
    create(&mut a.lock().expect("lock"), "X", "spoken words", EPOCH);
    pair(&a, "peer-b", &b, "peer-a", EPOCH + 10).await;

    assert_eq!(
        delete(&mut a.lock().expect("lock"), "X", EPOCH + 100),
        Delete::Deleted
    );
    assert_eq!(
        put(
            &mut b.lock().expect("lock"),
            "X",
            "restored words",
            EPOCH + 200
        ),
        Put::Edited
    );
    pair(&a, "peer-b", &b, "peer-a", EPOCH + 300).await;

    assert_eq!(text(&a, "X").as_deref(), Some("restored words"));
    assert_eq!(text(&b, "X").as_deref(), Some("restored words"));
    assert_eq!(a.lock().expect("lock").stats().expect("stats").deleted, 0);
    assert_eq!(b.lock().expect("lock").stats().expect("stats").deleted, 0);
    let created = a
        .lock()
        .expect("lock")
        .get("X")
        .expect("get")
        .expect("note")
        .created_ms;
    assert_eq!(
        created, EPOCH,
        "the note keeps the creation time it was made with"
    );
}

#[tokio::test]
async fn an_edit_before_a_delete_is_removed_on_both() {
    let scratch = Scratch::new("delete");
    let a = Mutex::new(open(&scratch.at("a"), "amd"));
    let b = Mutex::new(open(&scratch.at("b"), "mac"));
    create(&mut a.lock().expect("lock"), "X", "spoken words", EPOCH);
    pair(&a, "peer-b", &b, "peer-a", EPOCH + 10).await;

    assert_eq!(
        put(
            &mut b.lock().expect("lock"),
            "X",
            "edited words",
            EPOCH + 100
        ),
        Put::Edited
    );
    assert_eq!(
        delete(&mut a.lock().expect("lock"), "X", EPOCH + 200),
        Delete::Deleted
    );
    pair(&a, "peer-b", &b, "peer-a", EPOCH + 300).await;

    assert_eq!(text(&a, "X"), None, "the later delete wins on A");
    assert_eq!(text(&b, "X"), None, "and on B, which edited first");
    assert_eq!(a.lock().expect("lock").stats().expect("stats").deleted, 1);
    assert_eq!(b.lock().expect("lock").stats().expect("stats").deleted, 1);
}

#[tokio::test]
async fn a_handled_mark_travels_independently_of_the_text() {
    let scratch = Scratch::new("handled");
    let a = Mutex::new(open(&scratch.at("a"), "amd"));
    let b = Mutex::new(open(&scratch.at("b"), "mac"));
    create(&mut a.lock().expect("lock"), "X", "spoken words", EPOCH);
    pair(&a, "peer-b", &b, "peer-a", EPOCH + 10).await;

    assert_eq!(
        handle(
            &mut a.lock().expect("lock"),
            "X",
            "filed under work",
            EPOCH + 100
        ),
        SetHandled::Changed
    );
    // B rewrites the text after the mark was made; the registers must not interfere.
    assert_eq!(
        put(
            &mut b.lock().expect("lock"),
            "X",
            "better words",
            EPOCH + 200
        ),
        Put::Edited
    );
    pair(&a, "peer-b", &b, "peer-a", EPOCH + 300).await;

    let (note_a, note_b) = {
        let a = a
            .lock()
            .expect("lock")
            .get("X")
            .expect("get")
            .expect("note");
        let b = b
            .lock()
            .expect("lock")
            .get("X")
            .expect("get")
            .expect("note");
        (a, b)
    };
    assert_eq!(note_a, note_b);
    assert_eq!(
        note_a.text, "better words",
        "B's later edit owns the content register"
    );
    assert_eq!(note_a.handled_outcome.as_deref(), Some("filed under work"));
    assert_eq!(note_a.handled_ms, Some(EPOCH + 100));
    assert_eq!(note_a.handled, note_b.handled);

    // Clearing the mark is also its own row, and also travels alone.
    assert_eq!(
        b.lock()
            .expect("lock")
            .set_handled("X", None, EPOCH + 400)
            .expect("unhandle"),
        SetHandled::Changed
    );
    pair(&a, "peer-b", &b, "peer-a", EPOCH + 500).await;
    let note_a = a
        .lock()
        .expect("lock")
        .get("X")
        .expect("get")
        .expect("note");
    assert_eq!(note_a.handled_ms, None);
    assert_eq!(note_a.handled_outcome, None);
    assert_eq!(
        note_a.text, "better words",
        "the content register did not move"
    );
}

#[tokio::test]
async fn editing_the_same_note_on_both_sides_converges_to_one_text() {
    let scratch = Scratch::new("split");
    let a = Mutex::new(open(&scratch.at("a"), "amd"));
    let b = Mutex::new(open(&scratch.at("b"), "mac"));
    create(&mut a.lock().expect("lock"), "X", "original", EPOCH);
    pair(&a, "peer-b", &b, "peer-a", EPOCH + 10).await;

    // Same wall clock on both, so only the node tie-break in the stamp separates them.
    assert_eq!(
        put(&mut a.lock().expect("lock"), "X", "from amd", EPOCH + 1_000),
        Put::Edited
    );
    assert_eq!(
        put(&mut b.lock().expect("lock"), "X", "from mac", EPOCH + 1_000),
        Put::Edited
    );
    pair(&a, "peer-b", &b, "peer-a", EPOCH + 2_000).await;

    let (from_a, from_b) = (text(&a, "X"), text(&b, "X"));
    assert_eq!(from_a, from_b, "both machines pick the same version");
    assert!(from_a.as_deref() == Some("from amd") || from_a.as_deref() == Some("from mac"));
}
