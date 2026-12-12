//! One replication session: the dialer's and the acceptor's half of the protocol, over
//! any bidirectional pair of `AsyncRead`/`AsyncWrite` halves.
//!
//! Why generic over the halves: the interesting logic is the cursor and merge order, not
//! iroh. Running both halves over a `tokio::io::duplex` pipe in the tests exercises
//! pages, echoes, aborted streams and convergence without a socket or a key; `node.rs`
//! supplies the QUIC halves in production and nothing else changes.
//!
//! The wire sequence (frames in `protocol.rs`):
//!
//!   1. D -> A  Hello { after: D's pulled_rev for A }
//!   2. A -> D  Page* then Done { cursor: how far A has now sent, after: A's pulled_rev for D }
//!   3. D -> A  Page* (D's rows with rev > that after) then Done { cursor }
//!   4. A -> D  Done { cursor: A's head rev after merging D's pages }
//!
//! Step 4 is the closing ack. Without it D's cursor for A could only stop at the last page A
//! sent, so every row A merged from D during this session would be echoed back to D once,
//! every session: the ack moves D's cursor to A's true head, and the next session transfers
//! nothing on an idle pair.
//!
//! Cursor rules, which is what makes a cut session safe to repeat:
//!
//! * `pulled_rev[peer]` = how much of the PEER's rev history this machine has merged. It
//!   advances only after the page that carried it has committed.
//! * `pushed_rev[peer]` = how much of THIS machine's history the peer has confirmed it
//!   holds. It is taken from what the peer reports (its `Hello` `after`, its
//!   `Done` `after`) and never from what we merely sent, so a session that dies
//!   after the write but before the read resends.
//!
//! All SQLite work goes through a `Mutex<Store>` and is done in synchronous short
//! closures: the lock is never held across an `await`, so a slow peer can never block
//! the local daemon's other work.
use std::sync::Mutex;

use dulynoted_store::Store;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::protocol::{self, Done, Hello, Message, Page};

/// Rows per page. 200 keeps a page around 10-100 KiB of JSON, well under the 4 MiB frame
/// cap, and a 5k-note first sync at 25 round trips.
pub const PAGE: usize = 200;

/// What one half of a session did, for the log line and for the tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Rows merged from the peer (echoed rows count: they were transferred).
    pub pulled: u64,
    /// Rows handed to the peer.
    pub pushed: u64,
    /// This machine's cursor for the peer after the session; in the DIALER's report that is
    /// the peer's rev, in the ACCEPTOR's the dialer's rev.
    pub cursor: i64,
    pub pages_pulled: usize,
    pub pages_pushed: usize,
}

impl Report {
    /// A merge that changed nothing is the normal case for a repeat session.
    pub fn quiet(&self) -> bool {
        self.pulled == 0 && self.pushed == 0
    }
}

/// Why a session failed. Every variant is a line for stderr, never a panic: the counterpart
/// is a peer on a network.
#[derive(Debug)]
pub enum Error {
    Protocol(protocol::Error),
    Store(dulynoted_store::Error),
    Lock,
    Frame(&'static str),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Protocol(error) => write!(f, "{error}"),
            Error::Store(error) => write!(f, "store: {error}"),
            Error::Lock => write!(f, "store lock poisoned"),
            Error::Frame(what) => write!(f, "protocol: {what}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Protocol(error) => Some(error),
            Error::Store(error) => Some(error),
            Error::Lock | Error::Frame(_) => None,
        }
    }
}

impl From<protocol::Error> for Error {
    fn from(error: protocol::Error) -> Self {
        Error::Protocol(error)
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Error::Protocol(protocol::Error::Io(error))
    }
}

/// Run a short synchronous store operation under the lock and drop the guard before
/// returning: callers await network I/O with no lock held.
fn with<T>(
    store: &Mutex<Store>,
    operation: impl FnOnce(&mut Store) -> Result<T, dulynoted_store::Error>,
) -> Result<T, Error> {
    let mut guard = store.lock().map_err(|_| Error::Lock)?;
    operation(&mut guard).map_err(Error::Store)
}

/// One session with one peer, keyed by the peer's EndpointId string (the same string is the
/// `peers` key, so the cursors of two peers never mix).
pub struct Session<'a> {
    store: &'a Mutex<Store>,
    peer: &'a str,
}

impl<'a> Session<'a> {
    pub fn new(store: &'a Mutex<Store>, peer: &'a str) -> Self {
        Self { store, peer }
    }

    /// The dialing half. Says what it has read of the peer, merges the peer's pages, then
    /// hands the peer everything it has not read of ours.
    pub async fn dial<W, R>(&self, send: &mut W, recv: &mut R, now_ms: i64) -> Result<Report, Error>
    where
        W: AsyncWrite + Unpin,
        R: AsyncRead + Unpin,
    {
        let (after, node) = with(self.store, |store| {
            Ok((store.peer_cursors(self.peer)?.0, store.node().to_owned()))
        })?;
        protocol::write_message(send, &Message::Hello(Hello { node, after })).await?;

        let mut report = Report {
            cursor: after,
            ..Report::default()
        };
        let push_from = loop {
            match protocol::read_message(recv).await? {
                Message::Page(Page { rows, cursor }) => {
                    let count = rows.len() as u64;
                    with(self.store, |store| store.merge(&rows, now_ms))?;
                    with(self.store, |store| {
                        store.set_peer_cursors(self.peer, Some(cursor), None, now_ms)
                    })?;
                    report.pulled += count;
                    report.pages_pulled += 1;
                    report.cursor = cursor;
                }
                Message::Done(done) => {
                    let after = done.after.ok_or(Error::Frame("Done without after"))?;
                    with(self.store, |store| {
                        store.set_peer_cursors(self.peer, Some(done.cursor), Some(after), now_ms)
                    })?;
                    if done.cursor > report.cursor {
                        report.cursor = done.cursor;
                    }
                    break after;
                }
                Message::Hello(_) => return Err(Error::Frame("Hello inside a session")),
            }
        };

        let mut cursor = push_from;
        loop {
            let (rows, next) = with(self.store, |store| store.changes_since(cursor, PAGE))?;
            if rows.is_empty() {
                break;
            }
            report.pushed += rows.len() as u64;
            report.pages_pushed += 1;
            let rows = rows.into_iter().map(|change| change.note).collect();
            protocol::write_message(send, &Message::Page(Page { rows, cursor: next })).await?;
            cursor = next;
        }
        protocol::write_message(
            send,
            &Message::Done(Done {
                done: true,
                cursor,
                after: None,
            }),
        )
        .await?;

        match protocol::read_message(recv).await? {
            Message::Done(done) => {
                with(self.store, |store| {
                    store.set_peer_cursors(self.peer, Some(done.cursor), None, now_ms)
                })?;
                if done.cursor > report.cursor {
                    report.cursor = done.cursor;
                }
            }
            _ => return Err(Error::Frame("expected the closing ack")),
        }
        close(send, recv).await?;
        Ok(report)
    }

    /// The accepting half, mirroring `dial`.
    pub async fn accept<W, R>(
        &self,
        send: &mut W,
        recv: &mut R,
        now_ms: i64,
    ) -> Result<Report, Error>
    where
        W: AsyncWrite + Unpin,
        R: AsyncRead + Unpin,
    {
        let Hello { after, .. } = match protocol::read_message(recv).await? {
            Message::Hello(hello) => hello,
            _ => return Err(Error::Frame("expected Hello")),
        };
        // The dialer has committed everything up to `after`; that is exactly how much of
        // our history it holds.
        with(self.store, |store| {
            store.set_peer_cursors(self.peer, None, Some(after), now_ms)
        })?;

        // The rows we still owe the dialer are OUR revs above what it reports, so the push
        // cursor starts at `after` (its cursor in our rev space), not at our own cursor
        // for it (a different rev space entirely).
        let mut report = Report::default();
        let mut cursor = after;
        loop {
            let (rows, next) = with(self.store, |store| store.changes_since(cursor, PAGE))?;
            if rows.is_empty() {
                break;
            }
            report.pushed += rows.len() as u64;
            report.pages_pushed += 1;
            let rows = rows.into_iter().map(|change| change.note).collect();
            protocol::write_message(send, &Message::Page(Page { rows, cursor: next })).await?;
            cursor = next;
        }
        report.cursor = with(self.store, |store| Ok(store.peer_cursors(self.peer)?.0))?;
        let pulled = report.cursor;
        protocol::write_message(
            send,
            &Message::Done(Done {
                done: true,
                cursor,
                after: Some(pulled),
            }),
        )
        .await?;

        loop {
            match protocol::read_message(recv).await? {
                Message::Page(Page { rows, cursor }) => {
                    let count = rows.len() as u64;
                    with(self.store, |store| store.merge(&rows, now_ms))?;
                    with(self.store, |store| {
                        store.set_peer_cursors(self.peer, Some(cursor), None, now_ms)
                    })?;
                    report.pulled += count;
                    report.pages_pulled += 1;
                    report.cursor = cursor;
                }
                Message::Done(done) => {
                    if done.cursor > report.cursor {
                        report.cursor = done.cursor;
                    }
                    break;
                }
                Message::Hello(_) => return Err(Error::Frame("Hello inside a session")),
            }
        }

        // The head after our merge: the dialer stores it as its cursor for us, which is what
        // keeps the next session empty (every row at or below our head is one it now holds:
        // the pages we sent plus its own rows).
        let head = with(self.store, |store| Ok(store.stats()?.head_rev))?;
        protocol::write_message(
            send,
            &Message::Done(Done {
                done: true,
                cursor: head,
                after: None,
            }),
        )
        .await?;
        close(send, recv).await?;
        Ok(report)
    }
}

/// Finish our direction and read until the peer finishes theirs.
///
/// A half-closed stream plus the peer's EOF is the delivery acknowledgement: the peer cannot
/// have sent EOF before it processed every frame we wrote, and our frames are delivered
/// before the peer's because QUIC streams are ordered per direction. Dropping the stream
/// without this window would let a `close` discard a page that was written but not yet read.
///
/// A read error here is not a session failure: everything the session needed was already
/// read (the closing ack is what proves it), and the peer is free to close the connection the
/// moment it sees our half-close, which can reach us before its FIN and surface as
/// "connection lost".
async fn close<W, R>(send: &mut W, recv: &mut R) -> Result<(), Error>
where
    W: AsyncWrite + Unpin,
    R: AsyncRead + Unpin,
{
    send.shutdown().await?;
    let mut scratch = [0u8; 64];
    loop {
        match recv.read(&mut scratch).await {
            Ok(0) | Err(_) => return Ok(()),
            Ok(_) => continue,
        }
    }
}
