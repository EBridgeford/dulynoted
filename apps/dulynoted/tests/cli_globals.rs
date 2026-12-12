#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The global flags, help and version, the usage errors, and where the database comes from.

mod cli_support;

use cli_support::{TempDir, cli, cli_env, on_db, open, with_db};
use dulynoted_store::Note;

fn run(args: &[&str]) -> cli_support::Output {
    let borrowed: Vec<&str> = args.to_vec();
    cli(&borrowed)
}

#[test]
fn version_names_the_version_and_the_revision() {
    let expected = format!("{}\n", dulynoted::cli::version_line());
    for args in [
        vec!["--version"],
        vec!["--db", "/tmp/nothing.db", "--version"],
    ] {
        let output = run(&args);
        assert_eq!(output.code, 0, "{args:?}: {}", output.stderr);
        assert_eq!(output.stdout, expected);
        assert!(output.stderr.is_empty(), "{}", output.stderr);
        assert!(
            output
                .stdout
                .starts_with(&format!("dulynoted {} rev=", env!("CARGO_PKG_VERSION"))),
            "{}",
            output.stdout
        );
    }
}

#[test]
fn help_prints_usage_on_stdout_and_exits_zero() {
    for args in [vec!["--help"], vec!["-h"], vec!["help"]] {
        let output = run(&args);
        assert_eq!(output.code, 0, "{args:?}: {}", output.stderr);
        assert_eq!(output.stdout, dulynoted::cli::USAGE, "{args:?}");
        assert!(output.stderr.is_empty(), "{}", output.stderr);
    }
}

#[test]
fn usage_errors_print_the_sentence_and_usage_and_exit_two() {
    let cases: &[&[&str]] = &[
        &[],
        &["--db"],
        &["--node"],
        &["--wat"],
        &["nope"],
        &["list", "--status", "bogus"],
        &["list", "--limit", "abc"],
        &["list", "--limit", "0"],
        &["list", "--wat"],
        &["list", "--json", "--json"],
        &["--db", "a", "--db", "b", "list"],
        &["show"],
        &["show", "one", "two"],
        &["add", "--id"],
        &["add", "--wat", "x"],
        &["edit"],
        &["delete"],
        &["handle"],
        &["handle", "one", "--outcome"],
        &["unhandle"],
        &["changes", "--after"],
        &["changes", "--wat"],
        &["stats", "--wat"],
        &["pair"],
        &["pair", "phone", "--ttl-minutes", "0"],
        &["pair", "phone", "--url", "ftp://example.com"],
        &["device"],
        &["device", "list", "--wat"],
        &["device", "revoke"],
        &["device", "bogus"],
        &["serve", "--bind"],
        &["serve", "--wat"],
        &["mcp", "--tools", "bogus"],
        &["mcp", "--tools"],
        &["--help", "list"],
    ];
    for args in cases {
        let output = run(args);
        assert_eq!(
            output.code, 2,
            "{args:?}: {} {}",
            output.stdout, output.stderr
        );
        assert!(output.stdout.is_empty(), "{args:?}: {}", output.stdout);
        assert!(
            output.stderr.starts_with("dulynoted: "),
            "{args:?}: {}",
            output.stderr
        );
        assert!(
            output.stderr.contains("USAGE:"),
            "{args:?}: {}",
            output.stderr
        );
        assert!(
            output.stderr.contains("dulynoted [--db PATH]"),
            "{args:?}: {}",
            output.stderr
        );
    }

    // The sentence names the thing that is wrong.
    assert!(
        run(&["frobnicate"])
            .stderr
            .contains("unknown command \"frobnicate\"")
    );
    assert!(run(&["--wat"]).stderr.contains("unknown option \"--wat\""));
    assert!(
        run(&["list", "--status", "bogus"])
            .stderr
            .contains("unknown status")
    );
}

#[test]
fn the_environment_names_the_database_and_the_flag_wins_over_it() {
    let dir = TempDir::new("globals-db");
    let env_db = dir.join("env.db");
    let flag_db = dir.join("flag.db");
    let env_db_text = env_db.to_str().unwrap();
    let flag_db_text = flag_db.to_str().unwrap();

    let added = cli_env(&["add", "from env"], &[("DULYNOTED_DB", env_db_text)]);
    assert_eq!(added.code, 0, "{}", added.stderr);
    assert!(env_db.exists(), "the environment database is created");

    let listed = cli_env(&["list", "--json"], &[("DULYNOTED_DB", env_db_text)]);
    let notes: Vec<Note> = serde_json::from_str(&listed.stdout).unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].text, "from env");

    // --db wins over the environment: the write lands in the flag's file only.
    let flagged = cli_env(
        &["--db", flag_db_text, "add", "from flag"],
        &[("DULYNOTED_DB", env_db_text)],
    );
    assert_eq!(flagged.code, 0, "{}", flagged.stderr);
    let flag_notes: Vec<Note> =
        serde_json::from_str(&cli_env(&["--db", flag_db_text, "list", "--json"], &[]).stdout)
            .unwrap();
    assert_eq!(flag_notes.len(), 1);
    assert_eq!(flag_notes[0].text, "from flag");
    let env_notes: Vec<Note> = serde_json::from_str(
        &cli_env(&["list", "--json"], &[("DULYNOTED_DB", env_db_text)]).stdout,
    )
    .unwrap();
    assert_eq!(env_notes.len(), 1);
    assert_eq!(env_notes[0].text, "from env");
}

#[test]
fn without_a_database_flag_the_xdg_data_directory_is_used() {
    let dir = TempDir::new("globals-xdg");
    let data = dir.join("data");
    let data_text = data.to_str().unwrap();
    let added = cli_env(&["add", "xdg note"], &[("XDG_DATA_HOME", data_text)]);
    assert_eq!(added.code, 0, "{}", added.stderr);
    let db = data.join("dulynoted").join("notes.db");
    assert!(db.exists(), "{}", db.display());
    let notes: Vec<Note> =
        serde_json::from_str(&cli_env(&["list", "--json"], &[("XDG_DATA_HOME", data_text)]).stdout)
            .unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].text, "xdg note");
}

#[test]
fn node_option_is_checked_against_the_database() {
    let dir = TempDir::new("globals-node");
    let db = dir.db();

    let full = with_db(&db, &["--node", "amd", "add", "hello"]);
    let borrowed: Vec<&str> = full.iter().map(String::as_str).collect();
    let created = cli(&borrowed);
    assert_eq!(created.code, 0, "{}", created.stderr);
    assert_eq!(open(&db).node(), "amd");

    let same = on_db(&db, &["--node", "amd", "list"]);
    assert_eq!(same.code, 0, "{}", same.stderr);
    let other = on_db(&db, &["--node", "elsewhere", "list"]);
    assert_eq!(other.code, 1, "{}", other.stdout);
    assert!(
        other.stderr.contains("database belongs to node"),
        "{}",
        other.stderr
    );
}

#[test]
fn a_runtime_error_is_one_line_and_leaves_stdout_empty() {
    let _dir = TempDir::new("globals-runtime");
    // An unusable database path is a runtime error, not a usage error.
    let output = cli(&["--db", "/dev/null/notes.db", "list"]);
    assert_eq!(output.code, 1, "{}", output.stdout);
    assert!(output.stdout.is_empty(), "{}", output.stdout);
    assert_eq!(output.stderr.lines().count(), 1, "{}", output.stderr);
    assert!(
        output.stderr.starts_with("dulynoted: "),
        "{}",
        output.stderr
    );
}

#[test]
fn read_and_modify_commands_never_create_a_database() {
    let dir = TempDir::new("globals-missing");
    let db = dir.db();
    let path = db.to_str().unwrap().to_owned();
    let cases: &[&[&str]] = &[
        &["list"],
        &["list", "--json"],
        &["show", "n1"],
        &["edit", "n1", "text"],
        &["delete", "n1"],
        &["handle", "n1"],
        &["unhandle", "n1"],
        &["changes"],
        &["changes", "--json"],
        &["stats"],
        &["stats", "--json"],
        &["device", "list"],
        &["device", "revoke", "phone"],
    ];
    for args in cases {
        let output = on_db(&db, args);
        assert_eq!(output.code, 1, "{args:?}: {}", output.stdout);
        assert!(output.stdout.is_empty(), "{args:?}: {}", output.stdout);
        assert_eq!(
            output.stderr.lines().count(),
            1,
            "{args:?}: {}",
            output.stderr
        );
        assert!(
            output.stderr.contains(&path),
            "{args:?} does not name the path: {}",
            output.stderr
        );
        assert!(
            output.stderr.contains("does not exist"),
            "{args:?}: {}",
            output.stderr
        );
        assert!(
            output.stderr.contains("nothing was created"),
            "{args:?}: {}",
            output.stderr
        );
        assert!(!db.exists(), "{args:?} created {}", db.display());
    }

    // Writing is what creates it, and then the read commands work.
    let added = on_db(&db, &["add", "first note"]);
    assert_eq!(added.code, 0, "{}", added.stderr);
    assert!(db.exists(), "add creates the database");
    let listed = on_db(&db, &["list", "--json"]);
    assert_eq!(listed.code, 0, "{}", listed.stderr);
}
