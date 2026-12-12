//! The built binary: `id` prints a stable valid endpoint id from `sync.key`, and a
//! real `run` daemon plus a `once` client replicate a note between two databases over
//! loopback UDP.
use std::io::{BufRead, BufReader};
use std::net::UdpSocket;
use std::path::Path;
use std::process::{Child, Command, Stdio};

use dulynoted_store::Store;

use crate::support::{EPOCH, Scratch, create, open};

fn bin() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_dulynoted-sync"));
    // The child must not pick up a database (or a home directory) from the machine running
    // the tests: every test either passes --db or asserts that nothing is created.
    for key in ["DULYNOTED_DB", "DULYNOTED_URL", "XDG_DATA_HOME", "HOME"] {
        command.env_remove(key);
    }
    command
}

fn id_of(db: &Path) -> String {
    let output = bin()
        .arg("id")
        .arg("--db")
        .arg(db)
        .output()
        .expect("run id");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("utf8")
        .trim()
        .to_owned()
}

/// Kill the daemon on drop, including when an assertion fails mid-test.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        self.0.kill().ok();
        let _status = self.0.wait();
    }
}

fn free_udp_port() -> u16 {
    let socket = UdpSocket::bind("127.0.0.1:0").expect("bind a scratch UDP port");
    socket.local_addr().expect("local address").port()
}

/// The key is the daemon's to create; `id` only reads it.
fn create_key(db: &Path) {
    let key = dulynoted_sync::node::load_or_create_key(&dulynoted_sync::node::key_path(db))
        .expect("create the sync key");
    drop(key);
}

#[test]
fn id_prints_the_same_valid_endpoint_id_twice() {
    let scratch = Scratch::new("cli-id");
    let db = scratch.db();
    create_key(&db);
    let first = id_of(&db);
    assert!(
        first.parse::<iroh::EndpointId>().is_ok(),
        "not an endpoint id: {first:?}"
    );
    let second = id_of(&db);
    assert_eq!(first, second, "the key file must survive a restart");
    let key = db.parent().expect("state dir").join("sync.key");
    assert!(key.is_file(), "the key lives beside the database");
}

#[test]
fn version_names_the_build_and_its_database_default() {
    let output = bin().arg("--version").output().expect("run --version");
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).expect("utf8");
    let text = text.trim();
    assert!(text.starts_with("dulynoted-sync "), "{text}");
    assert!(text.contains(" rev="), "{text}");
    let suffix = match dulynoted_store::built_in_default() {
        Some(path) => format!(" db={path}"),
        None => " db=per-user".to_owned(),
    };
    assert!(text.ends_with(&suffix), "{text}");
}

#[test]
fn id_without_a_key_exits_one_and_creates_nothing() {
    let scratch = Scratch::new("id-nokey");
    let db = scratch.db();
    let key = dulynoted_sync::node::key_path(&db);
    let output = bin()
        .arg("id")
        .arg("--db")
        .arg(&db)
        .output()
        .expect("run id");
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr.clone()).expect("utf8");
    assert!(
        stderr.contains(&key.display().to_string()),
        "the sentence names the key path: {stderr}"
    );
    assert!(
        stderr.contains("dulynoted-sync run"),
        "the sentence names what creates it: {stderr}"
    );
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(!key.exists(), "id created {}", key.display());
    assert!(!db.exists(), "id created {}", db.display());
    assert!(
        !db.parent().expect("state dir").exists(),
        "id created the state directory"
    );
}

#[test]
fn id_without_a_database_or_a_home_creates_nothing_anywhere() {
    let scratch = Scratch::new("id-noenv");
    let output = bin()
        .arg("id")
        .current_dir(&scratch.path)
        .output()
        .expect("run id");
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr.clone()).expect("utf8");
    assert!(
        stderr.contains("no database: pass --db PATH"),
        "a cleared environment names no database: {stderr}"
    );
    assert!(output.stdout.is_empty(), "{output:?}");
    let entries: Vec<String> = std::fs::read_dir(&scratch.path)
        .expect("read the scratch dir")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, Vec::<String>::new(), "nothing was created");
}

#[test]
fn run_and_once_refuse_a_missing_database() {
    let scratch = Scratch::new("missing-db");
    let db = scratch.at("gone");
    for command in ["run", "once"] {
        let output = bin()
            .arg(command)
            .arg("--db")
            .arg(&db)
            .arg("--bind")
            .arg("127.0.0.1:0")
            .arg("--discovery")
            .arg("off")
            .output()
            .expect("run the daemon");
        assert_eq!(output.status.code(), Some(1), "{command}");
        let stderr = String::from_utf8(output.stderr).expect("utf8");
        assert_eq!(stderr.lines().count(), 1, "{command}: {stderr}");
        assert!(
            stderr.contains(&db.display().to_string()),
            "{command}: {stderr}"
        );
        assert!(stderr.contains("does not exist"), "{command}: {stderr}");
        assert!(stderr.contains("dulynoted init"), "{command}: {stderr}");
        assert!(!db.exists(), "{command} created {}", db.display());
    }
}

#[test]
fn help_prints_the_usage() {
    let output = bin().arg("--help").output().expect("run --help");
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).expect("utf8");
    assert!(text.contains("--discovery local|off"), "{text}");
}

#[test]
fn run_and_once_replicate_between_two_processes() {
    let scratch = Scratch::new("binary");
    let a_db = scratch.at("a");
    let b_db = scratch.at("b");
    {
        // A note written straight through the store, as the CLI or the service would.
        let mut a = open(&a_db, "amd");
        create(&mut a, "n1", "written on amd", EPOCH);
    }
    // Both databases must exist before the daemon touches them; the keys are the daemon's.
    drop(open(&b_db, "amd"));
    create_key(&a_db);
    create_key(&b_db);
    let a_id = id_of(&a_db);
    let b_id = id_of(&b_db);
    assert!((a_id.parse::<iroh::EndpointId>()).is_ok());
    assert!((b_id.parse::<iroh::EndpointId>()).is_ok());
    assert_ne!(a_id, b_id);

    // A binds a port it chose, so B can be handed the address (a bind to :0 would be
    // listenable but not dialable).
    let port = free_udp_port();
    let once_port = free_udp_port();
    let child = bin()
        .arg("run")
        .arg("--db")
        .arg(&a_db)
        .arg("--bind")
        .arg(format!("127.0.0.1:{port}"))
        .arg("--discovery")
        .arg("off")
        .arg("--peer")
        .arg(&b_id)
        .arg("--interval-secs")
        .arg("3600")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn run");
    let mut daemon = Daemon(child);
    let mut lines = BufReader::new(daemon.0.stderr.take().expect("stderr")).lines();

    // The startup line is printed after the endpoint is bound, so it is the signal that A
    // is answering.
    let mut startup = String::new();
    loop {
        let Some(line) = lines.next() else {
            panic!("the daemon exited before it listened: {startup}");
        };
        let line = line.expect("stderr line");
        startup.push_str(&line);
        startup.push('\n');
        if line.contains("listening on") {
            break;
        }
    }
    assert!(
        startup.contains(&a_id),
        "the startup line names this machine: {startup}"
    );
    assert!(startup.contains("discovery off"), "{startup}");

    // B is allowlisted by A but has no address of its own: A never dials it.
    let skip = lines.next().expect("the skip line").expect("stderr line");
    assert!(
        skip.contains("skipped"),
        "a peer with no address under off is skipped: {skip}"
    );

    let output = bin()
        .arg("once")
        .arg("--db")
        .arg(&b_db)
        .arg("--bind")
        .arg(format!("127.0.0.1:{once_port}"))
        .arg("--discovery")
        .arg("off")
        .arg("--peer")
        .arg(format!("{a_id}@127.0.0.1:{port}"))
        .output()
        .expect("run once");
    assert!(
        output.status.success(),
        "once failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = String::from_utf8(output.stdout).expect("utf8");
    assert!(report.contains("pulled=1"), "one note pulled: {report}");
    assert!(
        report.contains("peer=") && report.contains("cursor="),
        "{report}"
    );

    // A is stopped before B's database is read: nothing else may be writing.
    drop(daemon);
    drop(lines);

    let b = Store::open(&b_db, None).expect("open b");
    let note = b.get("n1").expect("get").expect("the note replicated to B");
    assert_eq!(note.text, "written on amd");
    assert_eq!(note.origin, "cli");
}

/// Send a signal by name with the system's kill; there is no libc dependency here.
fn signal(pid: u32, name: &str) -> bool {
    for program in ["kill", "/bin/kill", "/usr/bin/kill"] {
        if let Ok(status) = Command::new(program)
            .args(["-s", name, &pid.to_string()])
            .status()
            && status.success()
        {
            return true;
        }
    }
    false
}

#[test]
fn sigterm_stops_run_cleanly() {
    let scratch = Scratch::new("signal");
    let db = scratch.at("a");
    drop(open(&db, "amd"));
    let port = free_udp_port();
    let child = bin()
        .arg("run")
        .arg("--db")
        .arg(&db)
        .arg("--bind")
        .arg(format!("127.0.0.1:{port}"))
        .arg("--discovery")
        .arg("off")
        .arg("--interval-secs")
        .arg("3600")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn run");
    let mut daemon = Daemon(child);
    let mut lines = BufReader::new(daemon.0.stderr.take().expect("stderr")).lines();
    let startup = lines.next().expect("startup line").expect("stderr line");
    assert!(startup.contains("listening on"), "{startup}");

    assert!(
        signal(daemon.0.id(), "TERM"),
        "no kill command to send SIGTERM"
    );
    let rest: Vec<String> = lines.map_while(Result::ok).collect();
    let status = daemon.0.wait().expect("wait");
    assert!(status.success(), "a signalled run exits 0, got {status}");
    assert!(
        rest.iter().any(|line| line.contains("shutting down")),
        "the daemon says it shut down: {rest:?}"
    );
}

/// `once` is "sync now": a peer it could not dial is a failure, not an up-to-date round.
#[test]
fn once_exits_one_when_a_peer_cannot_be_dialed() {
    let scratch = Scratch::new("once-skip");
    let db = scratch.at("a");
    drop(open(&db, "amd"));
    create_key(&db);
    let peer = id_of(&db);
    let output = bin()
        .arg("once")
        .arg("--db")
        .arg(&db)
        .arg("--peer")
        .arg(&peer)
        .arg("--bind")
        .arg("127.0.0.1:0")
        .arg("--discovery")
        .arg("off")
        .output()
        .expect("run once");
    assert_eq!(
        output.status.code(),
        Some(1),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stdout.is_empty(),
        "nothing synced, so nothing on stdout: {:?}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("skipped"), "{stderr}");
}
