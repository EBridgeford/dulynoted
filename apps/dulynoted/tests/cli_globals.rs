#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The global flags, help and version, the usage errors, and where the database comes from.

mod cli_support;

use cli_support::{
    TempDir, cli, cli_env, cli_in, cli_in_env, create_db, on_db, open, serve_lock, with_db,
};

fn run(args: &[&str]) -> cli_support::Output {
    let borrowed: Vec<&str> = args.to_vec();
    cli(&borrowed)
}

#[test]
fn version_names_the_version_the_revision_and_the_database_default() {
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
        // A person must be able to see which database this binary opens without --db.
        let suffix = match dulynoted_store::built_in_default() {
            Some(path) => format!(" db={path}\n"),
            None => " db=per-user\n".to_owned(),
        };
        assert!(output.stdout.ends_with(&suffix), "{}", output.stdout);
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

/// The incident this batch exists for: a shell with `DULYNOTED_DB` set, and a service on
/// another file. The variable selects nothing, so a write cannot land in a second store.
#[test]
fn the_environment_cannot_choose_the_database() {
    let dir = TempDir::new("globals-env");
    let db = dir.db();
    let env_db = dir.join("env.db");
    let home = dir.join("home");
    create_db(&db);
    let db_text = db.to_str().unwrap();
    let env_db_text = env_db.to_str().unwrap();
    let home_text = home.to_str().unwrap();

    let added = cli_env(
        &["--db", db_text, "add", "from flag"],
        &[
            ("DULYNOTED_DB", env_db_text),
            ("XDG_DATA_HOME", env_db_text),
            ("HOME", home_text),
        ],
    );
    assert_eq!(added.code, 0, "{}", added.stderr);
    assert!(db.exists());
    assert!(!env_db.exists(), "the environment path is never created");
    assert!(!home.exists(), "HOME is not consulted beside --db");

    // A store at the path the variable names, with a note in it: the shell must not read it.
    create_db(&env_db);
    let env_note = on_db(&env_db, &["add", "from env"]);
    assert_eq!(env_note.code, 0, "{}", env_note.stderr);

    // Without --db the variable is still ignored: with HOME and XDG_DATA_HOME naming empty
    // directories there is no store, and the command refuses instead of guessing one. The
    // note in the environment's store never appears on stdout.
    for args in [&["add", "no db"][..], &["pair", "phone"][..], &["list"][..]] {
        let refused = cli_env(
            args,
            &[
                ("DULYNOTED_DB", env_db_text),
                ("XDG_DATA_HOME", dir.join("empty").to_str().unwrap()),
                ("HOME", home_text),
            ],
        );
        assert_eq!(refused.code, 1, "{args:?}: {}", refused.stderr);
        assert!(refused.stdout.is_empty(), "{args:?}: {}", refused.stdout);
        assert!(
            refused.stderr.contains("does not exist"),
            "{args:?}: {}",
            refused.stderr
        );
        assert!(
            refused.stderr.contains(&format!(
                "{} (the per-user default)",
                dir.join("empty")
                    .join("dulynoted")
                    .join("notes.db")
                    .display()
            )),
            "{args:?}: {}",
            refused.stderr
        );
        assert!(
            !refused.stderr.contains(env_db_text),
            "{args:?} used the DULYNOTED_DB path: {}",
            refused.stderr
        );
    }
    // Only the two stores this test made exist.
    for entry in dir.entries() {
        let name = entry.display().to_string();
        assert!(
            name == "notes.db"
                || name == "env.db"
                || name.starts_with("notes.db-")
                || name.starts_with("env.db-"),
            "unexpected entry {name:?}"
        );
    }
}

#[test]
fn without_a_database_flag_the_per_user_default_is_used() {
    let dir = TempDir::new("globals-xdg");
    let data = dir.join("data");
    let data_text = data.to_str().unwrap();
    let db = data.join("dulynoted").join("notes.db");

    // Nothing creates a database for the person: the per-user default is opened, not made.
    let missing = cli_env(&["add", "xdg note"], &[("XDG_DATA_HOME", data_text)]);
    assert_eq!(missing.code, 1, "{}", missing.stdout);
    assert!(
        missing
            .stderr
            .contains(&format!("{} (the per-user default)", db.display())),
        "{}",
        missing.stderr
    );
    assert!(!db.exists(), "add created {}", db.display());
    assert!(!data.exists(), "the directory is not even made");

    // `init` is what creates it, at the same resolved path.
    let created = cli_env(&["init"], &[("XDG_DATA_HOME", data_text)]);
    assert_eq!(created.code, 0, "{}", created.stderr);
    assert_eq!(created.stdout.trim(), format!("created {}", db.display()));
    assert!(db.exists());

    let added = cli_env(&["add", "xdg note"], &[("XDG_DATA_HOME", data_text)]);
    assert_eq!(added.code, 0, "{}", added.stderr);
    let notes: Vec<dulynoted_store::Note> =
        serde_json::from_str(&cli_env(&["list", "--json"], &[("XDG_DATA_HOME", data_text)]).stdout)
            .unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].text, "xdg note");

    // HOME is the second half of the per-user default.
    let home = dir.join("home");
    let home_db = home.join(".local/share/dulynoted/notes.db");
    let created = cli_env(&["init"], &[("HOME", home.to_str().unwrap())]);
    assert_eq!(created.code, 0, "{}", created.stderr);
    assert!(home_db.exists(), "{}", home_db.display());
}

#[test]
fn node_option_is_checked_against_the_database() {
    let dir = TempDir::new("globals-node");
    let db = dir.db();

    let full = with_db(&db, &["--node", "amd", "init"]);
    let borrowed: Vec<&str> = full.iter().map(String::as_str).collect();
    let created = cli(&borrowed);
    assert_eq!(created.code, 0, "{}", created.stderr);
    assert_eq!(open(&db).node(), "amd");
    assert_eq!(on_db(&db, &["add", "hello"]).code, 0);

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

    // Writing does not create it either: only `init` and `serve` do.
    let refused = on_db(&db, &["add", "first note"]);
    assert_eq!(refused.code, 1, "{}", refused.stdout);
    assert!(
        refused.stderr.contains(&format!("{} (--db)", db.display())),
        "{}",
        refused.stderr
    );
    assert!(
        refused.stderr.contains("run: dulynoted init"),
        "{}",
        refused.stderr
    );
    assert!(!db.exists(), "add created {}", db.display());

    create_db(&db);
    assert!(db.exists(), "init creates the database");
    let added = on_db(&db, &["add", "first note"]);
    assert_eq!(added.code, 0, "{}", added.stderr);
    let listed = on_db(&db, &["list", "--json"]);
    assert_eq!(listed.code, 0, "{}", listed.stderr);
}

#[test]
fn init_creates_an_empty_database_and_refuses_a_second_time() {
    let dir = TempDir::new("globals-init");
    let db = dir.db();

    let first = on_db(&db, &["init"]);
    assert_eq!(first.code, 0, "{}", first.stderr);
    assert_eq!(first.stdout.trim(), format!("created {}", db.display()));
    assert!(db.exists());
    // An empty store: no notes, and a listing works.
    assert!(
        open(&db)
            .list(dulynoted_store::Status::All, 10)
            .unwrap()
            .is_empty()
    );
    assert_eq!(on_db(&db, &["list"]).code, 0);

    let second = on_db(&db, &["init"]);
    assert_eq!(second.code, 1, "{}", second.stdout);
    assert!(second.stdout.is_empty(), "{}", second.stdout);
    assert_eq!(
        second.stderr.trim(),
        format!("dulynoted: {}: a database already exists", db.display())
    );
    // The store it refused to overwrite is untouched.
    assert_eq!(on_db(&db, &["list"]).code, 0);

    // `init --node` names the machine; the name is checked against the store later.
    let other = dir.join("other.db");
    let named = on_db(&other, &["--node", "laptop", "init"]);
    assert_eq!(named.code, 0, "{}", named.stderr);
    assert_eq!(open(&other).node(), "laptop");
}

#[test]
fn without_a_database_or_a_home_nothing_is_created_anywhere() {
    let dir = TempDir::new("globals-noenv");
    for args in [
        &["add", "x"][..],
        &["pair", "phone"][..],
        &["list"][..],
        &["stats"][..],
        &["init"][..],
        &["serve"][..],
    ] {
        let output = cli_in(dir.path(), args);
        assert_eq!(output.code, 1, "{args:?}: {}", output.stderr);
        assert!(output.stdout.is_empty(), "{args:?}: {}", output.stdout);
        assert_eq!(
            output.stderr.lines().count(),
            1,
            "{args:?}: {}",
            output.stderr
        );
        assert!(
            output.stderr.contains("no database: pass --db PATH"),
            "{args:?}: {}",
            output.stderr
        );
    }
    // Not the working directory, not the home directory: nothing at all.
    assert_eq!(dir.entries(), Vec::<std::path::PathBuf>::new());

    // The same with an empty HOME and a cleared environment: the per-user default is named
    // in the refusal and neither the empty home nor the working directory gains a file.
    let home = dir.join("home");
    std::fs::create_dir(&home).expect("create the empty home");
    let home_text = home.to_str().unwrap();
    for args in [&["add", "x"][..], &["pair", "phone"][..], &["list"][..]] {
        let output = cli_in_env(dir.path(), args, &[("HOME", home_text)]);
        assert_eq!(output.code, 1, "{args:?}: {}", output.stderr);
        assert!(
            output.stderr.contains(&format!(
                "{} (the per-user default)",
                home.join(".local/share/dulynoted/notes.db").display()
            )),
            "{args:?}: {}",
            output.stderr
        );
    }
    assert!(
        std::fs::read_dir(&home)
            .expect("read the home")
            .next()
            .is_none(),
        "the empty home stayed empty"
    );
    // `entries` lists files: the empty home contributes none.
    assert_eq!(dir.entries(), Vec::<std::path::PathBuf>::new());
}

#[test]
fn stats_names_the_database_its_source_and_whether_it_is_served() {
    let dir = TempDir::new("globals-stats");
    let db = dir.db();
    create_db(&db);
    let db_text = db.to_str().unwrap();

    let text = on_db(&db, &["stats"]);
    assert_eq!(text.code, 0, "{}", text.stderr);
    assert!(
        text.stdout.contains(&format!("database {db_text}\n")),
        "{}",
        text.stdout
    );
    assert!(text.stdout.contains("source --db\n"), "{}", text.stdout);
    assert!(text.stdout.contains("served no\n"), "{}", text.stdout);

    let json: serde_json::Value =
        serde_json::from_str(&on_db(&db, &["stats", "--json"]).stdout).unwrap();
    assert_eq!(json["db"], db_text);
    assert_eq!(json["dbSource"], "flag");
    assert_eq!(json["served"], false);

    // A held lock is a served store, and stats sees it without keeping it.
    let lock = serve_lock(&db);
    let served_json: serde_json::Value =
        serde_json::from_str(&on_db(&db, &["stats", "--json"]).stdout).unwrap();
    assert_eq!(served_json["served"], true);
    let served_text = on_db(&db, &["stats"]).stdout;
    assert!(served_text.contains("served yes\n"), "{served_text}");
    drop(lock);
    assert!(
        on_db(&db, &["stats"]).stdout.contains("served no\n"),
        "the probe released the lock"
    );

    // The per-user default says so too.
    let data = dir.join("data");
    let default_db = data.join("dulynoted").join("notes.db");
    assert_eq!(
        cli_env(&["init"], &[("XDG_DATA_HOME", data.to_str().unwrap())]).code,
        0
    );
    let default_json: serde_json::Value = serde_json::from_str(
        &cli_env(
            &["stats", "--json"],
            &[("XDG_DATA_HOME", data.to_str().unwrap())],
        )
        .stdout,
    )
    .unwrap();
    assert_eq!(default_json["db"], default_db.to_str().unwrap());
    assert_eq!(default_json["dbSource"], "user-default");
    assert_eq!(default_json["served"], false);
}
