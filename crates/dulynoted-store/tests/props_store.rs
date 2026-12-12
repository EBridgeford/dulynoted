//! Property tests against the real store: exact rev accounting, the change feed, and three
//! replicas converging after a random history of local writes and partial syncs.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use dulynoted_store::{Delete, Put, SetHandled, Store};
use tear_pbt::prelude::*;

use common::{EPOCH, all_notes, pull};

const NODES: [&str; 3] = ["a", "b", "c"];
/// Per-store clock skew: one machine is two hours ahead, one an hour behind.
const SKEWS: [i64; 3] = [0, 7_200_000, -3_600_000];
const TEXTS: [&str; 3] = ["same", "alpha", "beta"];
const IDS: [&str; 3] = ["n0", "n1", "n2"];

/// One scripted local write.
#[derive(Clone, Debug)]
struct LocalStep {
    kind: u8,
    id: u8,
    choice: u8,
    now: i64,
}

fn local_step_gen() -> Gen<LocalStep> {
    gens::tuple((
        gens::u8_range(0..=3),
        gens::u8_range(0..=2),
        gens::u8_range(0..=2),
        gens::i64_range(-7_200_000..=7_200_000),
    ))
    .map(|(kind, id, choice, now)| LocalStep {
        kind,
        id,
        choice,
        now,
    })
}

/// Every local outcome either takes exactly one rev or none at all, the feed lists each row
/// once at its latest state in rev order, and no rev is skipped or reused.
#[test]
fn local_writes_take_one_rev_and_the_feed_lists_each_row_once() {
    property(
        gens::vec(local_step_gen(), 1..=24),
        |cx, steps: Vec<LocalStep>| {
            let mut store = Store::open_in_memory("amd").expect("store");
            let mut expected_head = 0i64;
            for step in &steps {
                let before = store.head_rev().expect("rev");
                let id = IDS[step.id as usize % 3];
                let text = TEXTS[step.choice as usize % 3];
                let now = EPOCH + step.now;
                let delta = match step.kind {
                    0 => match store.put(id, text, EPOCH, "cli", now).expect("put") {
                        Put::Created => {
                            cx.collect("put-created");
                            1
                        }
                        Put::Edited => {
                            cx.collect("put-edited");
                            1
                        }
                        Put::Unchanged => {
                            cx.collect("put-unchanged");
                            0
                        }
                    },
                    1 => match store.delete(id, "cli", now).expect("delete") {
                        Delete::Deleted => 1,
                        Delete::NotFound => 0,
                        Delete::Unchanged => 0,
                    },
                    2 => match store.set_handled(id, Some("done"), now).expect("handle") {
                        SetHandled::Changed => 1,
                        SetHandled::NotFound => 0,
                        SetHandled::Unchanged => 0,
                    },
                    _ => match store.set_handled(id, None, now).expect("unhandle") {
                        SetHandled::Changed => 1,
                        SetHandled::NotFound => 0,
                        SetHandled::Unchanged => 0,
                    },
                };
                expected_head += delta;
                prop_assert_eq!(
                    store.head_rev().expect("rev"),
                    before + delta,
                    "rev after {step:?}"
                );
                prop_assert_eq!(
                    store.head_rev().expect("rev"),
                    expected_head,
                    "a rev was skipped"
                );
            }

            let (rows, cursor) = store.changes_since(0, 1_000).expect("changes");
            prop_assert_eq!(cursor, expected_head);
            let revs: Vec<i64> = rows.iter().map(|row| row.rev).collect();
            let mut sorted = revs.clone();
            sorted.sort_unstable();
            prop_assert_eq!(&revs, &sorted, "the feed is rev ASC");
            prop_assert!(
                revs.windows(2).all(|pair| pair[0] < pair[1]),
                "revs are unique"
            );
            prop_assert!(
                revs.iter().all(|rev| (1..=expected_head).contains(rev)),
                "a rev is out of range"
            );
            let mut feed_ids: Vec<&str> = rows.iter().map(|row| row.note.id.as_str()).collect();
            feed_ids.sort_unstable();
            let listed = feed_ids.len();
            feed_ids.dedup();
            prop_assert_eq!(feed_ids.len(), listed, "a row is listed twice");

            for row in &rows {
                let (again, _) = store.changes_since(row.rev - 1, 1).expect("page");
                prop_assert_eq!(
                    &again[0].note,
                    &row.note,
                    "the feed does not hold the latest state"
                );
                prop_assert_eq!(again[0].rev, row.rev);
            }
        },
    )
    .seed(41)
    .runs(100)
    .failure_dir("none")
    .check();
}

/// One scripted step of the three-replica history.
#[derive(Clone, Debug)]
struct Step {
    actor: u8,
    kind: u8,
    id: u8,
    choice: u8,
    now: i64,
}

fn step_gen() -> Gen<Step> {
    gens::tuple((
        gens::u8_range(0..=2),
        gens::u8_range(0..=4),
        gens::u8_range(0..=2),
        gens::u8_range(0..=2),
        gens::i64_range(-7_200_000..=7_200_000),
    ))
    .map(|(actor, kind, id, choice, now)| Step {
        actor,
        kind,
        id,
        choice,
        now,
    })
}

/// Two distinct stores mutably, for a directional sync.
fn two_mut(stores: &mut [Store], from: usize, to: usize) -> (&Store, &mut Store) {
    assert_ne!(from, to);
    if from < to {
        let (low, high) = stores.split_at_mut(to);
        (&low[from], &mut high[0])
    } else {
        let (low, high) = stores.split_at_mut(from);
        (&high[0], &mut low[to])
    }
}

/// A random three-replica history, then sync rounds until quiet: every store holds the same
/// rows, re-merging all of them changes nothing and takes no rev, and no created id was
/// lost.
#[test]
fn three_replicas_converge_to_the_same_notes() {
    property(gens::vec(step_gen(), 4..=20), |cx, steps: Vec<Step>| {
        let mut stores = vec![
            Store::open_in_memory(NODES[0]).expect("store a"),
            Store::open_in_memory(NODES[1]).expect("store b"),
            Store::open_in_memory(NODES[2]).expect("store c"),
        ];
        let mut cursors = [[0i64; 3]; 3];
        let mut created: Vec<String> = Vec::new();
        let mut heads = [0i64; 3];

        for step in &steps {
            let actor = step.actor as usize % 3;
            let now = EPOCH + step.now + SKEWS[actor];
            let id = IDS[step.id as usize % 3];
            match step.kind {
                0 => {
                    let text = TEXTS[step.choice as usize % 3];
                    let created_ms = EPOCH + step.choice as i64 * 1_000;
                    match stores[actor]
                        .put(id, text, created_ms, "cli", now)
                        .expect("put")
                    {
                        Put::Created => {
                            cx.collect("put-created");
                            if !created.iter().any(|seen| seen == id) {
                                created.push(id.to_owned());
                            }
                        }
                        Put::Edited => cx.collect("put-edited"),
                        Put::Unchanged => cx.collect("put-unchanged"),
                    }
                }
                1 => match stores[actor].delete(id, "cli", now).expect("delete") {
                    Delete::Deleted => cx.collect("delete"),
                    Delete::NotFound => cx.collect("delete-missing"),
                    Delete::Unchanged => cx.collect("delete-again"),
                },
                2 => {
                    let outcome = if step.choice % 2 == 0 {
                        Some("done")
                    } else {
                        Some("")
                    };
                    match stores[actor].set_handled(id, outcome, now).expect("handle") {
                        SetHandled::Changed => cx.collect("handle"),
                        SetHandled::NotFound => cx.collect("handle-missing"),
                        SetHandled::Unchanged => cx.collect("handle-again"),
                    }
                }
                3 => match stores[actor].set_handled(id, None, now).expect("unhandle") {
                    SetHandled::Changed => cx.collect("unhandle"),
                    SetHandled::NotFound => cx.collect("unhandle-missing"),
                    SetHandled::Unchanged => cx.collect("unhandle-again"),
                },
                _ => {
                    let target = step.choice as usize % 3;
                    if target == actor {
                        cx.collect("sync-skipped");
                    } else {
                        let (source, sink) = two_mut(&mut stores, actor, target);
                        pull(source, sink, &mut cursors[actor][target], now, 2);
                        cx.collect("partial-sync");
                    }
                }
            }
            for (index, store) in stores.iter().enumerate() {
                let head = store.head_rev().expect("rev");
                prop_assert!(head >= heads[index], "head_rev went backwards");
                heads[index] = head;
            }
        }

        // Full rounds until a whole round changes nothing.
        let mut quiet = false;
        for round in 0..12 {
            let mut changed = 0u64;
            let now = EPOCH + 10_000 + round as i64 * 1_000;
            for (from, row) in cursors.iter_mut().enumerate() {
                for (to, cursor) in row.iter_mut().enumerate() {
                    if from == to {
                        continue;
                    }
                    let (source, sink) = two_mut(&mut stores, from, to);
                    let stats = pull(source, sink, cursor, now, 2);
                    changed += stats.inserted + stats.updated;
                }
            }
            cx.collect(if changed == 0 {
                "quiet-round"
            } else {
                "busy-round"
            });
            if changed == 0 {
                quiet = true;
                break;
            }
        }
        prop_assert!(quiet, "sync never reached a quiet round");

        let a = all_notes(&stores[0]);
        let b = all_notes(&stores[1]);
        let c = all_notes(&stores[2]);
        prop_assert_eq!(&a, &b, "a and b disagree");
        prop_assert_eq!(&b, &c, "b and c disagree");

        // Idempotent: applying the converged rows again changes nothing and takes no rev.
        for store in stores.iter_mut() {
            let head = store.head_rev().expect("rev");
            let stats = store.merge(&a, EPOCH + 90_000).expect("re-merge");
            prop_assert_eq!(stats.inserted, 0, "re-merge inserted");
            prop_assert_eq!(stats.updated, 0, "re-merge updated");
            prop_assert_eq!(
                stats.unchanged,
                a.len() as u64,
                "re-merge should be all unchanged"
            );
            prop_assert_eq!(
                store.head_rev().expect("rev"),
                head,
                "re-merge bumped a rev"
            );
            prop_assert_eq!(all_notes(store), a.clone(), "re-merge changed a note");
        }

        // Nothing created was lost: every store still holds the row, tombstoned or not.
        for id in &created {
            for store in &stores {
                let (rows, _) = store.changes_since(0, 1_000).expect("feed");
                prop_assert!(
                    rows.iter().any(|row| &row.note.id == id),
                    "note {id} was lost"
                );
            }
        }
        cx.collect(if created.len() == 3 {
            "all-ids"
        } else {
            "some-ids"
        });
    })
    .seed(42)
    .runs(80)
    .failure_dir("none")
    .check();
}
