//! Notes: local writes (put, delete, the handled register), reads, and the pure merge of two
//! rows.
//!
//! Why local writes go through one read-then-upsert inside an IMMEDIATE transaction: the
//! content and handled registers are independent, so an edit must keep the handled
//! register and a handle must keep the content, and both must see the row they are
//! changing. An outcome that changes nothing commits a read-only transaction, so it never
//! ticks the clock and never hands out a rev.
use rusqlite::OptionalExtension;

use crate::schema::{
    NOTE_COLUMNS, begin, meta_i64, next_rev, note_rows, read_note, read_row, tick, write_note,
};
use crate::{
    Delete, Error, MAX_OUTCOME, MAX_TEXT, Note, Put, SetHandled, Stats, Status, Store, valid_id,
    valid_name,
};

const ID_RULE: &str = "a note id must be 1 to 128 characters of letters, digits, '.', '_' or '-'";

/// How far a peer's stamp may run ahead of this machine's clock. A replica can be offline
/// for months (old stamps are fine), but a stamp far in the future is a broken or hostile
/// clock: absorbing it would pin this store's clock and reorder every later local edit.
const MAX_CLOCK_AHEAD_MS: i64 = 86_400_000;

fn check_id(id: &str) -> Result<(), Error> {
    if valid_id(id) {
        Ok(())
    } else {
        Err(Error::Invalid(ID_RULE.to_owned()))
    }
}

fn check_name(what: &str, name: &str) -> Result<(), Error> {
    if valid_name(name) {
        Ok(())
    } else {
        Err(Error::Invalid(format!(
            "a {what} name must be 1 to 64 characters of letters, digits, '.', '_' or '-'"
        )))
    }
}

fn check_text(text: &str) -> Result<(), Error> {
    if text.is_empty() || text.len() > MAX_TEXT {
        return Err(Error::Invalid(format!(
            "a note text must be 1 to {MAX_TEXT} bytes"
        )));
    }
    if text.trim().is_empty() {
        return Err(Error::Invalid(
            "a note text must not be only whitespace".to_owned(),
        ));
    }
    Ok(())
}

/// Every check a row arriving from a peer must pass before it may be written. Merge
/// validates the whole batch first, so a bad page is all-or-nothing.
pub(crate) fn validate_note(note: &Note, now_ms: i64) -> Result<(), Error> {
    check_id(&note.id)?;
    check_name("origin", &note.origin)?;
    check_name("node", &note.edit.node)?;
    check_name("node", &note.handled.node)?;
    check_times(note, now_ms)?;
    if note.deleted {
        if !note.text.is_empty() {
            return Err(Error::Invalid(
                "a deleted note must have no text".to_owned(),
            ));
        }
    } else if note.text.is_empty() || note.text.len() > MAX_TEXT {
        return Err(Error::Invalid(format!(
            "a live note text must be 1 to {MAX_TEXT} bytes"
        )));
    }
    if let Some(outcome) = &note.handled_outcome
        && outcome.len() > MAX_OUTCOME
    {
        return Err(Error::Invalid(format!(
            "a handled outcome must be at most {MAX_OUTCOME} bytes"
        )));
    }
    Ok(())
}

/// The time fields a remote row carries must sit in a believable window: no stamp more than
/// a day past `now_ms`, and no created/edited/handled wall before the epoch. Stamps
/// themselves have no lower bound, because a replica may have been offline for months.
fn check_times(note: &Note, now_ms: i64) -> Result<(), Error> {
    let horizon = now_ms.saturating_add(MAX_CLOCK_AHEAD_MS);
    if note.edit.wall_millis > horizon
        || note.handled.wall_millis > horizon
        || note.created_ms > horizon
        || note.edited_ms > horizon
        || note.handled_ms.is_some_and(|ms| ms > horizon)
    {
        return Err(Error::Invalid(
            "a peer's timestamp is more than a day after this machine's clock".to_owned(),
        ));
    }
    if note.created_ms < 0 || note.edited_ms < 0 || note.handled_ms.is_some_and(|ms| ms < 0) {
        return Err(Error::Invalid(
            "a peer's timestamp is before the epoch".to_owned(),
        ));
    }
    Ok(())
}

/// The handled register value, so a tie on the stamp picks the same row on both sides.
fn handled_key(note: &Note) -> (Option<i64>, Option<&str>) {
    (note.handled_ms, note.handled_outcome.as_deref())
}

/// The content register value; only ever compared for equal stamps, where a broken peer
/// could otherwise send two different contents.
fn content_key(note: &Note) -> (bool, &str, i64, &str, i64) {
    (
        note.deleted,
        &note.text,
        note.created_ms,
        &note.origin,
        note.edited_ms,
    )
}

/// Resolve two versions of one note: the content register keeps the greater `edit` stamp,
/// the handled register the greater `handled` stamp.
///
/// Why a pure function: the merge must be commutative, associative and idempotent so every
/// machine reaches the same row whatever order pages arrive in, and so a page can be
/// applied twice. Equal stamps with different values only come from a broken peer; the
/// larger value tuple wins so both sides still agree.
pub fn merge_notes(current: &Note, remote: &Note) -> Note {
    let mut merged = current.clone();
    let take_content = remote.edit > current.edit
        || (remote.edit == current.edit && content_key(remote) > content_key(current));
    if take_content {
        merged.created_ms = remote.created_ms;
        merged.text = remote.text.clone();
        merged.deleted = remote.deleted;
        merged.origin = remote.origin.clone();
        merged.edited_ms = remote.edited_ms;
        merged.edit = remote.edit.clone();
    }
    let take_handled = remote.handled > current.handled
        || (remote.handled == current.handled && handled_key(remote) > handled_key(current));
    if take_handled {
        merged.handled_ms = remote.handled_ms;
        merged.handled_outcome = remote.handled_outcome.clone();
        merged.handled = remote.handled.clone();
    }
    merged
}

impl Store {
    /// Store user text under `id`. An absent id is `Created`; the same text on a live note
    /// is `Unchanged` (no write, no clock tick, no rev); anything else is `Edited`, which
    /// also revives a deleted note. An existing note keeps its `created_ms`.
    pub fn put(
        &mut self,
        id: &str,
        text: &str,
        created_ms: i64,
        origin: &str,
        now_ms: i64,
    ) -> Result<Put, Error> {
        check_id(id)?;
        check_text(text)?;
        check_name("origin", origin)?;
        let node = self.node.clone();
        let max_notes = self.max_notes;
        let tx = begin(self)?;
        match read_row(&tx, id)? {
            Some(current) => {
                if !current.deleted && current.text == text {
                    tx.commit()?;
                    return Ok(Put::Unchanged);
                }
                let edit = tick(&tx, &node, now_ms)?;
                let rev = next_rev(&tx)?;
                let note = Note {
                    id: id.to_owned(),
                    created_ms: current.created_ms,
                    text: text.to_owned(),
                    deleted: false,
                    origin: origin.to_owned(),
                    edited_ms: now_ms,
                    edit,
                    handled_ms: current.handled_ms,
                    handled_outcome: current.handled_outcome,
                    handled: current.handled,
                };
                write_note(&tx, &note, rev)?;
                tx.commit()?;
                Ok(Put::Edited)
            }
            None => {
                // Only a new row can cross the cap: an edit reuses its row.
                if note_rows(&tx)? >= max_notes {
                    return Err(Error::Full);
                }
                let edit = tick(&tx, &node, now_ms)?;
                let rev = next_rev(&tx)?;
                let note = Note {
                    id: id.to_owned(),
                    created_ms,
                    text: text.to_owned(),
                    deleted: false,
                    origin: origin.to_owned(),
                    edited_ms: now_ms,
                    edit: edit.clone(),
                    handled_ms: None,
                    handled_outcome: None,
                    handled: edit,
                };
                write_note(&tx, &note, rev)?;
                tx.commit()?;
                Ok(Put::Created)
            }
        }
    }

    /// Tombstone a note: the text is cleared, so a transcript does not linger in a deleted
    /// row. The tombstone stays so the delete reaches every peer.
    pub fn delete(&mut self, id: &str, origin: &str, now_ms: i64) -> Result<Delete, Error> {
        check_id(id)?;
        check_name("origin", origin)?;
        let node = self.node.clone();
        let tx = begin(self)?;
        let Some(current) = read_row(&tx, id)? else {
            tx.commit()?;
            return Ok(Delete::NotFound);
        };
        if current.deleted {
            tx.commit()?;
            return Ok(Delete::Unchanged);
        }
        let edit = tick(&tx, &node, now_ms)?;
        let rev = next_rev(&tx)?;
        let note = Note {
            text: String::new(),
            deleted: true,
            origin: origin.to_owned(),
            edited_ms: now_ms,
            edit,
            ..current
        };
        write_note(&tx, &note, rev)?;
        tx.commit()?;
        Ok(Delete::Deleted)
    }

    /// Set (or with `None` clear) the handled register. Handling an already handled note is
    /// `Unchanged`, whatever outcome it is given, so an hourly job stays idempotent and
    /// never overwrites an outcome the user already saw.
    pub fn set_handled(
        &mut self,
        id: &str,
        outcome: Option<&str>,
        now_ms: i64,
    ) -> Result<SetHandled, Error> {
        check_id(id)?;
        let outcome = match outcome {
            Some(value) => {
                let trimmed = value.trim();
                if trimmed.len() > MAX_OUTCOME {
                    return Err(Error::Invalid(format!(
                        "a handled outcome must be at most {MAX_OUTCOME} bytes"
                    )));
                }
                Some(trimmed)
            }
            None => None,
        };
        let node = self.node.clone();
        let tx = begin(self)?;
        let Some(current) = read_row(&tx, id)? else {
            tx.commit()?;
            return Ok(SetHandled::NotFound);
        };
        if current.deleted {
            tx.commit()?;
            return Ok(SetHandled::NotFound);
        }
        if current.handled_ms.is_some() == outcome.is_some() {
            tx.commit()?;
            return Ok(SetHandled::Unchanged);
        }
        let handled = tick(&tx, &node, now_ms)?;
        let rev = next_rev(&tx)?;
        let note = Note {
            handled_ms: outcome.map(|_| now_ms),
            handled_outcome: outcome.map(str::to_owned),
            handled,
            ..current
        };
        write_note(&tx, &note, rev)?;
        tx.commit()?;
        Ok(SetHandled::Changed)
    }

    /// A live note, or `None` for an absent or deleted id.
    pub fn get(&self, id: &str) -> Result<Option<Note>, Error> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT {NOTE_COLUMNS} FROM notes WHERE id = ?1 AND deleted = 0"),
                [id],
                read_note,
            )
            .optional()?)
    }

    /// Live notes only. The inbox is oldest-first (work through it in the order it was
    /// spoken); handled and all are newest-first (recent context is what one looks at).
    pub fn list(&self, status: Status, limit: usize) -> Result<Vec<Note>, Error> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let (filter, order) = match status {
            Status::Unhandled => (
                "WHERE deleted = 0 AND handled_ms IS NULL",
                "created_ms ASC, id ASC",
            ),
            Status::Handled => (
                "WHERE deleted = 0 AND handled_ms IS NOT NULL",
                "created_ms DESC, id ASC",
            ),
            Status::All => ("WHERE deleted = 0", "created_ms DESC, id ASC"),
        };
        let mut statement = self.conn.prepare(&format!(
            "SELECT {NOTE_COLUMNS} FROM notes {filter} ORDER BY {order} LIMIT ?1"
        ))?;
        let rows = statement.query_map([limit as i64], read_note)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn stats(&self) -> Result<Stats, Error> {
        let (total, unhandled, deleted): (i64, i64, i64) = self.conn.query_row(
            "SELECT (SELECT count(*) FROM notes WHERE deleted = 0), \
             (SELECT count(*) FROM notes WHERE deleted = 0 AND handled_ms IS NULL), \
             (SELECT count(*) FROM notes WHERE deleted = 1)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        Ok(Stats {
            total: total as u64,
            unhandled: unhandled as u64,
            handled: (total - unhandled) as u64,
            deleted: deleted as u64,
            head_rev: meta_i64(&self.conn, "rev")?,
            node: self.node.clone(),
            store_id: self.store_id.clone(),
        })
    }
}
