//! Three stores, no direct A<->C link: A<->B and B<->C only, which is the home network shape
//! (one machine always on, the others behind it).
use std::sync::Mutex;

use crate::support::{EPOCH, Scratch, all, count, create, open, pair};

#[tokio::test]
async fn a_note_reaches_c_through_b_in_two_rounds() {
    let scratch = Scratch::new("three");
    let a = Mutex::new(open(&scratch.at("a"), "amd"));
    let b = Mutex::new(open(&scratch.at("b"), "mac"));
    let c = Mutex::new(open(&scratch.at("c"), "phone"));
    create(
        &mut a.lock().expect("lock"),
        "fromA",
        "spoken on the phone, stored on amd",
        EPOCH + 5,
    );
    create(
        &mut c.lock().expect("lock"),
        "fromC",
        "typed on c",
        EPOCH + 6,
    );

    let mut first = None;
    for _ in 0..2 {
        pair(&a, "peer-b", &b, "peer-a", EPOCH + 100).await;
        let (b_to_c, _) = pair(&b, "peer-c", &c, "peer-b", EPOCH + 200).await;
        first.get_or_insert(b_to_c);
    }

    // The row merged into B got a new local rev there, and that rev is what C read: C was
    // never a peer of A.
    let moved = first.expect("first B->C session report");
    assert!(moved.pushed >= 1, "B pushed the merged row to C: {moved:?}");
    assert!(c.lock().expect("lock").get("fromA").expect("get").is_some());
    assert_eq!(
        all(&a.lock().expect("lock"))[0].text,
        "spoken on the phone, stored on amd"
    );
    assert_eq!(count(&a), 2);
    assert_eq!(count(&b), 2);
    assert_eq!(count(&c), 2);
    assert_eq!(all(&a.lock().expect("lock")), all(&c.lock().expect("lock")));

    // Nothing is left to move on a third round.
    let (a_b, _) = pair(&a, "peer-b", &b, "peer-a", EPOCH + 300).await;
    let (b_c, _) = pair(&b, "peer-c", &c, "peer-b", EPOCH + 400).await;
    assert!(a_b.quiet(), "third round A<->B: {a_b:?}");
    assert!(b_c.quiet(), "third round B<->C: {b_c:?}");
}
