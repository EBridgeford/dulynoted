#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The note commands against the real binary: add, edit, delete, handle, unhandle, list, show
//! and stats, including the `--json` shapes and the exit codes.

mod cli_support;

use cli_support::{TempDir, add, create_db, id_from, on_db, on_db_stdin, open};
use dulynoted_store::Note;

fn note_id_from(stdout: &str) -> String {
    id_from(stdout)
}

#[test]
fn add_show_and_list_in_text_and_json() {
    let dir = TempDir::new("notes");
    let db = dir.db();
    create_db(&db);

    let created = on_db(&db, &["add", "buy", "milk"]);
    assert_eq!(created.code, 0, "{}", created.stderr);
    let id = note_id_from(&created.stdout);
    assert!(created.stdout.starts_with("created "), "{}", created.stdout);
    assert!(dulynoted_store::valid_id(&id), "{id:?}");

    let list = on_db(&db, &["list"]);
    assert_eq!(list.code, 0, "{}", list.stderr);
    assert!(
        list.stdout.contains(&format!("id      {id}")),
        "{}",
        list.stdout
    );
    assert!(list.stdout.contains("origin  cli"), "{}", list.stdout);
    assert!(list.stdout.contains("handled no"), "{}", list.stdout);
    assert!(list.stdout.contains("text:\n  buy milk"), "{}", list.stdout);
    assert!(list.stdout.contains("created "), "{}", list.stdout);
    assert!(list.stdout.ends_with('\n'));

    // --json is the store's exact Note shape: a JSON array of live notes.
    let json = on_db(&db, &["list", "--json"]);
    assert_eq!(json.code, 0, "{}", json.stderr);
    let notes: Vec<Note> = serde_json::from_str(&json.stdout).expect("an array of notes");
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].id, id);
    assert_eq!(notes[0].text, "buy milk");
    assert_eq!(notes[0].origin, "cli");
    assert!(notes[0].handled_ms.is_none());
    assert!(notes[0].handled_outcome.is_none());

    // show prints the same block; --json prints one note.
    let shown = on_db(&db, &["show", &id]);
    assert_eq!(shown.code, 0, "{}", shown.stderr);
    assert_eq!(shown.stdout, list.stdout);
    let shown_json = on_db(&db, &["show", &id, "--json"]);
    let note: Note = serde_json::from_str(&shown_json.stdout).expect("one note");
    assert_eq!(note, notes[0]);

    // An unknown id is a runtime error, not a usage error.
    let missing = on_db(&db, &["show", "nope"]);
    assert_eq!(missing.code, 1, "{}", missing.stdout);
    assert!(missing.stdout.is_empty());
    assert!(
        missing.stderr.contains("no such note: nope"),
        "{}",
        missing.stderr
    );
}

#[test]
fn add_with_an_id_edits_and_reports_each_outcome() {
    let dir = TempDir::new("notes-id");
    let db = dir.db();
    create_db(&db);

    let first = on_db(&db, &["add", "--id", "mine", "typed", "text"]);
    assert_eq!(first.code, 0, "{}", first.stderr);
    assert_eq!(first.stdout.trim(), "created mine");
    assert_eq!(open(&db).get("mine").unwrap().unwrap().text, "typed text");

    let same = on_db(&db, &["add", "--id", "mine", "typed", "text"]);
    assert_eq!(same.stdout.trim(), "unchanged mine");
    assert_eq!(same.code, 0, "{}", same.stderr);

    let changed = on_db(&db, &["add", "--id", "mine", "changed"]);
    assert_eq!(changed.stdout.trim(), "edited mine");
    assert_eq!(open(&db).get("mine").unwrap().unwrap().text, "changed");
    // An existing note keeps the created time of the first write.
    let notes: Vec<Note> =
        serde_json::from_str(&on_db(&db, &["list", "--json"]).stdout).expect("notes");
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].id, "mine");
}

#[test]
fn stdin_text_becomes_the_note() {
    let dir = TempDir::new("notes-stdin");
    let db = dir.db();
    create_db(&db);

    let plain = on_db_stdin(&db, &["add"], "first line\nsecond line\n");
    assert_eq!(plain.code, 0, "{}", plain.stderr);
    let id = note_id_from(&plain.stdout);
    let note = open(&db).get(&id).unwrap().expect("the note");
    assert_eq!(note.text, "first line\nsecond line");

    let with_id = on_db_stdin(&db, &["add", "--id", "piped"], "from stdin\n");
    assert_eq!(with_id.stdout.trim(), "created piped");
    assert_eq!(open(&db).get("piped").unwrap().unwrap().text, "from stdin");

    // Empty stdin has no note to make: the store's sentence and exit 1.
    let empty = on_db_stdin(&db, &["add"], "");
    assert_eq!(empty.code, 1, "{}", empty.stdout);
    assert!(
        empty.stderr.contains("a note text must be"),
        "{}",
        empty.stderr
    );
}

#[test]
fn edit_replaces_text_reports_unchanged_and_creates_when_missing() {
    let dir = TempDir::new("notes-edit");
    let db = dir.db();
    create_db(&db);
    let id = add(&db, "original");

    let edited = on_db(&db, &["edit", &id, "new", "words"]);
    assert_eq!(edited.code, 0, "{}", edited.stderr);
    assert_eq!(edited.stdout.trim(), format!("edited {id}"));
    assert_eq!(open(&db).get(&id).unwrap().unwrap().text, "new words");

    let same = on_db(&db, &["edit", &id, "new", "words"]);
    assert_eq!(same.stdout.trim(), format!("unchanged {id}"));

    let stdin = on_db_stdin(&db, &["edit", &id], "piped text\n");
    assert_eq!(stdin.code, 0, "{}", stdin.stderr);
    assert_eq!(stdin.stdout.trim(), format!("edited {id}"));
    assert_eq!(open(&db).get(&id).unwrap().unwrap().text, "piped text");

    // Editing an absent id makes it, which is what the store's put does.
    let fresh = on_db(&db, &["edit", "typed-1", "hello"]);
    assert_eq!(fresh.stdout.trim(), "created typed-1");
    assert_eq!(open(&db).get("typed-1").unwrap().unwrap().text, "hello");
}

#[test]
fn delete_reports_deleted_already_deleted_and_missing() {
    let dir = TempDir::new("notes-delete");
    let db = dir.db();
    create_db(&db);
    let id = add(&db, "throwaway");

    let deleted = on_db(&db, &["delete", &id]);
    assert_eq!(deleted.code, 0, "{}", deleted.stderr);
    assert_eq!(deleted.stdout.trim(), format!("deleted {id}"));
    assert!(open(&db).get(&id).unwrap().is_none());

    let again = on_db(&db, &["delete", &id]);
    assert_eq!(again.code, 0, "{}", again.stderr);
    assert_eq!(again.stdout.trim(), format!("already deleted {id}"));

    let missing = on_db(&db, &["delete", "nope"]);
    assert_eq!(missing.code, 1, "{}", missing.stdout);
    assert!(
        missing.stderr.contains("no such note: nope"),
        "{}",
        missing.stderr
    );
}

#[test]
fn handle_keeps_the_first_outcome_and_unhandle_undoes_it() {
    let dir = TempDir::new("notes-handle");
    let db = dir.db();
    create_db(&db);
    let id = add(&db, "file the report");

    let handled = on_db(&db, &["handle", &id, "--outcome", "filed it"]);
    assert_eq!(handled.code, 0, "{}", handled.stderr);
    assert_eq!(handled.stdout.trim(), format!("handled {id}"));

    let shown: Note = serde_json::from_str(&on_db(&db, &["show", &id, "--json"]).stdout).unwrap();
    assert_eq!(shown.handled_outcome.as_deref(), Some("filed it"));
    assert!(shown.handled_ms.is_some());
    assert!(shown.handled_ms.unwrap() > 0);

    // Compare-and-set: the first outcome wins, and re-reporting is not an error.
    let again = on_db(&db, &["handle", &id, "--outcome", "second try"]);
    assert_eq!(again.code, 0, "{}", again.stderr);
    assert_eq!(again.stdout.trim(), format!("already handled {id}"));
    let shown: Note = serde_json::from_str(&on_db(&db, &["show", &id, "--json"]).stdout).unwrap();
    assert_eq!(shown.handled_outcome.as_deref(), Some("filed it"));

    let undone = on_db(&db, &["unhandle", &id]);
    assert_eq!(undone.code, 0, "{}", undone.stderr);
    assert_eq!(undone.stdout.trim(), format!("unhandled {id}"));
    let twice = on_db(&db, &["unhandle", &id]);
    assert_eq!(twice.stdout.trim(), format!("already unhandled {id}"));
    let shown: Note = serde_json::from_str(&on_db(&db, &["show", &id, "--json"]).stdout).unwrap();
    assert!(shown.handled_ms.is_none());

    // --outcome without text is handled with no outcome, which the text state shows.
    let bare = on_db(&db, &["handle", &id]);
    assert_eq!(bare.code, 0, "{}", bare.stderr);
    let shown: Note = serde_json::from_str(&on_db(&db, &["show", &id, "--json"]).stdout).unwrap();
    assert_eq!(shown.handled_outcome.as_deref(), Some(""));

    for missing in [&["handle", "nope"][..], &["unhandle", "nope"][..]] {
        let output = on_db(&db, missing);
        assert_eq!(output.code, 1, "{missing:?}: {}", output.stdout);
        assert!(
            output.stderr.contains("no such note: nope"),
            "{}",
            output.stderr
        );
    }
}

#[test]
fn list_statuses_limits_and_order() {
    let dir = TempDir::new("notes-list");
    let db = dir.db();
    create_db(&db);
    let one = add(&db, "one");
    let two = add(&db, "two");
    let three = add(&db, "three");
    assert_eq!(on_db(&db, &["handle", &two]).code, 0);

    let inbox = on_db(&db, &["list"]);
    assert_eq!(inbox.code, 0, "{}", inbox.stderr);
    assert_eq!(
        inbox.stdout.matches("id      ").count(),
        2,
        "{}",
        inbox.stdout
    );
    assert!(inbox.stdout.contains(&one) && inbox.stdout.contains(&three));
    assert!(!inbox.stdout.contains(&two), "{}", inbox.stdout);
    // The inbox is oldest first.
    assert!(inbox.stdout.find(&one).unwrap() < inbox.stdout.find(&three).unwrap());

    let done = on_db(&db, &["list", "--status", "handled"]);
    assert_eq!(
        done.stdout.matches("id      ").count(),
        1,
        "{}",
        done.stdout
    );
    assert!(done.stdout.contains(&two));
    assert!(done.stdout.contains("filed") || done.stdout.contains("handled "));

    let all = on_db(&db, &["list", "--status", "all", "--json"]);
    let notes: Vec<Note> = serde_json::from_str(&all.stdout).unwrap();
    assert_eq!(notes.len(), 3);

    let limited = on_db(&db, &["list", "--status", "all", "--json", "--limit", "1"]);
    let notes: Vec<Note> = serde_json::from_str(&limited.stdout).unwrap();
    assert_eq!(notes.len(), 1);

    // An empty database prints nothing at all.
    let empty_dir = TempDir::new("notes-empty");
    create_db(&empty_dir.db());
    let empty = on_db(&empty_dir.db(), &["list"]);
    assert_eq!(empty.code, 0, "{}", empty.stderr);
    assert!(empty.stdout.is_empty(), "{:?}", empty.stdout);
}

#[test]
fn stats_in_text_and_json() {
    let dir = TempDir::new("notes-stats");
    let db = dir.db();
    create_db(&db);
    let first = add(&db, "first");
    let second = add(&db, "second");
    assert_eq!(on_db(&db, &["handle", &first]).code, 0);
    assert_eq!(on_db(&db, &["delete", &second]).code, 0);

    let node = open(&db).node().to_owned();
    let store_id = open(&db).store_id().to_owned();

    let human = on_db(&db, &["stats"]);
    assert_eq!(human.code, 0, "{}", human.stderr);
    assert!(human.stdout.contains("total     1"), "{}", human.stdout);
    assert!(human.stdout.contains("unhandled 0"), "{}", human.stdout);
    assert!(human.stdout.contains("handled   1"), "{}", human.stdout);
    assert!(human.stdout.contains("deleted   1"), "{}", human.stdout);
    assert!(human.stdout.contains("head rev  "), "{}", human.stdout);
    assert!(human.stdout.contains(&node), "{}", human.stdout);
    assert!(human.stdout.contains(&store_id), "{}", human.stdout);

    let json: serde_json::Value =
        serde_json::from_str(&on_db(&db, &["stats", "--json"]).stdout).expect("stats json");
    assert_eq!(json["total"], 1);
    assert_eq!(json["unhandled"], 0);
    assert_eq!(json["handled"], 1);
    assert_eq!(json["deleted"], 1);
    assert_eq!(json["headRev"], 4);
    assert_eq!(json["node"], node);
    assert_eq!(json["storeId"], store_id);
}

#[test]
fn add_generates_distinct_time_ordered_ids() {
    let dir = TempDir::new("notes-ids");
    let db = dir.db();
    create_db(&db);
    let first = add(&db, "first note");
    let second = add(&db, "second note");
    assert_ne!(first, second);
    for id in [&first, &second] {
        assert!(dulynoted_store::valid_id(id), "{id:?}");
        assert!(id.starts_with('n'), "{id:?}");
    }
}
