//! Integration tests for the replication daemon, split by what they exercise: the command
//! line, the frames, the session halves over a pipe, the note model under replication, real
//! iroh endpoints on loopback (plus one ignored mDNS test), three stores in a chain, and the
//! built binary.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "parts/binary.rs"]
mod binary;
#[path = "parts/config.rs"]
mod config;
#[path = "parts/endpoints.rs"]
mod endpoints;
#[path = "parts/model.rs"]
mod model;
#[path = "parts/protocol.rs"]
mod protocol;
#[path = "parts/session.rs"]
mod session;
#[path = "parts/support.rs"]
mod support;
#[path = "parts/three.rs"]
mod three;
