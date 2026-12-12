//! Shared fixtures for the CLI tests: run the built binary against a temp database, and read
//! that database back with the store to prove what the command did.
#![allow(dead_code)] // each test binary uses a different slice of these helpers
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

/// The binary under test, built by cargo for this test target.
const BIN: &str = env!("CARGO_BIN_EXE_dulynoted");

/// Environment that would change what the binary does; every run starts without it.
const SCRUBBED: &[&str] = &["DULYNOTED_DB", "DULYNOTED_URL", "XDG_DATA_HOME", "HOME"];

pub struct Output {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Run `dulynoted` with no extra environment and a closed stdin.
pub fn cli(args: &[&str]) -> Output {
    run(args, &[], "")
}

/// Run `dulynoted` with the given environment set.
pub fn cli_env(args: &[&str], env: &[(&str, &str)]) -> Output {
    run(args, env, "")
}

/// Run `dulynoted` with `stdin` written to it before it is closed.
pub fn cli_stdin(args: &[&str], stdin: &str) -> Output {
    run(args, &[], stdin)
}

/// `--db DB` followed by `args`.
pub fn with_db(db: &Path, args: &[&str]) -> Vec<String> {
    let mut full: Vec<String> = vec![
        "--db".to_owned(),
        db.to_str().expect("a utf-8 temp path").to_owned(),
    ];
    full.extend(args.iter().map(|arg| (*arg).to_owned()));
    full
}

/// Run a command against `db` through `--db`.
pub fn on_db(db: &Path, args: &[&str]) -> Output {
    let full = with_db(db, args);
    let borrowed: Vec<&str> = full.iter().map(String::as_str).collect();
    cli(&borrowed)
}

/// Run a command against `db` with `stdin` written to it.
pub fn on_db_stdin(db: &Path, args: &[&str], stdin: &str) -> Output {
    let full = with_db(db, args);
    let borrowed: Vec<&str> = full.iter().map(String::as_str).collect();
    cli_stdin(&borrowed, stdin)
}

/// Run a command against `db` with environment overrides.
pub fn on_db_env(db: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let full = with_db(db, args);
    let borrowed: Vec<&str> = full.iter().map(String::as_str).collect();
    cli_env(&borrowed, env)
}

/// Create an empty database. `--db` is created by `add`, `pair` and `serve`; `pair` leaves no
/// note behind, so the store is empty at rev zero.
pub fn create_db(db: &Path) {
    let output = on_db(db, &["pair", "seed"]);
    assert_eq!(
        output.code,
        0,
        "creating {}: {}",
        db.display(),
        output.stderr
    );
}

/// Add one note and return its id, as `add` does.
pub fn add(db: &Path, text: &str) -> String {
    let output = on_db(db, &["add", text]);
    assert_eq!(output.code, 0, "add failed: {}", output.stderr);
    id_from(&output.stdout)
}

/// The id on an `add`/`edit` line: `created <id>`.
pub fn id_from(stdout: &str) -> String {
    let line = stdout.lines().next().expect("one line of output");
    line.split_whitespace()
        .last()
        .expect("an id after the verb")
        .to_owned()
}

/// The pairing code on a `pair` output line: `code XXXXX-XXXXX`.
pub fn pair_code(stdout: &str) -> String {
    stdout
        .lines()
        .find_map(|line| line.strip_prefix("code "))
        .expect("a code line")
        .trim()
        .to_owned()
}

/// Open the same database the binary wrote, the way a second process would.
pub fn open(db: &Path) -> dulynoted_store::Store {
    dulynoted_store::Store::open(db, None).expect("open the test database")
}

fn run(args: &[&str], env: &[(&str, &str)], stdin: &str) -> Output {
    let mut command = Command::new(BIN);
    command.args(args);
    for key in SCRUBBED {
        command.env_remove(key);
    }
    for (key, value) in env {
        command.env(key, value);
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn dulynoted");
    if let Some(mut pipe) = child.stdin.take() {
        pipe.write_all(stdin.as_bytes())
            .expect("write the child's stdin");
    }
    let output = child.wait_with_output().expect("wait for dulynoted");
    Output {
        code: output.status.code().expect("an exit code, not a signal"),
        stdout: String::from_utf8(output.stdout).expect("utf-8 stdout"),
        stderr: String::from_utf8(output.stderr).expect("utf-8 stderr"),
    }
}

/// A fresh directory per test, removed on drop.
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn new(label: &str) -> TempDir {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let unique = format!(
            "dulynoted-cli-{}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed),
            label
        );
        let path = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&path).expect("create the temp dir");
        TempDir { path }
    }

    pub fn db(&self) -> PathBuf {
        self.path.join("notes.db")
    }

    pub fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        drop(std::fs::remove_dir_all(&self.path));
    }
}
