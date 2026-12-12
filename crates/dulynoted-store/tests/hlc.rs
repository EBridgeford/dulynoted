//! The hybrid clock's monotonicity: tick and receive never hand back a stamp lower than
//! what they were given, including at the very top of the range where it cannot advance.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use dulynoted_store::Hlc;
use tear_pbt::prelude::*;

/// Stamps from a small pool plus both extremes, so saturation and the ordinary bump are both
/// exercised.
fn stamp_gen() -> Gen<Hlc> {
    let walls = gens::one_of([
        gens::i64_range(-3..=3),
        gens::constant_from([i64::MIN, i64::MAX - 1, i64::MAX]),
    ]);
    let counters = gens::one_of([
        gens::u32_range(0..=3),
        gens::constant_from([u32::MAX - 1, u32::MAX]),
    ]);
    gens::tuple((
        walls,
        counters,
        gens::constant_from(["a", "b", "test-node"]),
    ))
    .map(|(wall, counter, node)| Hlc::new(wall, counter, node))
}

fn now_gen() -> Gen<i64> {
    gens::one_of([
        gens::i64_range(-3..=3),
        gens::constant_from([i64::MIN, i64::MAX]),
    ])
}

#[test]
fn tick_never_moves_the_clock_backwards() {
    property(
        gens::tuple((stamp_gen(), now_gen())),
        |_cx, (local, now): (Hlc, i64)| {
            let next = Hlc::tick(&local, now);
            prop_assert!(next >= local, "tick({local:?}, {now}) returned {next:?}");
        },
    )
    .seed(71)
    .runs(300)
    .failure_dir("none")
    .check();
}

#[test]
fn receive_never_returns_a_stamp_below_either_input() {
    property(
        gens::tuple((stamp_gen(), stamp_gen(), now_gen())),
        |_cx, (local, remote, now): (Hlc, Hlc, i64)| {
            let next = Hlc::receive(&local, &remote, now);
            prop_assert!(
                next >= local,
                "receive(local={local:?}, remote={remote:?}, now={now}) returned {next:?}"
            );
            prop_assert!(
                next >= remote,
                "receive(local={local:?}, remote={remote:?}, now={now}) returned {next:?}"
            );
        },
    )
    .seed(72)
    .runs(300)
    .failure_dir("none")
    .check();
}

#[test]
fn the_clock_saturates_at_the_top_instead_of_wrapping() {
    let top = Hlc::new(i64::MAX, u32::MAX, "a");
    // At the very top nothing can advance: the stamp stays as it is, counter and all.
    assert_eq!(Hlc::tick(&top, i64::MAX), top);
    assert_eq!(Hlc::tick(&top, 0), top);
    // A remote stamp at the top of a later node is still never lost.
    let later_node = Hlc::new(i64::MAX, u32::MAX, "b");
    assert_eq!(Hlc::receive(&top, &later_node, i64::MAX), later_node);

    // One step below the top the counter still carries into the next millisecond.
    let almost = Hlc::new(i64::MAX - 1, u32::MAX, "a");
    assert_eq!(Hlc::tick(&almost, i64::MAX - 1), Hlc::new(i64::MAX, 0, "a"));
    let lower = Hlc::new(i64::MAX, u32::MAX - 1, "a");
    assert_eq!(
        Hlc::tick(&lower, i64::MAX),
        Hlc::new(i64::MAX, u32::MAX, "a")
    );
}
