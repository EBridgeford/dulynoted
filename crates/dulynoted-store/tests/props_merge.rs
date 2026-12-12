//! Property tests: [`merge_notes`] is commutative, associative and idempotent for every pair
//! of rows a peer could send, including equal stamps with different values.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use dulynoted_store::{Hlc, Note, merge_notes};
use tear_pbt::prelude::*;

/// Stamps from a tiny pool so equal stamps with different values are common.
fn hlc_gen() -> Gen<Hlc> {
    gens::tuple((
        gens::i64_range(0..=3),
        gens::u32_range(0..=2),
        gens::constant_from(["a", "b"]),
    ))
    .map(|(wall, counter, node)| Hlc::new(wall, counter, node))
}

fn note_gen() -> Gen<Note> {
    // Nine generated fields, grouped because a tuple generator stops at eight.
    gens::tuple((
        gens::tuple((
            gens::constant_from([true, false]),
            gens::constant_from(["", "one", "two"]),
            gens::constant_from(["x", "y"]),
        )),
        gens::tuple((gens::i64_range(0..=2), gens::i64_range(0..=2), hlc_gen())),
        gens::tuple((
            gens::option(gens::i64_range(0..=2)),
            gens::option(gens::constant_from(["", "done"])),
            hlc_gen(),
        )),
    ))
    .map(
        |(
            (deleted, text, origin),
            (created_ms, edited_ms, edit),
            (handled_ms, outcome, handled),
        )| {
            // A tombstone has no text, so the generated rows stay in the shape the store writes.
            Note {
                id: "n1".to_owned(),
                created_ms,
                text: if deleted {
                    String::new()
                } else {
                    text.to_owned()
                },
                deleted,
                origin: origin.to_owned(),
                edited_ms,
                edit,
                handled_ms,
                handled_outcome: outcome.map(str::to_owned),
                handled,
            }
        },
    )
}

#[test]
fn merge_is_commutative() {
    property(
        gens::tuple((note_gen(), note_gen())),
        |_cx, (left, right): (Note, Note)| {
            prop_assert_eq!(merge_notes(&left, &right), merge_notes(&right, &left));
        },
    )
    .seed(31)
    .runs(200)
    .failure_dir("none")
    .check();
}

#[test]
fn merge_is_associative() {
    property(
        gens::tuple((note_gen(), note_gen(), note_gen())),
        |_cx, (a, b, c): (Note, Note, Note)| {
            let left = merge_notes(&merge_notes(&a, &b), &c);
            let right = merge_notes(&a, &merge_notes(&b, &c));
            prop_assert_eq!(left, right);
        },
    )
    .seed(32)
    .runs(200)
    .failure_dir("none")
    .check();
}

#[test]
fn merge_is_idempotent() {
    property(
        gens::tuple((note_gen(), note_gen())),
        |_cx, (a, b): (Note, Note)| {
            let merged = merge_notes(&a, &b);
            prop_assert_eq!(merge_notes(&a, &a), a.clone());
            prop_assert_eq!(merge_notes(&merged, &merged), merged.clone());
            prop_assert_eq!(merge_notes(&merged, &b), merged.clone());
            prop_assert_eq!(merge_notes(&b, &merged), merged);
        },
    )
    .seed(33)
    .runs(200)
    .failure_dir("none")
    .check();
}
