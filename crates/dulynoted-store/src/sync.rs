//! Replication primitives: the local-rev change feed, merge, and peer cursors.
//!
//! Why the feed is keyed by the local rev: a peer asks for what changed after the number it
//! last read, so a session can be cut anywhere and resumed. Why merge is a pure fold over
//! [`merge_notes`]: every machine must reach the same row from the same inputs in any
//! order, and applying the same page twice must be a no-op.
use rusqlite::{OptionalExtension, params};

use crate::hlc::Hlc;
use crate::notes::{merge_notes, validate_note};
use crate::schema::{
    NOTE_COLUMNS, begin, next_rev, note_rows, read_clock, read_note, read_row, write_clock,
    write_note,
};
use crate::{Changed, Error, MergeStats, Note, Store};

impl Store {
    /// Rows changed after `rev`, oldest change first, plus the cursor to store. The cursor
    /// is "how far this store has read MY rev", which is why every peer keeps its own.
    /// Tombstones are included: a peer that has not seen the delete still needs it.
    pub fn changes_since(&self, rev: i64, limit: usize) -> Result<(Vec<Changed>, i64), Error> {
        if limit == 0 {
            return Ok((Vec::new(), rev));
        }
        let mut statement = self.conn.prepare(&format!(
            "SELECT {NOTE_COLUMNS} FROM notes WHERE rev > ?1 ORDER BY rev ASC LIMIT ?2"
        ))?;
        let rows = statement.query_map(params![rev, limit as i64], |row| {
            Ok(Changed {
                note: read_note(row)?,
                rev: row.get("rev")?,
            })
        })?;
        let mut changes = Vec::new();
        let mut cursor = rev;
        for row in rows {
            let change = row?;
            cursor = change.rev;
            changes.push(change);
        }
        Ok((changes, cursor))
    }

    /// Merge a peer's rows in one transaction. An invalid row rejects the whole batch
    /// (nothing applied): a peer cannot half-write a corrupt page.
    ///
    /// The local clock absorbs every remote stamp even when no row changes, so a local
    /// write made after this merge orders after everything seen so far.
    pub fn merge(&mut self, rows: &[Note], now_ms: i64) -> Result<MergeStats, Error> {
        for row in rows {
            validate_note(row, now_ms)?;
        }
        let mut stats = MergeStats::default();
        if rows.is_empty() {
            return Ok(stats);
        }
        let max_notes = self.max_notes;
        let tx = begin(self)?;
        // The cap counts tombstones too, so a peer cannot bury the store in deleted rows.
        let mut rows_held = note_rows(&tx)?;
        let mut clock = read_clock(&tx)?;
        for row in rows {
            clock = Hlc::receive(&clock, &row.edit, now_ms);
            clock = Hlc::receive(&clock, &row.handled, now_ms);
            match read_row(&tx, &row.id)? {
                None => {
                    if rows_held >= max_notes {
                        return Err(Error::Full);
                    }
                    rows_held += 1;
                    let rev = next_rev(&tx)?;
                    write_note(&tx, row, rev)?;
                    stats.inserted += 1;
                }
                Some(current) => {
                    let merged = merge_notes(&current, row);
                    if merged == current {
                        stats.unchanged += 1;
                    } else {
                        let rev = next_rev(&tx)?;
                        write_note(&tx, &merged, rev)?;
                        stats.updated += 1;
                    }
                }
            }
        }
        write_clock(&tx, &clock)?;
        tx.commit()?;
        Ok(stats)
    }

    /// `(pulled_rev, pushed_rev)`; `(0, 0)` for an unknown peer.
    pub fn peer_cursors(&self, peer: &str) -> Result<(i64, i64), Error> {
        Ok(self
            .conn
            .query_row(
                "SELECT pulled_rev, pushed_rev FROM peers WHERE peer = ?1",
                [peer],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .unwrap_or((0, 0)))
    }

    /// Store the cursors after a session page. Cursors only ever move forward: a retried
    /// page must not make a peer re-read its whole history.
    pub fn set_peer_cursors(
        &mut self,
        peer: &str,
        pulled_rev: Option<i64>,
        pushed_rev: Option<i64>,
        now_ms: i64,
    ) -> Result<(), Error> {
        let tx = begin(self)?;
        let (pulled, pushed) = tx
            .query_row(
                "SELECT pulled_rev, pushed_rev FROM peers WHERE peer = ?1",
                [peer],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .unwrap_or((0, 0));
        let pulled = pulled_rev.map_or(pulled, |value| value.max(pulled));
        let pushed = pushed_rev.map_or(pushed, |value| value.max(pushed));
        tx.execute(
            "INSERT INTO peers(peer, pulled_rev, pushed_rev, last_ok_ms) VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT(peer) DO UPDATE SET pulled_rev = excluded.pulled_rev, \
             pushed_rev = excluded.pushed_rev, last_ok_ms = excluded.last_ok_ms",
            params![peer, pulled, pushed, now_ms],
        )?;
        tx.commit()?;
        Ok(())
    }
}
