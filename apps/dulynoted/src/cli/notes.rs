//! The note commands: reads from the store and writes tagged with origin "cli".
use std::io::Read;
use std::process::ExitCode;

use dulynoted_store::{Changed, Delete, Location, Note, Put, SetHandled, Status};

use super::{emit, emit_json, fail, open_existing};
use crate::{cursor_format, cursor_parse, iso8601, new_note_id, now_ms};

/// Who a write from this command line is attributed to.
const ORIGIN: &str = "cli";

pub(crate) fn list(
    location: &Location,
    node: Option<&str>,
    status: Status,
    limit: usize,
    json: bool,
) -> ExitCode {
    let store = match open_existing(location, node) {
        Ok(store) => store,
        Err(message) => return fail(&message),
    };
    match store.list(status, limit) {
        Ok(notes) if json => emit_json(&notes),
        Ok(notes) => {
            let blocks: Vec<String> = notes.iter().map(note_block).collect();
            emit(&blocks_text(&blocks))
        }
        Err(error) => fail(&error.to_string()),
    }
}

pub(crate) fn show(location: &Location, node: Option<&str>, id: &str, json: bool) -> ExitCode {
    let store = match open_existing(location, node) {
        Ok(store) => store,
        Err(message) => return fail(&message),
    };
    match store.get(id) {
        Ok(Some(note)) if json => emit_json(&note),
        Ok(Some(note)) => {
            let block = note_block(&note);
            emit(&format!("{block}\n"))
        }
        Ok(None) => fail(&format!("no such note: {id}")),
        Err(error) => fail(&error.to_string()),
    }
}

pub(crate) fn add(
    location: &Location,
    node: Option<&str>,
    id: Option<&str>,
    words: &[String],
) -> ExitCode {
    let text = match content(words) {
        Ok(text) => text,
        Err(message) => return fail(&message),
    };
    // Adding opens an existing database like every other command: a note written into a
    // store the service never opens is the incident this exists to prevent.
    let mut store = match open_existing(location, node) {
        Ok(store) => store,
        Err(message) => return fail(&message),
    };
    let now = now_ms();
    let id = match id {
        Some(id) => id.to_owned(),
        None => match new_note_id(now) {
            Ok(id) => id,
            Err(message) => return fail(&message),
        },
    };
    report(store.put(&id, &text, now, ORIGIN, now), &id)
}

pub(crate) fn edit(
    location: &Location,
    node: Option<&str>,
    id: &str,
    words: &[String],
) -> ExitCode {
    let text = match content(words) {
        Ok(text) => text,
        Err(message) => return fail(&message),
    };
    let mut store = match open_existing(location, node) {
        Ok(store) => store,
        Err(message) => return fail(&message),
    };
    let now = now_ms();
    report(store.put(id, &text, now, ORIGIN, now), id)
}

/// The one line `add` and `edit` print: what happened and to which id.
fn report(outcome: Result<Put, dulynoted_store::Error>, id: &str) -> ExitCode {
    match outcome {
        Ok(Put::Created) => emit(&format!("created {id}\n")),
        Ok(Put::Edited) => emit(&format!("edited {id}\n")),
        Ok(Put::Unchanged) => emit(&format!("unchanged {id}\n")),
        Err(error) => fail(&error.to_string()),
    }
}

pub(crate) fn delete(location: &Location, node: Option<&str>, id: &str) -> ExitCode {
    let mut store = match open_existing(location, node) {
        Ok(store) => store,
        Err(message) => return fail(&message),
    };
    match store.delete(id, ORIGIN, now_ms()) {
        Ok(Delete::Deleted) => emit(&format!("deleted {id}\n")),
        Ok(Delete::Unchanged) => emit(&format!("already deleted {id}\n")),
        Ok(Delete::NotFound) => fail(&format!("no such note: {id}")),
        Err(error) => fail(&error.to_string()),
    }
}

pub(crate) fn handle(
    location: &Location,
    node: Option<&str>,
    id: &str,
    outcome: Option<&str>,
) -> ExitCode {
    let mut store = match open_existing(location, node) {
        Ok(store) => store,
        Err(message) => return fail(&message),
    };
    // An absent --outcome is the empty one: handled, with no note how.
    let outcome = outcome.unwrap_or("");
    match store.set_handled(id, Some(outcome), now_ms()) {
        Ok(SetHandled::Changed) => emit(&format!("handled {id}\n")),
        Ok(SetHandled::Unchanged) => emit(&format!("already handled {id}\n")),
        Ok(SetHandled::NotFound) => fail(&format!("no such note: {id}")),
        Err(error) => fail(&error.to_string()),
    }
}

pub(crate) fn unhandle(location: &Location, node: Option<&str>, id: &str) -> ExitCode {
    let mut store = match open_existing(location, node) {
        Ok(store) => store,
        Err(message) => return fail(&message),
    };
    match store.set_handled(id, None, now_ms()) {
        Ok(SetHandled::Changed) => emit(&format!("unhandled {id}\n")),
        Ok(SetHandled::Unchanged) => emit(&format!("already unhandled {id}\n")),
        Ok(SetHandled::NotFound) => fail(&format!("no such note: {id}")),
        Err(error) => fail(&error.to_string()),
    }
}

pub(crate) fn changes(
    location: &Location,
    node: Option<&str>,
    after: Option<&str>,
    limit: usize,
    json: bool,
) -> ExitCode {
    let store = match open_existing(location, node) {
        Ok(store) => store,
        Err(message) => return fail(&message),
    };
    let head = match store.head_rev() {
        Ok(head) => head,
        Err(error) => return fail(&error.to_string()),
    };
    let start = match after {
        Some(text) => match cursor_parse(text, store.store_id(), head) {
            Ok(rev) => rev,
            Err(message) => return fail(&message),
        },
        None => 0,
    };
    let (rows, cursor_rev) = match store.changes_since(start, limit) {
        Ok(page) => page,
        Err(error) => return fail(&error.to_string()),
    };
    let cursor = cursor_format(store.store_id(), cursor_rev);
    if json {
        let changes: Vec<serde_json::Value> = rows
            .iter()
            .map(|change| {
                serde_json::json!({
                    "rev": change.rev,
                    "note": &change.note,
                })
            })
            .collect();
        return emit_json(&serde_json::json!({
            "cursor": cursor,
            "changes": changes,
        }));
    }
    let blocks: Vec<String> = rows.iter().map(change_block).collect();
    let mut out = blocks_text(&blocks);
    out.push_str(&format!("cursor {cursor}\n"));
    emit(&out)
}

pub(crate) fn stats(location: &Location, node: Option<&str>, json: bool) -> ExitCode {
    let store = match open_existing(location, node) {
        Ok(store) => store,
        Err(message) => return fail(&message),
    };
    let stats = match store.stats() {
        Ok(stats) => stats,
        Err(error) => return fail(&error.to_string()),
    };
    // Which database this is, and whether a service is holding it: the two questions a
    // person asks when a pairing code or a note seems to have gone missing.
    let served = match dulynoted_store::served(&location.path) {
        Ok(served) => served,
        Err(error) => return fail(&format!("{}: {error}", location.describe())),
    };
    let db = location.path.display().to_string();
    let source = location.source.sentence();
    if json {
        return emit_json(&serde_json::json!({
            "total": stats.total,
            "unhandled": stats.unhandled,
            "handled": stats.handled,
            "deleted": stats.deleted,
            "headRev": stats.head_rev,
            "node": &stats.node,
            "storeId": &stats.store_id,
            "db": db,
            "dbSource": location.source.key(),
            "served": served,
        }));
    }
    let total = stats.total;
    let unhandled = stats.unhandled;
    let handled = stats.handled;
    let deleted = stats.deleted;
    let head_rev = stats.head_rev;
    let node = &stats.node;
    let store_id = &stats.store_id;
    let served = if served { "yes" } else { "no" };
    emit(&format!(
        "total     {total}\nunhandled {unhandled}\nhandled   {handled}\ndeleted   {deleted}\nhead rev  {head_rev}\nnode      {node}\nstore     {store_id}\ndatabase {db}\nsource {source}\nserved {served}\n"
    ))
}

/// The note text: the words joined by spaces, or all of stdin with its final newline dropped.
fn content(words: &[String]) -> Result<String, String> {
    if !words.is_empty() {
        return Ok(words.join(" "));
    }
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .map_err(|error| format!("cannot read stdin: {error}"))?;
    Ok(text.trim_end_matches(['\n', '\r']).to_owned())
}

/// One note as a terminal block. Every time is the local-free UTC form so two machines'
/// output sorts and compares.
fn note_block(note: &Note) -> String {
    let id = &note.id;
    let created = iso8601(note.created_ms);
    let origin = &note.origin;
    let state = handled(note);
    let text = indent(&note.text);
    format!("id      {id}\ncreated {created}\norigin  {origin}\nhandled {state}\ntext:\n{text}")
}

/// A change row: the same fields, plus the local rev it changed at, tombstones included.
fn change_block(change: &Changed) -> String {
    let note = &change.note;
    let rev = change.rev;
    let id = &note.id;
    let created = iso8601(note.created_ms);
    let origin = &note.origin;
    // A change row has no labelled column, so the state names itself: a tombstone, an inbox
    // note, or the time it was handled.
    let state = if note.deleted {
        "deleted".to_owned()
    } else if note.handled_ms.is_some() {
        format!("handled {}", handled(note))
    } else {
        "inbox".to_owned()
    };
    let mut block = format!("rev {rev}  {id}  {created}  origin={origin}  {state}");
    if !note.text.is_empty() {
        block.push('\n');
        block.push_str(&indent(&note.text));
    }
    block
}

/// The handled register as text: "no", a UTC time, and the outcome when there is one.
fn handled(note: &Note) -> String {
    let outcome = note
        .handled_outcome
        .as_deref()
        .filter(|outcome| !outcome.trim().is_empty());
    match (note.handled_ms, outcome) {
        (Some(ms), Some(outcome)) => format!("{} ({})", iso8601(ms), outcome.trim()),
        (Some(ms), None) => iso8601(ms),
        (None, _) => "no".to_owned(),
    }
}

fn indent(text: &str) -> String {
    text.lines()
        .map(|line| format!("  {line}"))
        .collect::<Vec<String>>()
        .join("\n")
}

/// Blocks separated by one blank line, with a final newline; empty stays empty.
fn blocks_text(blocks: &[String]) -> String {
    if blocks.is_empty() {
        return String::new();
    }
    let mut out = blocks.join("\n\n");
    out.push('\n');
    out
}
