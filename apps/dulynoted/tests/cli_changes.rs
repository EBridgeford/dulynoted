#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `changes`: the local change feed with its cursor, tombstones included.

mod cli_support;

use cli_support::{TempDir, add, create_db, on_db, open};
use dulynoted_store::Note;

fn cursor_of(store: &dulynoted_store::Store) -> String {
    dulynoted::cursor_format(store.store_id(), store.head_rev().unwrap())
}

#[test]
fn changes_prints_rows_and_the_new_cursor() {
    let dir = TempDir::new("changes");
    let db = dir.db();
    create_db(&db);
    let first = add(&db, "one");
    let second = add(&db, "two");
    assert_eq!(on_db(&db, &["delete", &first]).code, 0);

    let text = on_db(&db, &["changes"]);
    assert_eq!(text.code, 0, "{}", text.stderr);
    assert!(text.stdout.contains(&first), "{}", text.stdout);
    assert!(text.stdout.contains(&second), "{}", text.stdout);
    assert!(text.stdout.contains("deleted"), "{}", text.stdout);
    assert!(text.stdout.contains("rev 2 "), "{}", text.stdout);
    assert!(text.stdout.contains("rev 3 "), "{}", text.stdout);
    let expected = cursor_of(&open(&db));
    assert!(
        text.stdout.ends_with(&format!("cursor {expected}\n")),
        "{}",
        text.stdout
    );

    // One row per note, carrying the rev it last changed at: the first note's add was
    // superseded by its delete, so it appears once, as a tombstone at rev 3.
    let document: serde_json::Value =
        serde_json::from_str(&on_db(&db, &["changes", "--json"]).stdout).expect("changes json");
    assert_eq!(document["cursor"], expected);
    let changes = document["changes"].as_array().expect("a changes array");
    assert_eq!(changes.len(), 2, "{document}");
    let revs: Vec<i64> = changes
        .iter()
        .map(|change| change["rev"].as_i64().expect("a rev"))
        .collect();
    assert_eq!(revs, vec![2, 3]);
    // Every note is the exact store shape, tombstones included.
    for change in changes {
        let note: Note = serde_json::from_value(change["note"].clone()).expect("a note");
        assert!(dulynoted_store::valid_id(&note.id));
    }
    let tombstone = changes
        .iter()
        .find(|change| change["note"]["deleted"] == true)
        .expect("the tombstone");
    let note: Note = serde_json::from_value(tombstone["note"].clone()).unwrap();
    assert_eq!(note.id, first);
    assert_eq!(note.text, "");
}

#[test]
fn changes_after_a_cursor_returns_only_later_rows() {
    let dir = TempDir::new("changes-after");
    let db = dir.db();
    create_db(&db);
    add(&db, "one");
    let second = add(&db, "two");

    let page: serde_json::Value =
        serde_json::from_str(&on_db(&db, &["changes", "--limit", "1", "--json"]).stdout).unwrap();
    let changes = page["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 1);
    let cursor = page["cursor"].as_str().unwrap().to_owned();
    assert!(cursor.ends_with("-1"), "{cursor}");

    let rest: serde_json::Value =
        serde_json::from_str(&on_db(&db, &["changes", "--after", &cursor, "--json"]).stdout)
            .unwrap();
    assert_eq!(rest["changes"].as_array().unwrap().len(), 1);
    assert_eq!(rest["changes"][0]["note"]["id"], second);
    assert_eq!(rest["cursor"], cursor_of(&open(&db)));

    // A fresh database has nothing to report and its cursor is store id zero.
    let empty_dir = TempDir::new("changes-empty");
    let empty_db = empty_dir.db();
    create_db(&empty_db);
    let empty: serde_json::Value =
        serde_json::from_str(&on_db(&empty_db, &["changes", "--json"]).stdout).unwrap();
    assert_eq!(empty["changes"].as_array().unwrap().len(), 0);
    let store = open(&empty_db);
    assert_eq!(empty["cursor"], format!("{}-0", store.store_id()));
    assert_eq!(
        on_db(&empty_db, &["changes"]).stdout,
        format!("cursor {}-0\n", store.store_id())
    );
}

#[test]
fn a_cursor_that_does_not_belong_here_says_to_start_again() {
    let dir = TempDir::new("changes-bad");
    let db = dir.db();
    create_db(&db);
    add(&db, "one");
    let store = open(&db);
    let store_id = store.store_id().to_owned();
    let head = store.head_rev().unwrap();
    let other = if store_id == "0000000000000000" {
        "1111111111111111"
    } else {
        "0000000000000000"
    };

    // A cursor of another store or ahead of this one says plainly how to recover.
    for (cursor, needle) in [
        (format!("{other}-0"), "another database"),
        (format!("{store_id}-{}", head + 1), "ahead of this database"),
    ] {
        let output = on_db(&db, &["changes", "--after", &cursor]);
        assert_eq!(output.code, 1, "{cursor}: {}", output.stdout);
        assert!(output.stdout.is_empty(), "{cursor}: {}", output.stdout);
        assert!(
            output.stderr.contains(needle),
            "{cursor}: {}",
            output.stderr
        );
        assert!(
            output.stderr.contains("start again without a cursor"),
            "{cursor}: {}",
            output.stderr
        );
    }

    let nonsense = on_db(&db, &["changes", "--after", "nonsense"]);
    assert_eq!(nonsense.code, 1, "{}", nonsense.stdout);
    assert!(
        nonsense.stderr.contains("that is not a cursor"),
        "{}",
        nonsense.stderr
    );
    for cursor in [format!("{store_id}-x"), "1234".to_owned()] {
        let output = on_db(&db, &["changes", "--after", &cursor]);
        assert_eq!(output.code, 1, "{cursor}: {}", output.stdout);
        assert!(
            output.stderr.contains("that is not a cursor"),
            "{cursor}: {}",
            output.stderr
        );
    }
}
