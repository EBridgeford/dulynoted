//! Hybrid logical clock.
//!
//! Why: every replicated register is ordered by this clock, and both the store and the
//! sync daemon need it. The total order is (wall_millis, counter, node), which is the
//! derived field order; two stamps from different nodes are never equal. The caller owns
//! the clock (now_millis is always injected), so this file is pure.
use serde::{Deserialize, Serialize};

/// Hybrid logical clock stamp.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hlc {
    pub wall_millis: i64,
    pub counter: u32,
    pub node: String,
}

impl Hlc {
    pub fn new(wall_millis: i64, counter: u32, node: impl Into<String>) -> Self {
        Self {
            wall_millis,
            counter,
            node: node.into(),
        }
    }

    pub fn zero(node: impl Into<String>) -> Self {
        Self::new(0, 0, node)
    }

    /// Stamp for a local event at now_millis (the caller owns the clock).
    pub fn tick(local: &Hlc, now_millis: i64) -> Hlc {
        if now_millis > local.wall_millis {
            Hlc::new(now_millis, 0, local.node.clone())
        } else {
            bump(local)
        }
    }

    /// Stamp for a received remote event: never smaller than either input.
    pub fn receive(local: &Hlc, remote: &Hlc, now_millis: i64) -> Hlc {
        let wall = local.wall_millis.max(remote.wall_millis).max(now_millis);
        let next = if wall == local.wall_millis && wall == remote.wall_millis {
            bump(&Hlc::new(
                wall,
                local.counter.max(remote.counter),
                local.node.clone(),
            ))
        } else if wall == local.wall_millis {
            bump(&Hlc::new(wall, local.counter, local.node.clone()))
        } else if wall == remote.wall_millis {
            bump(&Hlc::new(wall, remote.counter, local.node.clone()))
        } else {
            // now_millis is the highest: a fresh wall reading needs no carry.
            Hlc::new(wall, 0, local.node.clone())
        };
        // Only a clock already at (i64::MAX, u32::MAX) cannot advance. Then it keeps the
        // greatest stamp it has seen instead of wrapping to a smaller one.
        if next > *local && next > *remote {
            next
        } else {
            local.max(remote).clone()
        }
    }
}

/// counter + 1, carrying into the wall at saturation (2^32 events per ms). A clock already at
/// the top of both cannot advance, so it stays put rather than wrapping.
fn bump(stamp: &Hlc) -> Hlc {
    if stamp.counter == u32::MAX {
        if stamp.wall_millis == i64::MAX {
            return stamp.clone();
        }
        Hlc::new(stamp.wall_millis + 1, 0, stamp.node.clone())
    } else {
        Hlc::new(stamp.wall_millis, stamp.counter + 1, stamp.node.clone())
    }
}
