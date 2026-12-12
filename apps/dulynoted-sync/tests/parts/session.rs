//! The session halves over an in-memory pipe and two temp-file stores: full convergence, an
//! idle repeat, one changed row, concurrent handled marks, page sizes, a stream cut after the
//! first committed page and a stream cut mid-session.
use std::sync::Mutex;

use dulynoted_store::{Delete, SetHandled};
use dulynoted_sync::protocol::{self, Hello, Message, Page};
use dulynoted_sync::session::{PAGE, Session};

use crate::support::{
    EPOCH, Scratch, all, count, create, delete, deleted, handle, ids, live, open, pair,
};

/// Marks are taken from different wall clocks so the winner is deterministic.
const LATER: i64 = EPOCH + 10_000;

#[tokio::test]
async fn one_session_converges_then_a_repeat_transfers_nothing() {
    let scratch = Scratch::new("converge");
    let mut a = open(&scratch.at("a"), "amd");
    let mut b = open(&scratch.at("b"), "mac");
    create(&mut a, "X", "hello x", EPOCH);
    create(&mut a, "Y", "hello y", EPOCH + 1);
    assert_eq!(
        handle(&mut a, "Y", "already done", EPOCH + 2),
        SetHandled::Changed
    );
    create(&mut b, "Z", "hello z", EPOCH + 3);
    let a = Mutex::new(a);
    let b = Mutex::new(b);

    // A pulls Z, then pushes X, Y and Z (the row it just merged has a new local rev, so it
    // is echoed once; B merges that echo as unchanged).
    let (dialed, accepted) = pair(&a, "peer-b", &b, "peer-a", EPOCH + 10).await;
    assert_eq!(
        (dialed.pulled, dialed.pushed),
        (1, 3),
        "A pulls Z, pushes X, Y and the echo"
    );
    assert_eq!(
        (accepted.pulled, accepted.pushed),
        (3, 1),
        "B the mirror image"
    );

    let notes_a = all(&a.lock().expect("lock"));
    let notes_b = all(&b.lock().expect("lock"));
    assert_eq!(ids(&notes_a), ["X", "Y", "Z"]);
    assert_eq!(notes_a, notes_b, "identical fields on both sides");
    assert_eq!(notes_a[1].handled_outcome.as_deref(), Some("already done"));

    // Cursors: an idle pair moves no rows at all in either direction.
    let (dialed, accepted) = pair(&a, "peer-b", &b, "peer-a", EPOCH + 20).await;
    assert!(dialed.quiet(), "idle repeat pulled/pushed: {dialed:?}");
    assert!(accepted.quiet(), "idle repeat pulled/pushed: {accepted:?}");

    // One local change on A is exactly one row across the wire.
    {
        let mut guard = a.lock().expect("lock");
        assert_eq!(
            handle(&mut guard, "X", "filed", EPOCH + 30),
            SetHandled::Changed
        );
    }
    let (dialed, accepted) = pair(&a, "peer-b", &b, "peer-a", EPOCH + 40).await;
    assert_eq!((dialed.pulled, dialed.pushed), (0, 1));
    assert_eq!((accepted.pulled, accepted.pushed), (1, 0));
    assert_eq!(
        all(&b.lock().expect("lock"))[0].handled_outcome.as_deref(),
        Some("filed")
    );
    assert_eq!(all(&a.lock().expect("lock")), all(&b.lock().expect("lock")));
}

#[tokio::test]
async fn concurrent_handled_marks_converge_on_the_greater_stamp() {
    let scratch = Scratch::new("concurrent");
    let mut a = open(&scratch.at("a"), "amd");
    let b = open(&scratch.at("b"), "mac");
    create(&mut a, "X", "one note", EPOCH);
    let a = Mutex::new(a);
    let b = Mutex::new(b);
    pair(&a, "peer-b", &b, "peer-a", EPOCH + 10).await;

    // Both sides mark the same note, B with the later clock.
    {
        let mut guard = a.lock().expect("lock");
        assert_eq!(
            handle(&mut guard, "X", "handled on amd", LATER),
            SetHandled::Changed
        );
    }
    {
        let mut guard = b.lock().expect("lock");
        assert_eq!(
            handle(&mut guard, "X", "handled on mac", LATER + 5_000),
            SetHandled::Changed
        );
    }
    pair(&a, "peer-b", &b, "peer-a", EPOCH + 60).await;

    let notes_a = all(&a.lock().expect("lock"));
    let notes_b = all(&b.lock().expect("lock"));
    assert_eq!(notes_a, notes_b, "both machines hold the same register");
    assert_eq!(
        notes_a[0].handled_outcome.as_deref(),
        Some("handled on mac")
    );
    assert_eq!(notes_a[0].handled_ms, Some(LATER + 5_000));

    // And the convergence is stable: nothing moves again.
    let (dialed, accepted) = pair(&a, "peer-b", &b, "peer-a", EPOCH + 70).await;
    assert!(dialed.quiet() && accepted.quiet());
}

#[tokio::test]
async fn a_thousand_notes_page_in_five_pages() {
    let scratch = Scratch::new("pages");
    let mut a = open(&scratch.at("a"), "amd");
    for index in 0..1_000 {
        let id = format!("n{index:04}");
        create(&mut a, &id, "spoken note", EPOCH + index);
    }
    let a = Mutex::new(a);
    let b = Mutex::new(open(&scratch.at("b"), "mac"));

    let (dialed, accepted) = pair(&a, "peer-b", &b, "peer-a", EPOCH + 1_000).await;
    assert_eq!(dialed.pushed, 1_000);
    assert_eq!(dialed.pages_pushed, 5, "200 rows per page");
    assert_eq!(accepted.pulled, 1_000);
    assert_eq!(accepted.pages_pulled, 5);
    assert_eq!(count(&b), 1_000);
    assert_eq!(all(&a.lock().expect("lock")), all(&b.lock().expect("lock")));
}

/// A dialer that pushes exactly one page and then vanishes. What the acceptor committed is a
/// cursor in the middle of the other store's history, and the next session must start there.
#[tokio::test]
async fn a_session_cut_after_the_first_page_resumes_without_loss_or_duplication() {
    let scratch = Scratch::new("resume");
    let a = Mutex::new(open(&scratch.at("a"), "amd"));
    let mut b = open(&scratch.at("b"), "mac");
    for index in 0..450 {
        let id = format!("n{index:03}");
        create(&mut b, &id, "spoken note", EPOCH + index);
    }
    let b = Mutex::new(b);

    let (left, right) = tokio::io::duplex(1 << 16);
    let (mut left_read, mut left_write) = tokio::io::split(left);
    let (mut right_read, mut right_write) = tokio::io::split(right);
    let accepting = Session::new(&a, "peer-b");
    let accepted = accepting.accept(&mut right_write, &mut right_read, EPOCH + 1_000);
    let cut = async {
        protocol::write_message(
            &mut left_write,
            &Message::Hello(Hello {
                node: "mac".to_owned(),
                after: 0,
            }),
        )
        .await
        .expect("hello");
        // The acceptor sends its (empty) pages and the Done that says where to push from.
        loop {
            match protocol::read_message(&mut left_read)
                .await
                .expect("acceptor frames")
            {
                Message::Page(_) => continue,
                Message::Done(done) => {
                    assert_eq!(
                        done.after,
                        Some(0),
                        "nothing of the dialer's history merged"
                    );
                    break;
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        let (rows, cursor) = {
            let store = b.lock().expect("lock");
            store.changes_since(0, PAGE).expect("changes_since")
        };
        let rows = rows.into_iter().map(|change| change.note).collect();
        protocol::write_message(&mut left_write, &Message::Page(Page { rows, cursor }))
            .await
            .expect("first page");
        drop(left_read);
        drop(left_write);
    };
    let (accepted, ()) = tokio::join!(accepted, cut);
    assert!(accepted.is_err(), "the acceptor must report the cut stream");

    // The first page committed, cursor and all: 200 rows of B's history are behind us.
    let (pulled, _) = a
        .lock()
        .expect("lock")
        .peer_cursors("peer-b")
        .expect("cursors");
    assert_eq!(pulled, PAGE as i64, "the committed page's cursor");
    assert_eq!(all(&a.lock().expect("lock")).len(), PAGE);

    // The next session starts after that cursor: 250 rows move, nothing is re-read or lost.
    let (dialed, accepted) = pair(&b, "peer-a", &a, "peer-b", EPOCH + 2_000).await;
    assert_eq!(dialed.pulled, PAGE as u64, "A's 200 rows come back to B");
    assert_eq!(dialed.pushed, 250, "only the rows A has not read");
    assert_eq!(accepted.pulled, 250);
    let notes_a = all(&a.lock().expect("lock"));
    let notes_b = all(&b.lock().expect("lock"));
    assert_eq!(notes_a.len(), 450, "no row was duplicated");
    assert_eq!(notes_a, notes_b);
    assert_eq!(count(&a), 450);
}

#[tokio::test]
async fn an_aborted_stream_leaves_both_stores_valid_and_a_later_session_converges() {
    use dulynoted_sync::protocol::{self, Hello, Message};

    // The accept side holds the notes, so the dialer below has pages to read.
    let scratch = Scratch::new("abort");
    let a = Mutex::new(open(&scratch.at("a"), "amd"));
    let mut b = open(&scratch.at("b"), "mac");
    for index in 0..450 {
        let id = format!("n{index:03}");
        create(&mut b, &id, "spoken note", EPOCH + index);
    }
    let b = Mutex::new(b);

    // A dialer that hangs up after the first page, mid-session.
    let (left, right) = tokio::io::duplex(1 << 10);
    let (mut left_read, mut left_write) = tokio::io::split(left);
    let (mut right_read, mut right_write) = tokio::io::split(right);
    let accepting = Session::new(&b, "peer-a");
    let accepted = accepting.accept(&mut right_write, &mut right_read, EPOCH + 50);
    let abort = async {
        protocol::write_message(
            &mut left_write,
            &Message::Hello(Hello {
                node: "amd".to_owned(),
                after: 0,
            }),
        )
        .await
        .expect("hello");
        match protocol::read_message(&mut left_read)
            .await
            .expect("first page")
        {
            Message::Page(page) => assert_eq!(page.rows.len(), PAGE),
            other => panic!("expected a page, got {other:?}"),
        }
        // Drop both halves now: `join!` keeps a finished future (and what it captured)
        // alive until the other side finishes, so a scope exit is not enough to make the peer
        // see the stream die.
        drop(left_read);
        drop(left_write);
    };
    let (accepted, ()) = tokio::join!(accepted, abort);
    assert!(
        accepted.is_err(),
        "the acceptor must report the aborted stream"
    );

    // Both databases are still there and still readable.
    assert_eq!(count(&a), 0);
    assert_eq!(count(&b), 450);
    assert_eq!(all(&b.lock().expect("lock")).len(), 450);

    let (dialed, accepted) = pair(&a, "peer-b", &b, "peer-a", EPOCH + 100).await;
    assert_eq!(dialed.pulled, 450);
    assert_eq!(accepted.pushed, 450);
    assert_eq!(all(&a.lock().expect("lock")), all(&b.lock().expect("lock")));
}

#[tokio::test]
async fn a_deleted_note_replicates_as_a_tombstone() {
    let scratch = Scratch::new("tombstone");
    let a = Mutex::new(open(&scratch.at("a"), "amd"));
    let mut b = open(&scratch.at("b"), "mac");
    create(&mut b, "gone", "spoken and then removed", EPOCH);
    let b = Mutex::new(b);
    pair(&a, "peer-b", &b, "peer-a", EPOCH + 10).await;

    {
        let mut guard = a.lock().expect("lock");
        assert_eq!(delete(&mut guard, "gone", EPOCH + 20), Delete::Deleted);
        assert!(guard.get("gone").expect("get").is_none());
    }
    pair(&a, "peer-b", &b, "peer-a", EPOCH + 30).await;

    assert!(b.lock().expect("lock").get("gone").expect("get").is_none());
    assert!(
        live(&b.lock().expect("lock")).is_empty(),
        "a tombstone is not listed"
    );
    assert_eq!(count(&b), 0);
    assert_eq!(deleted(&b), 1, "the tombstone is kept");
    assert_eq!(deleted(&a), 1);
    let row = all(&b.lock().expect("lock"));
    assert_eq!(row.len(), 1, "the tombstone row is what travelled");
    assert!(row[0].deleted);
    assert!(row[0].text.is_empty(), "a tombstone carries no text");
    assert_eq!(all(&a.lock().expect("lock")), row);
}
