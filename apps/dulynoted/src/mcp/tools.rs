//! The tool table and the tool handlers: names, schemas and argument checks live together
//! so the advertised schema and the accepted arguments cannot drift apart.
//!
//! The phrasing throughout assumes the caller is a model: every argument error names the
//! field, every refusal is one sentence it can act on, and note text is only ever data.
use dulynoted_store::{
    Changed, Delete, Error, MAX_OUTCOME, MAX_TEXT, Note, Put, SetHandled, Status, valid_id,
};
use serde_json::{Map, Value, json};

use crate::{cursor_format, cursor_parse, iso8601, new_note_id};

use super::{Backend, Level, Outcome};

/// `notes_list` cuts each text to this many characters (not bytes) so one long transcript
/// cannot fill a context window.
const MAX_LIST_TEXT_CHARS: usize = 4_000;

const DEFAULT_LIST_LIMIT: i64 = 20;
const MAX_LIST_LIMIT: i64 = 100;
const DEFAULT_CHANGES_LIMIT: i64 = 100;
const MAX_CHANGES_LIMIT: i64 = 200;

/// The origin every local write from this surface carries.
const ORIGIN: &str = "mcp";

/// The one refusal for an id no live note has.
const NO_SUCH_NOTE: &str = "No such note.";

/// Every tool with the level that offers it, in `tools/list` order.
const TABLE: [(&str, Level); 9] = [
    ("notes_list", Level::Read),
    ("notes_get", Level::Read),
    ("notes_changes", Level::Read),
    ("notes_stats", Level::Read),
    ("notes_mark_handled", Level::Triage),
    ("notes_unhandle", Level::Triage),
    ("notes_add", Level::All),
    ("notes_edit", Level::All),
    ("notes_delete", Level::All),
];

/// Whether `level` offers the tool `name`.
pub(super) fn offered(level: Level, name: &str) -> bool {
    TABLE
        .iter()
        .any(|(candidate, tier)| *candidate == name && *tier <= level)
}

/// The tool definitions `tools/list` returns at `level`.
pub(super) fn definitions(level: Level) -> Vec<Value> {
    TABLE
        .iter()
        .filter(|(_, tier)| *tier <= level)
        .filter_map(|(name, _)| definition(name))
        .collect()
}

/// One tool definition, with everything the schema rules require of it.
fn definition(name: &str) -> Option<Value> {
    Some(match name {
        "notes_list" => json!({
            "name": "notes_list",
            "title": "List notes",
            "description": "The user's notes, oldest first when listing the unhandled inbox, so work happens in the order the notes arrived. status picks the inbox (unhandled, the default), the handled notes, or all live notes. Each note is a view whose text is cut to its first 4000 characters with truncated: true when it was longer; read the whole note with notes_get. local is true when this machine made the note's last write and false when it arrived by replication. count says how many are returned and unhandledTotal how many notes are still unhandled.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "status": {
                        "type": "string",
                        "enum": ["unhandled", "handled", "all"],
                        "default": "unhandled",
                        "description": "Which notes to return: unhandled (the default inbox), handled, or all live notes.",
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 100,
                        "default": 20,
                        "description": "How many notes to return at most, 1 to 100; defaults to 20.",
                    },
                },
                "additionalProperties": false,
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false},
        }),
        "notes_get" => json!({
            "name": "notes_get",
            "title": "Get note",
            "description": "One note in full by id, its text uncut, with createdAt, createdMs, editedAt, editedMs, origin, local, handled and, when handled, handledAt and handledOutcome. local is true when this machine made the last write and false when the note arrived by replication. Use it before doing the work a note asks for. An id no live note has, including a deleted one, is refused with \"No such note.\"",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "The note id, as notes_list gave it.",
                    },
                },
                "required": ["id"],
                "additionalProperties": false,
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false},
        }),
        "notes_changes" => json!({
            "name": "notes_changes",
            "title": "Changes since a cursor",
            "description": "What changed in this database after a cursor, oldest change first. Pass the cursor a previous call returned as after; without after it starts at the beginning. Each change is the note's CURRENT state, so a note changed twice appears once, with deleted and rev added; a deleted note has deleted true and empty text. Each text is cut to its first 4000 characters with truncated: true when it was longer, like notes_list; read one in full with notes_get. cursor is the position to pass back and more says whether further changes are already waiting. The server keeps no per-client state, so the cursor is the whole state. A cursor from another database, or one ahead of this one, is refused: read the notes again with notes_list and call this without after.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "after": {
                        "type": "string",
                        "description": "The cursor a previous call returned; omit it to start at the beginning.",
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 200,
                        "default": 100,
                        "description": "How many changes to return at most, 1 to 200; defaults to 100. more says whether more are waiting.",
                    },
                },
                "additionalProperties": false,
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false},
        }),
        "notes_stats" => json!({
            "name": "notes_stats",
            "title": "Note counts",
            "description": "Counts over this database: total live notes, unhandled, handled and deleted tombstones, the node name, and cursor, the current position, so a poller can start from now with notes_changes.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false,
            },
            "annotations": {"readOnlyHint": true, "openWorldHint": false},
        }),
        "notes_mark_handled" => json!({
            "name": "notes_mark_handled",
            "title": "Mark note handled",
            "description": "Record that a note has been handled, with a one-line outcome saying what was done. Call it only AFTER the work the note asks for is actually done: it moves the note out of the user's inbox. An already handled note answers changed false and keeps its first outcome, so repeating a call is safe.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "The id of the note that was handled.",
                    },
                    "outcome": {
                        "type": "string",
                        "maxLength": 2000,
                        "description": "What was done about the note, in one short sentence of at most 2000 bytes.",
                    },
                },
                "required": ["id", "outcome"],
                "additionalProperties": false,
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false},
        }),
        "notes_unhandle" => json!({
            "name": "notes_unhandle",
            "title": "Return note to the inbox",
            "description": "Return a handled note to the unhandled inbox, for example when it was marked handled by mistake. changed is false when it was already unhandled.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "The id of the note to return to the inbox.",
                    },
                },
                "required": ["id"],
                "additionalProperties": false,
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false},
        }),
        "notes_add" => json!({
            "name": "notes_add",
            "title": "Add note",
            "description": "Store one note of the user's own text, as the user's dictated or typed note, with origin mcp. Without id a fresh time-ordered id is made. result is created for a new note, edited when the id already existed and its text changed, and unchanged when the same text was already stored. The new note is in the unhandled inbox.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": {
                        "type": "string",
                        "maxLength": 65536,
                        "description": "The note text, 1 to 65536 bytes, exactly as the user said or typed it.",
                    },
                    "id": {
                        "type": "string",
                        "description": "Optional id to store the note under; omit it to have one made.",
                    },
                },
                "required": ["text"],
                "additionalProperties": false,
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false},
        }),
        "notes_edit" => json!({
            "name": "notes_edit",
            "title": "Edit note",
            "description": "Replace the text of an existing note; an edit never creates one, so an unknown or deleted id is refused with \"No such note.\" The handled state is kept. result is edited, or unchanged when the note already had that text.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "The id of the note to change.",
                    },
                    "text": {
                        "type": "string",
                        "maxLength": 65536,
                        "description": "The new note text, 1 to 65536 bytes, replacing the old one.",
                    },
                },
                "required": ["id", "text"],
                "additionalProperties": false,
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false},
        }),
        "notes_delete" => json!({
            "name": "notes_delete",
            "title": "Delete note",
            "description": "Delete a note: its text is cleared and the note leaves every listing, while a tombstone stays so the delete reaches every device. An unknown id is refused; deleting an already deleted note answers result unchanged.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "The id of the note to delete.",
                    },
                },
                "required": ["id"],
                "additionalProperties": false,
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": true, "idempotentHint": true, "openWorldHint": false},
        }),
        _ => return None,
    })
}

/// Runs the named tool, which the level has already been checked to offer. `Err` is a
/// validation failure to report as -32602; `Outcome::Refused` is one sentence for the model.
pub(super) fn invoke(
    name: &str,
    arguments: &Map<String, Value>,
    backend: &mut dyn Backend,
    now_ms: i64,
) -> Result<Outcome, String> {
    match name {
        "notes_list" => notes_list(arguments, backend),
        "notes_get" => notes_get(arguments, backend),
        "notes_changes" => notes_changes(arguments, backend),
        "notes_stats" => notes_stats(arguments, backend),
        "notes_mark_handled" => mark_handled(arguments, backend, now_ms),
        "notes_unhandle" => unhandle(arguments, backend, now_ms),
        "notes_add" => add(arguments, backend, now_ms),
        "notes_edit" => edit(arguments, backend, now_ms),
        "notes_delete" => delete(arguments, backend, now_ms),
        // The level check rejects every other name before this is reached.
        other => Err(format!("Unknown tool: {other}")),
    }
}

fn notes_list(
    arguments: &Map<String, Value>,
    backend: &mut dyn Backend,
) -> Result<Outcome, String> {
    only_fields("notes_list", arguments, &["status", "limit"])?;
    let status = status_of(arguments)?;
    let limit = limit_of(arguments, DEFAULT_LIST_LIMIT, MAX_LIST_LIMIT)?;
    finished(backend.with_store(&mut |store| {
        let notes = store.list(status, limit).map_err(failed)?;
        let unhandled_total = store.stats().map_err(failed)?.unhandled;
        let node = store.node();
        let views: Vec<Value> = notes
            .iter()
            .map(|note| note_view(note, true, node))
            .collect();
        Ok(json!({
            "notes": views,
            "count": views.len(),
            "unhandledTotal": unhandled_total,
        }))
    }))
}

fn notes_get(arguments: &Map<String, Value>, backend: &mut dyn Backend) -> Result<Outcome, String> {
    only_fields("notes_get", arguments, &["id"])?;
    let id = note_id(arguments, "id")?;
    finished(
        backend.with_store(&mut |store| match store.get(&id).map_err(failed)? {
            Some(note) => Ok(note_view(&note, false, store.node())),
            None => Err(NO_SUCH_NOTE.to_owned()),
        }),
    )
}

fn notes_changes(
    arguments: &Map<String, Value>,
    backend: &mut dyn Backend,
) -> Result<Outcome, String> {
    only_fields("notes_changes", arguments, &["after", "limit"])?;
    let after = optional_string(arguments, "after")?;
    let limit = limit_of(arguments, DEFAULT_CHANGES_LIMIT, MAX_CHANGES_LIMIT)?;
    finished(backend.with_store(&mut |store| {
        let stats = store.stats().map_err(failed)?;
        let from = match &after {
            Some(text) => cursor_parse(text, &stats.store_id, stats.head_rev)
                .map_err(|sentence| format!("{sentence}. {}", RE_READ))?,
            None => 0,
        };
        // One row beyond the page says whether more are already waiting.
        let (mut rows, _) = store
            .changes_since(from, limit.saturating_add(1))
            .map_err(failed)?;
        let more = rows.len() > limit;
        rows.truncate(limit);
        let cursor = rows.last().map_or(from, |row| row.rev);
        let node = store.node();
        let changes: Vec<Value> = rows.iter().map(|row| change_view(row, node)).collect();
        Ok(json!({
            "changes": changes,
            "cursor": cursor_format(&stats.store_id, cursor),
            "more": more,
        }))
    }))
}

/// Appended to a cursor problem so the model knows how to recover.
const RE_READ: &str = "Read the notes again with notes_list, then call notes_changes without after to start a new cursor.";

fn notes_stats(
    arguments: &Map<String, Value>,
    backend: &mut dyn Backend,
) -> Result<Outcome, String> {
    only_fields("notes_stats", arguments, &[])?;
    finished(backend.with_store(&mut |store| {
        let stats = store.stats().map_err(failed)?;
        Ok(json!({
            "total": stats.total,
            "unhandled": stats.unhandled,
            "handled": stats.handled,
            "deleted": stats.deleted,
            "node": stats.node,
            "cursor": cursor_format(&stats.store_id, stats.head_rev),
        }))
    }))
}

fn mark_handled(
    arguments: &Map<String, Value>,
    backend: &mut dyn Backend,
    now_ms: i64,
) -> Result<Outcome, String> {
    only_fields("notes_mark_handled", arguments, &["id", "outcome"])?;
    let id = note_id(arguments, "id")?;
    let outcome = outcome_of(arguments)?;
    finished(backend.with_store(&mut |store| {
        match store
            .set_handled(&id, Some(&outcome), now_ms)
            .map_err(failed)?
        {
            SetHandled::NotFound => Err(NO_SUCH_NOTE.to_owned()),
            SetHandled::Unchanged => Ok(json!({"id": id, "changed": false, "handled": true})),
            SetHandled::Changed => Ok(json!({"id": id, "changed": true, "handled": true})),
        }
    }))
}

fn unhandle(
    arguments: &Map<String, Value>,
    backend: &mut dyn Backend,
    now_ms: i64,
) -> Result<Outcome, String> {
    only_fields("notes_unhandle", arguments, &["id"])?;
    let id = note_id(arguments, "id")?;
    finished(backend.with_store(&mut |store| {
        match store.set_handled(&id, None, now_ms).map_err(failed)? {
            SetHandled::NotFound => Err(NO_SUCH_NOTE.to_owned()),
            SetHandled::Unchanged => Ok(json!({"id": id, "changed": false, "handled": false})),
            SetHandled::Changed => Ok(json!({"id": id, "changed": true, "handled": false})),
        }
    }))
}

fn add(
    arguments: &Map<String, Value>,
    backend: &mut dyn Backend,
    now_ms: i64,
) -> Result<Outcome, String> {
    only_fields("notes_add", arguments, &["text", "id"])?;
    let text = text_of(arguments)?;
    let given = match optional_string(arguments, "id")? {
        Some(id) => Some(note_id_text(&id)?),
        None => None,
    };
    finished(backend.with_store(&mut |store| {
        let id = match &given {
            Some(id) => id.clone(),
            None => new_note_id(now_ms)?,
        };
        let put = store
            .put(&id, &text, now_ms, ORIGIN, now_ms)
            .map_err(failed)?;
        Ok(json!({"id": id, "result": put_name(put)}))
    }))
}

fn edit(
    arguments: &Map<String, Value>,
    backend: &mut dyn Backend,
    now_ms: i64,
) -> Result<Outcome, String> {
    only_fields("notes_edit", arguments, &["id", "text"])?;
    let id = note_id(arguments, "id")?;
    let text = text_of(arguments)?;
    finished(backend.with_store(&mut |store| {
        // An edit must not create: only a live note keeps its created time and its handled
        // register.
        let Some(current) = store.get(&id).map_err(failed)? else {
            return Err(NO_SUCH_NOTE.to_owned());
        };
        let put = store
            .put(&id, &text, current.created_ms, ORIGIN, now_ms)
            .map_err(failed)?;
        Ok(json!({"id": id, "result": put_name(put)}))
    }))
}

fn delete(
    arguments: &Map<String, Value>,
    backend: &mut dyn Backend,
    now_ms: i64,
) -> Result<Outcome, String> {
    only_fields("notes_delete", arguments, &["id"])?;
    let id = note_id(arguments, "id")?;
    finished(backend.with_store(&mut |store| {
        match store.delete(&id, ORIGIN, now_ms).map_err(failed)? {
            Delete::Deleted => Ok(json!({"id": id, "result": "deleted"})),
            Delete::Unchanged => Ok(json!({"id": id, "result": "unchanged"})),
            Delete::NotFound => Err(NO_SUCH_NOTE.to_owned()),
        }
    }))
}

/// Turns a backend answer into a tool outcome.
fn finished(answer: Result<Value, String>) -> Result<Outcome, String> {
    Ok(match answer {
        Ok(value) => Outcome::Done(value),
        Err(sentence) => Outcome::Refused(sentence),
    })
}

/// A store failure is the tool's failure, not a protocol error: a broken database keeps the
/// session alive and the sentence says what broke.
fn failed(error: Error) -> String {
    format!("The notes store failed: {error}")
}

fn put_name(put: Put) -> &'static str {
    match put {
        Put::Created => "created",
        Put::Edited => "edited",
        Put::Unchanged => "unchanged",
    }
}

/// One note as the tools expose it. `truncate` shortens the text for lists; every other
/// tool returns it whole. `local` is the one provenance bit a peer cannot forge: the store
/// stamps every write made through this machine with its own node.
fn note_view(note: &Note, truncate: bool, node: &str) -> Value {
    let mut view = Map::new();
    view.insert("id".to_owned(), json!(note.id));
    view.insert("createdAt".to_owned(), json!(iso8601(note.created_ms)));
    view.insert("createdMs".to_owned(), json!(note.created_ms));
    view.insert("editedAt".to_owned(), json!(iso8601(note.edited_ms)));
    view.insert("editedMs".to_owned(), json!(note.edited_ms));
    view.insert("origin".to_owned(), json!(note.origin));
    view.insert("local".to_owned(), json!(note.edit.node == node));
    view.insert("handled".to_owned(), json!(note.handled_ms.is_some()));
    if let Some(handled_ms) = note.handled_ms {
        view.insert("handledAt".to_owned(), json!(iso8601(handled_ms)));
    }
    if let Some(outcome) = &note.handled_outcome {
        view.insert("handledOutcome".to_owned(), json!(outcome));
    }
    if truncate {
        let (text, cut) = truncate_text(&note.text);
        view.insert("text".to_owned(), json!(text));
        if cut {
            view.insert("truncated".to_owned(), json!(true));
        }
    } else {
        view.insert("text".to_owned(), json!(note.text));
    }
    Value::Object(view)
}

/// One change of `notes_changes`: the note's current state plus `deleted` and `rev`. The
/// text is cut like `notes_list`, so one change page cannot carry 200 whole transcripts.
fn change_view(change: &Changed, node: &str) -> Value {
    let mut view = match note_view(&change.note, true, node) {
        Value::Object(view) => view,
        other => return other,
    };
    view.insert("deleted".to_owned(), json!(change.note.deleted));
    view.insert("rev".to_owned(), json!(change.rev));
    Value::Object(view)
}

/// The first `MAX_LIST_TEXT_CHARS` characters, cut on a char boundary so multi-byte text
/// (emoji, accents) never splits, and whether anything was dropped.
fn truncate_text(text: &str) -> (String, bool) {
    match text.char_indices().nth(MAX_LIST_TEXT_CHARS) {
        Some((index, _)) => (text[..index].to_owned(), true),
        None => (text.to_owned(), false),
    }
}

/// The `status` argument: the unhandled inbox when absent.
fn status_of(arguments: &Map<String, Value>) -> Result<Status, String> {
    match optional_string(arguments, "status")? {
        None => Ok(Status::Unhandled),
        Some(text) => match text.as_str() {
            "unhandled" => Ok(Status::Unhandled),
            "handled" => Ok(Status::Handled),
            "all" => Ok(Status::All),
            _ => Err("status must be \"unhandled\", \"handled\" or \"all\"".to_owned()),
        },
    }
}

/// A required note id argument, checked against the id rule so a typo is a bad argument
/// rather than a look-up miss.
fn note_id(arguments: &Map<String, Value>, field: &str) -> Result<String, String> {
    note_id_text(&required_string(arguments, field)?)
}

fn note_id_text(id: &str) -> Result<String, String> {
    if !valid_id(id) {
        return Err(format!(
            "id is not a valid note id: {id:?} must be 1 to 128 characters of letters, digits, '.', '_' or '-'"
        ));
    }
    Ok(id.to_owned())
}

/// The `outcome` argument: one to 2000 bytes of text after trimming.
fn outcome_of(arguments: &Map<String, Value>) -> Result<String, String> {
    let outcome = required_string(arguments, "outcome")?;
    let trimmed = outcome.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_OUTCOME {
        return Err(format!("outcome must be 1 to {MAX_OUTCOME} bytes of text"));
    }
    Ok(trimmed.to_owned())
}

/// The `text` argument: one to 65536 bytes and not only whitespace, which is what the store
/// would otherwise refuse as an internal error.
fn text_of(arguments: &Map<String, Value>) -> Result<String, String> {
    let text = required_string(arguments, "text")?;
    if text.is_empty() || text.len() > MAX_TEXT {
        return Err(format!("text must be 1 to {MAX_TEXT} bytes"));
    }
    if text.trim().is_empty() {
        return Err("text must not be only whitespace".to_owned());
    }
    Ok(text)
}

/// Rejects an argument the tool does not know, naming it.
fn only_fields(
    label: &str,
    arguments: &Map<String, Value>,
    allowed: &[&str],
) -> Result<(), String> {
    match arguments
        .keys()
        .find(|key| !allowed.contains(&key.as_str()))
    {
        Some(key) => Err(format!("{label} has no argument named {key:?}")),
        None => Ok(()),
    }
}

/// An optional string argument; any other type is a validation failure.
fn optional_string(arguments: &Map<String, Value>, field: &str) -> Result<Option<String>, String> {
    match arguments.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(format!("{field} must be a string")),
    }
}

/// A required string argument.
fn required_string(arguments: &Map<String, Value>, field: &str) -> Result<String, String> {
    match arguments.get(field) {
        None => Err(format!("missing required argument {field}")),
        Some(Value::String(text)) => Ok(text.clone()),
        Some(_) => Err(format!("{field} must be a string")),
    }
}

/// An optional integer argument; any other type is a validation failure.
fn optional_integer(arguments: &Map<String, Value>, field: &str) -> Result<Option<i64>, String> {
    match arguments.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => match number.as_i64() {
            Some(value) => Ok(Some(value)),
            None => Err(format!("{field} must be an integer")),
        },
        Some(_) => Err(format!("{field} must be an integer")),
    }
}

/// An optional count argument: `default` when absent, 1 to `max` otherwise.
fn limit_of(arguments: &Map<String, Value>, default: i64, max: i64) -> Result<usize, String> {
    match optional_integer(arguments, "limit")? {
        None => Ok(usize::try_from(default).unwrap_or(1)),
        Some(value) if (1..=max).contains(&value) => Ok(usize::try_from(value).unwrap_or(1)),
        Some(_) => Err(format!("limit must be between 1 and {max}")),
    }
}
