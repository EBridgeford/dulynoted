#![allow(clippy::unwrap_used, clippy::expect_used)]

//! The tools, in process against an in-memory store: every tool, every argument error, every
//! outcome, text truncation on a char boundary, the change cursor and its refusals, and the
//! idempotent writes the inbox workflow depends on.

mod mcp_support;

use dulynoted_store::{Hlc, Note};
use serde_json::{Value, json};

use dulynoted::mcp::Level;
use mcp_support::{MINUTE, Memory, NOW, refusal, rejection, seed, tool};

/// The level that offers every tool.
const ALL: Level = Level::All;

/// One note worth of text more than `notes_list` returns in full.
const LONG_CHARS: usize = 4_001;

fn list(backend: &mut Memory, arguments: Value) -> Value {
    tool(backend, ALL, "notes_list", arguments)
}

fn get(backend: &mut Memory, id: &str) -> Value {
    tool(backend, ALL, "notes_get", json!({"id": id}))
}

fn stats(backend: &mut Memory) -> Value {
    tool(backend, ALL, "notes_stats", json!({}))
}

fn changes(backend: &mut Memory, arguments: Value) -> Value {
    tool(backend, ALL, "notes_changes", arguments)
}

fn add(backend: &mut Memory, arguments: Value) -> Value {
    tool(backend, ALL, "notes_add", arguments)
}

/// Three unhandled notes, one per minute, as the CLI would have written them.
fn seeded() -> Memory {
    let mut backend = Memory::new();
    seed(&mut backend, "n1", "buy milk", NOW);
    seed(&mut backend, "n2", "call the dentist", NOW + MINUTE);
    seed(&mut backend, "n3", "water the plants", NOW + 2 * MINUTE);
    backend
}

/// The ids of the notes in a `notes_list` answer, in order.
fn ids(listed: &Value) -> Vec<String> {
    listed["notes"]
        .as_array()
        .expect("a notes array")
        .iter()
        .map(|note| note["id"].as_str().expect("a note id").to_owned())
        .collect()
}

/// The cursor of the store as it is now.
fn head_cursor(backend: &Memory) -> String {
    format!(
        "{}-{}",
        backend.store.store_id(),
        backend.store.head_rev().expect("a head rev")
    )
}

#[test]
fn notes_list_defaults_to_the_oldest_unhandled_notes() {
    let mut backend = seeded();
    let listed = list(&mut backend, json!({}));
    assert_eq!(ids(&listed), vec!["n1", "n2", "n3"]);
    assert_eq!(listed["count"], 3);
    assert_eq!(listed["unhandledTotal"], 3);

    // A note view carries the whole contract.
    let first = &listed["notes"][0];
    assert_eq!(first["id"], "n1");
    assert_eq!(first["createdAt"], "2025-12-12T10:00:00.000Z");
    assert_eq!(first["createdMs"], NOW);
    assert_eq!(first["editedAt"], "2025-12-12T10:00:00.000Z");
    assert_eq!(first["editedMs"], NOW);
    assert_eq!(first["origin"], "cli");
    assert_eq!(first["local"], true);
    assert_eq!(first["handled"], false);
    assert_eq!(first["text"], "buy milk");
    assert!(first.get("truncated").is_none(), "{first}");
    assert!(first.get("handledAt").is_none(), "{first}");
    assert!(first.get("handledOutcome").is_none(), "{first}");
}

#[test]
fn notes_list_filters_and_pages_by_status() {
    let mut backend = seeded();
    tool(
        &mut backend,
        ALL,
        "notes_mark_handled",
        json!({"id": "n1", "outcome": "done"}),
    );
    tool(
        &mut backend,
        ALL,
        "notes_mark_handled",
        json!({"id": "n3", "outcome": "done"}),
    );

    let unhandled = list(&mut backend, json!({"status": "unhandled"}));
    assert_eq!(ids(&unhandled), vec!["n2"]);
    assert_eq!(unhandled["unhandledTotal"], 1);

    // Handled notes come newest first, all live notes too.
    let handled = list(&mut backend, json!({"status": "handled"}));
    assert_eq!(ids(&handled), vec!["n3", "n1"]);
    let all = list(&mut backend, json!({"status": "all"}));
    assert_eq!(ids(&all), vec!["n3", "n2", "n1"]);

    let page = list(&mut backend, json!({"limit": 2}));
    assert_eq!(ids(&page), vec!["n2"]);
    assert_eq!(page["count"], 1);
    assert_eq!(page["unhandledTotal"], 1);

    let empty = list(&mut backend, json!({"status": "handled", "limit": 1}));
    assert_eq!(ids(&empty), vec!["n3"]);
}

#[test]
fn notes_list_truncates_long_text_on_a_char_boundary() {
    let mut backend = Memory::new();
    // Every character is two bytes, so a byte-wise cut would split one or fall inside.
    let long = "é".repeat(LONG_CHARS);
    seed(&mut backend, "long", &long, NOW);
    seed(
        &mut backend,
        "exact",
        &"à".repeat(LONG_CHARS - 1),
        NOW + MINUTE,
    );

    let listed = list(&mut backend, json!({}));
    let cut = &listed["notes"][0];
    assert_eq!(cut["truncated"], true, "{cut}");
    let text = cut["text"].as_str().unwrap();
    assert_eq!(text.chars().count(), LONG_CHARS - 1);
    assert_eq!(text, "é".repeat(LONG_CHARS - 1));

    let whole = &listed["notes"][1];
    assert!(
        whole.get("truncated").is_none(),
        "an unbroken text is not marked: {whole}"
    );
    assert_eq!(
        whole["text"].as_str().unwrap().chars().count(),
        LONG_CHARS - 1
    );

    // notes_get never truncates.
    let one = get(&mut backend, "long");
    assert_eq!(one["text"].as_str().unwrap(), long);
    assert!(one.get("truncated").is_none(), "{one}");
}

#[test]
fn notes_get_returns_one_note_in_full() {
    let mut backend = seeded();
    let note = get(&mut backend, "n2");
    assert_eq!(note["id"], "n2");
    assert_eq!(note["text"], "call the dentist");
    assert_eq!(note["createdMs"], NOW + MINUTE);

    assert_eq!(
        refusal(&mut backend, ALL, "notes_get", json!({"id": "missing"})),
        "No such note."
    );
    tool(&mut backend, ALL, "notes_delete", json!({"id": "n2"}));
    assert_eq!(
        refusal(&mut backend, ALL, "notes_get", json!({"id": "n2"})),
        "No such note.",
        "a deleted note is gone"
    );
}

#[test]
fn notes_changes_reports_each_note_once_in_its_current_state() {
    let mut backend = seeded();
    let first = changes(&mut backend, json!({}));
    let rows = first["changes"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["id"], "n1");
    assert_eq!(rows[0]["rev"], 1);
    assert_eq!(rows[0]["deleted"], false);
    assert_eq!(rows[1]["rev"], 2);
    assert_eq!(rows[2]["rev"], 3);
    assert_eq!(first["cursor"], head_cursor(&backend));
    assert_eq!(first["more"], false);

    // Two writes to one note leave one row, carrying the state after both.
    tool(
        &mut backend,
        ALL,
        "notes_edit",
        json!({"id": "n1", "text": "buy oat milk"}),
    );
    tool(
        &mut backend,
        ALL,
        "notes_edit",
        json!({"id": "n1", "text": "buy oat milk and bread"}),
    );
    let rows = changes(&mut backend, json!({})).clone();
    let rows = rows["changes"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    let edited = rows
        .iter()
        .find(|row| row["id"] == "n1")
        .expect("n1 is in the feed");
    assert_eq!(edited["text"], "buy oat milk and bread");
    assert_eq!(edited["rev"], 5);
    assert_eq!(rows.iter().filter(|row| row["id"] == "n1").count(), 1);

    // A delete is a tombstone with no text.
    tool(&mut backend, ALL, "notes_delete", json!({"id": "n2"}));
    let rows = changes(&mut backend, json!({}));
    let deleted = rows["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "n2")
        .expect("n2 is in the feed")
        .clone();
    assert_eq!(deleted["deleted"], true);
    assert_eq!(deleted["text"], "");
    assert_eq!(deleted["rev"], 6);

    // Following the cursor yields only what is newer.
    let cursor = rows["cursor"].as_str().unwrap().to_owned();
    let quiet = changes(&mut backend, json!({"after": cursor}));
    assert_eq!(quiet["changes"], json!([]));
    assert_eq!(quiet["cursor"], head_cursor(&backend));
    assert_eq!(quiet["more"], false);
}

#[test]
fn notes_changes_pages_and_says_whether_more_is_waiting() {
    let mut backend = seeded();
    let first = changes(&mut backend, json!({"limit": 2}));
    assert_eq!(first["changes"].as_array().unwrap().len(), 2);
    assert_eq!(first["more"], true);
    let cursor = first["cursor"].as_str().unwrap().to_owned();
    assert!(cursor.starts_with(backend.store.store_id()), "{cursor}");

    let second = changes(&mut backend, json!({"limit": 2, "after": cursor}));
    let rows = second["changes"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], "n3");
    assert_eq!(second["more"], false);
    assert_eq!(second["cursor"], head_cursor(&backend));
}

#[test]
fn a_cursor_that_is_not_this_database_says_how_to_start_again() {
    let mut backend = seeded();
    let head = backend.store.head_rev().unwrap();
    let ahead = format!("{}-{}", backend.store.store_id(), head + 10);
    // A well formed cursor of a database this is certainly not.
    let other = if backend.store.store_id() == "0123456789abcdef" {
        "fedcba9876543210"
    } else {
        "0123456789abcdef"
    };

    for cursor in [
        format!("{other}-1"),
        "another-store-0".to_owned(),
        ahead,
        format!("{}-nonsense", backend.store.store_id()),
        "nonsense".to_owned(),
    ] {
        let sentence = refusal(&mut backend, ALL, "notes_changes", json!({"after": cursor}));
        assert!(
            sentence.contains("notes_list"),
            "the sentence does not send the model to notes_list: {sentence}"
        );
        assert!(
            sentence.contains("notes_changes without after"),
            "the sentence does not say how to recover: {sentence}"
        );
    }

    // A cursor of zero from this very store is the beginning, not an error.
    let beginning = format!("{}-0", backend.store.store_id());
    let rows = changes(&mut backend, json!({"after": beginning}));
    assert_eq!(rows["changes"].as_array().unwrap().len(), 3);
}

#[test]
fn notes_stats_counts_everything_and_gives_the_current_cursor() {
    let mut backend = Memory::new();
    let empty = stats(&mut backend);
    assert_eq!(empty["total"], 0);
    assert_eq!(empty["unhandled"], 0);
    assert_eq!(empty["handled"], 0);
    assert_eq!(empty["deleted"], 0);
    assert_eq!(empty["node"], "test-node");
    assert_eq!(empty["cursor"], format!("{}-0", backend.store.store_id()));

    seed(&mut backend, "n1", "one", NOW);
    seed(&mut backend, "n2", "two", NOW + MINUTE);
    seed(&mut backend, "n3", "three", NOW + 2 * MINUTE);
    tool(
        &mut backend,
        ALL,
        "notes_mark_handled",
        json!({"id": "n1", "outcome": "done"}),
    );
    tool(&mut backend, ALL, "notes_delete", json!({"id": "n2"}));

    let counted = stats(&mut backend);
    assert_eq!(counted["total"], 2, "live notes only: {counted}");
    assert_eq!(counted["unhandled"], 1);
    assert_eq!(counted["handled"], 1);
    assert_eq!(counted["deleted"], 1);
    assert_eq!(counted["cursor"], head_cursor(&backend));
}

#[test]
fn marking_handled_is_idempotent_and_keeps_the_first_outcome() {
    let mut backend = seeded();
    let marked = tool(
        &mut backend,
        ALL,
        "notes_mark_handled",
        json!({"id": "n1", "outcome": "  paid the bill  "}),
    );
    assert_eq!(
        marked,
        json!({"id": "n1", "changed": true, "handled": true})
    );

    let note = get(&mut backend, "n1");
    assert_eq!(note["handled"], true);
    assert_eq!(note["handledOutcome"], "paid the bill");
    assert_eq!(note["handledAt"], "2025-12-12T10:00:00.000Z");

    let again = tool(
        &mut backend,
        ALL,
        "notes_mark_handled",
        json!({"id": "n1", "outcome": "a different outcome"}),
    );
    assert_eq!(
        again,
        json!({"id": "n1", "changed": false, "handled": true})
    );
    assert_eq!(
        get(&mut backend, "n1")["handledOutcome"],
        "paid the bill",
        "a repeat keeps the first outcome"
    );

    // The note left the inbox.
    assert_eq!(ids(&list(&mut backend, json!({}))), vec!["n2", "n3"]);
}

#[test]
fn unhandled_notes_can_be_put_back() {
    let mut backend = seeded();
    tool(
        &mut backend,
        ALL,
        "notes_mark_handled",
        json!({"id": "n1", "outcome": "done"}),
    );
    let put_back = tool(&mut backend, ALL, "notes_unhandle", json!({"id": "n1"}));
    assert_eq!(
        put_back,
        json!({"id": "n1", "changed": true, "handled": false})
    );
    let note = get(&mut backend, "n1");
    assert_eq!(note["handled"], false);
    assert!(note.get("handledOutcome").is_none(), "{note}");
    assert_eq!(ids(&list(&mut backend, json!({}))), vec!["n1", "n2", "n3"]);

    let again = tool(&mut backend, ALL, "notes_unhandle", json!({"id": "n1"}));
    assert_eq!(
        again,
        json!({"id": "n1", "changed": false, "handled": false})
    );
}

#[test]
fn notes_mark_and_unhandle_refuse_a_note_they_cannot_see() {
    let mut backend = seeded();
    assert_eq!(
        refusal(
            &mut backend,
            ALL,
            "notes_mark_handled",
            json!({"id": "missing", "outcome": "done"})
        ),
        "No such note."
    );
    assert_eq!(
        refusal(
            &mut backend,
            ALL,
            "notes_unhandle",
            json!({"id": "missing"})
        ),
        "No such note."
    );
    tool(&mut backend, ALL, "notes_delete", json!({"id": "n1"}));
    assert_eq!(
        refusal(
            &mut backend,
            ALL,
            "notes_mark_handled",
            json!({"id": "n1", "outcome": "done"})
        ),
        "No such note.",
        "a deleted note cannot be handled"
    );
    assert_eq!(
        refusal(&mut backend, ALL, "notes_unhandle", json!({"id": "n1"})),
        "No such note."
    );
}

#[test]
fn notes_add_makes_an_id_and_records_the_mcp_origin() {
    let mut backend = Memory::new();
    let created = add(&mut backend, json!({"text": "héllo 😀"}));
    assert_eq!(created["result"], "created");
    let id = created["id"].as_str().unwrap().to_owned();
    assert!(dulynoted_store::valid_id(&id), "{id}");

    let note = get(&mut backend, &id);
    assert_eq!(note["text"], "héllo 😀");
    assert_eq!(note["origin"], "mcp");
    assert_eq!(note["createdMs"], NOW);
    assert_eq!(note["handled"], false);

    // A second add is never the same id.
    let another = add(&mut backend, json!({"text": "another"}));
    assert_ne!(another["id"], created["id"]);
    assert_eq!(ids(&list(&mut backend, json!({}))).len(), 2);
}

#[test]
fn notes_add_reports_created_edited_and_unchanged() {
    let mut backend = Memory::new();
    let created = add(&mut backend, json!({"id": "note-1", "text": "first"}));
    assert_eq!(created, json!({"id": "note-1", "result": "created"}));
    let unchanged = add(&mut backend, json!({"id": "note-1", "text": "first"}));
    assert_eq!(unchanged, json!({"id": "note-1", "result": "unchanged"}));
    let edited = add(&mut backend, json!({"id": "note-1", "text": "second"}));
    assert_eq!(edited, json!({"id": "note-1", "result": "edited"}));
    assert_eq!(get(&mut backend, "note-1")["text"], "second");

    // An add over a deleted id revives it.
    tool(&mut backend, ALL, "notes_delete", json!({"id": "note-1"}));
    let revived = add(&mut backend, json!({"id": "note-1", "text": "back again"}));
    assert_eq!(revived, json!({"id": "note-1", "result": "edited"}));
    assert_eq!(get(&mut backend, "note-1")["text"], "back again");
}

#[test]
fn notes_edit_changes_only_existing_live_notes() {
    let mut backend = seeded();
    let edited = tool(
        &mut backend,
        ALL,
        "notes_edit",
        json!({"id": "n1", "text": "buy oat milk"}),
    );
    assert_eq!(edited, json!({"id": "n1", "result": "edited"}));
    let unchanged = tool(
        &mut backend,
        ALL,
        "notes_edit",
        json!({"id": "n1", "text": "buy oat milk"}),
    );
    assert_eq!(unchanged, json!({"id": "n1", "result": "unchanged"}));

    // Editing keeps the handled register.
    tool(
        &mut backend,
        ALL,
        "notes_mark_handled",
        json!({"id": "n1", "outcome": "done"}),
    );
    tool(
        &mut backend,
        ALL,
        "notes_edit",
        json!({"id": "n1", "text": "buy oat milk today"}),
    );
    let note = get(&mut backend, "n1");
    assert_eq!(note["handled"], true);
    assert_eq!(note["handledOutcome"], "done");

    assert_eq!(
        refusal(
            &mut backend,
            ALL,
            "notes_edit",
            json!({"id": "missing", "text": "nothing"})
        ),
        "No such note."
    );
    tool(&mut backend, ALL, "notes_delete", json!({"id": "n2"}));
    assert_eq!(
        refusal(
            &mut backend,
            ALL,
            "notes_edit",
            json!({"id": "n2", "text": "revive?"})
        ),
        "No such note.",
        "an edit never creates"
    );
}

#[test]
fn notes_delete_reports_deleted_and_unchanged() {
    let mut backend = seeded();
    let deleted = tool(&mut backend, ALL, "notes_delete", json!({"id": "n1"}));
    assert_eq!(deleted, json!({"id": "n1", "result": "deleted"}));
    let again = tool(&mut backend, ALL, "notes_delete", json!({"id": "n1"}));
    assert_eq!(again, json!({"id": "n1", "result": "unchanged"}));
    assert_eq!(ids(&list(&mut backend, json!({}))), vec!["n2", "n3"]);
    assert_eq!(
        refusal(&mut backend, ALL, "notes_delete", json!({"id": "missing"})),
        "No such note."
    );
}

#[test]
fn every_tool_rejects_bad_arguments_naming_the_field() {
    let mut backend = seeded();
    let cases: Vec<(&str, Value, &str)> = vec![
        // notes_list
        ("notes_list", json!({"status": "bogus"}), "status"),
        ("notes_list", json!({"status": 3}), "status"),
        ("notes_list", json!({"limit": 0}), "limit"),
        ("notes_list", json!({"limit": 101}), "limit"),
        ("notes_list", json!({"limit": 2.5}), "limit"),
        ("notes_list", json!({"limit": "20"}), "limit"),
        ("notes_list", json!({"verbose": true}), "verbose"),
        // notes_get
        ("notes_get", json!({}), "id"),
        ("notes_get", json!({"id": 3}), "id"),
        ("notes_get", json!({"id": "not a valid id"}), "id"),
        ("notes_get", json!({"id": ""}), "id"),
        ("notes_get", json!({"ids": "n1"}), "ids"),
        // notes_changes
        ("notes_changes", json!({"limit": 0}), "limit"),
        ("notes_changes", json!({"limit": 201}), "limit"),
        ("notes_changes", json!({"after": 3}), "after"),
        ("notes_changes", json!({"before": "x"}), "before"),
        // notes_stats
        ("notes_stats", json!({"limit": 1}), "limit"),
        // notes_mark_handled
        ("notes_mark_handled", json!({"id": "n1"}), "outcome"),
        ("notes_mark_handled", json!({"outcome": "done"}), "id"),
        (
            "notes_mark_handled",
            json!({"id": "n1", "outcome": 3}),
            "outcome",
        ),
        (
            "notes_mark_handled",
            json!({"id": "n1", "outcome": "  "}),
            "outcome",
        ),
        (
            "notes_mark_handled",
            json!({"id": "n1", "outcome": "x".repeat(2001)}),
            "outcome",
        ),
        (
            "notes_mark_handled",
            json!({"id": "n1", "outcome": "done", "note": "n1"}),
            "note",
        ),
        // notes_unhandle
        ("notes_unhandle", json!({}), "id"),
        (
            "notes_unhandle",
            json!({"id": "n1", "outcome": "x"}),
            "outcome",
        ),
        // notes_add
        ("notes_add", json!({}), "text"),
        ("notes_add", json!({"text": ""}), "text"),
        ("notes_add", json!({"text": "   "}), "text"),
        ("notes_add", json!({"text": 3}), "text"),
        ("notes_add", json!({"text": "x".repeat(65_537)}), "text"),
        (
            "notes_add",
            json!({"text": "x", "id": "not a valid id"}),
            "id",
        ),
        ("notes_add", json!({"text": "x", "note": "y"}), "note"),
        // notes_edit
        ("notes_edit", json!({"text": "x"}), "id"),
        ("notes_edit", json!({"id": "n1"}), "text"),
        ("notes_edit", json!({"id": "n1", "text": ""}), "text"),
        (
            "notes_edit",
            json!({"id": "n1", "text": "x", "outcome": "y"}),
            "outcome",
        ),
        // notes_delete
        ("notes_delete", json!({}), "id"),
        (
            "notes_delete",
            json!({"id": "n1", "reason": "why"}),
            "reason",
        ),
    ];
    for (name, arguments, needle) in cases {
        let (code, message) = rejection(&mut backend, ALL, name, arguments.clone());
        assert_eq!(code, -32602, "{name} {arguments}: {message}");
        assert!(
            message.contains(needle),
            "{name} {arguments}: the message does not name {needle:?}: {message}"
        );
    }

    // Nothing the refused calls carried was written.
    let counted = stats(&mut backend);
    assert_eq!(counted["total"], 3);
    assert_eq!(counted["unhandled"], 3);
    assert_eq!(counted["handled"], 0);
    assert_eq!(counted["deleted"], 0);
}

#[test]
fn the_largest_legal_text_and_outcome_are_accepted() {
    let mut backend = Memory::new();
    let text = "a".repeat(65_536);
    let created = add(&mut backend, json!({"text": text}));
    let id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(get(&mut backend, &id)["text"], text);

    let outcome = "b".repeat(2_000);
    let marked = tool(
        &mut backend,
        ALL,
        "notes_mark_handled",
        json!({"id": id, "outcome": outcome}),
    );
    assert_eq!(marked["changed"], true);
    assert_eq!(get(&mut backend, &id)["handledOutcome"], outcome);
}

#[test]
fn an_empty_notes_changes_argument_and_a_null_after_start_at_the_beginning() {
    let mut backend = seeded();
    for arguments in [
        json!({}),
        json!({"after": null}),
        json!({"after": Value::Null}),
    ] {
        let rows = changes(&mut backend, arguments.clone());
        assert_eq!(
            rows["changes"].as_array().unwrap().len(),
            3,
            "{arguments}: a null after means the beginning"
        );
    }
}

/// A row as a peer would send it: stamped by that peer's node, so this database only relays
/// it. A note this machine wrote is stamped with its own node, and `local` says which.
fn replicated(id: &str, text: &str, stamp: i64) -> Note {
    Note {
        id: id.to_owned(),
        created_ms: stamp,
        text: text.to_owned(),
        deleted: false,
        origin: "phone".to_owned(),
        edited_ms: stamp,
        edit: Hlc::new(stamp, 0, "peer-node"),
        handled_ms: None,
        handled_outcome: None,
        handled: Hlc::new(stamp, 0, "peer-node"),
    }
}

#[test]
fn every_note_view_says_whether_this_machine_made_the_last_write() {
    let mut backend = seeded();
    backend
        .store
        .merge(&[replicated("r1", "typed on the phone", NOW)], NOW)
        .expect("merge");

    let listed = list(&mut backend, json!({"status": "all"}));
    let notes = listed["notes"].as_array().expect("notes");
    let local = |id: &str| {
        notes
            .iter()
            .find(|note| note["id"] == id)
            .expect("the note")
            .clone()
    };
    assert_eq!(local("n1")["local"], true, "written through this machine");
    assert_eq!(local("r1")["local"], false, "arrived by replication");

    // notes_get and notes_changes carry the same flag.
    assert_eq!(get(&mut backend, "r1")["local"], false);
    let feed = changes(&mut backend, json!({}));
    let rows = feed["changes"].as_array().expect("changes");
    let replicated_row = rows
        .iter()
        .find(|row| row["id"] == "r1")
        .expect("the replicated change");
    assert_eq!(replicated_row["local"], false);
    assert_eq!(
        rows.iter().find(|row| row["id"] == "n1").expect("n1")["local"],
        true
    );
}

#[test]
fn notes_changes_truncates_long_text_like_notes_list() {
    let mut backend = Memory::new();
    let long = "é".repeat(LONG_CHARS);
    seed(&mut backend, "long", &long, NOW);

    let feed = changes(&mut backend, json!({}));
    let row = &feed["changes"][0];
    assert_eq!(row["truncated"], true, "{row}");
    let text = row["text"].as_str().expect("text");
    assert_eq!(text.chars().count(), LONG_CHARS - 1);
    assert_eq!(text, "é".repeat(LONG_CHARS - 1));

    // One short enough to fit is not marked, and notes_get still returns it whole.
    seed(&mut backend, "short", "buy milk", NOW + MINUTE);
    let feed = changes(&mut backend, json!({}));
    let short = feed["changes"]
        .as_array()
        .expect("changes")
        .iter()
        .find(|row| row["id"] == "short")
        .expect("the short note")
        .clone();
    assert!(short.get("truncated").is_none(), "{short}");
    assert_eq!(
        get(&mut backend, "long")["text"].as_str(),
        Some(long.as_str())
    );
}
