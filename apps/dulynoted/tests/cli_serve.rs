#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `serve` owns its database: it creates it, holds `serve.lock`, and `pair` follows the lock.
//! The server here is the real binary, so the lock and the pair endpoint are exercised across
//! processes exactly as they run in a deployment.
mod cli_support;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use cli_support::{TempDir, cli, create_db, on_db, open, pair_code, with_db};

const BIN: &str = env!("CARGO_BIN_EXE_dulynoted");

/// A `serve` child, killed on drop so an assertion cannot leave it running.
struct Serve(Child);

impl Drop for Serve {
    fn drop(&mut self) {
        drop(self.0.kill());
        drop(self.0.wait());
    }
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind a scratch port");
    listener.local_addr().expect("local address").port()
}

/// Start the real `serve` on `db` and wait until it answers, like a person would.
fn start_serve(db: &Path) -> (Serve, u16) {
    let port = free_port();
    let mut command = Command::new(BIN);
    command
        .arg("--db")
        .arg(db)
        .arg("serve")
        .arg("--bind")
        .arg(format!("127.0.0.1:{port}"))
        .env_remove("HOME")
        .env_remove("XDG_DATA_HOME")
        .env_remove("DULYNOTED_DB")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = command.spawn().expect("spawn serve");
    let server = Serve(child);
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) {
            let request = b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
            if stream.write_all(request).is_ok() {
                let mut answer = String::new();
                if stream.read_to_string(&mut answer).is_ok() && answer.starts_with("HTTP/1.1 200")
                {
                    return (server, port);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("serve on {port} never answered /healthz");
}

/// POST a pairing code, returning the status line.
fn redeem(port: u16, code: &str) -> String {
    let body = format!("{{\"code\":\"{code}\"}}");
    let request = format!(
        "POST /api/pair HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect to serve");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("timeout");
    stream.write_all(request.as_bytes()).expect("write request");
    let mut answer = String::new();
    stream.read_to_string(&mut answer).expect("read answer");
    answer.lines().next().unwrap_or_default().to_owned()
}

#[test]
fn pair_succeeds_on_a_served_store_and_the_code_redeems_over_http() {
    let dir = TempDir::new("serve-pair");
    let db = dir.db();
    // `serve` creates the database: it is one of the two commands allowed to.
    let (server, port) = start_serve(&db);
    assert!(db.exists(), "serve created {}", db.display());

    let url = format!("http://127.0.0.1:{port}");
    let output = on_db(&db, &["pair", "phone", "--url", &url]);
    assert_eq!(output.code, 0, "{}", output.stderr);
    let code = pair_code(&output.stdout);
    assert!(output.stdout.contains(&format!("code {code}")));

    let status = redeem(port, &code);
    assert_eq!(status, "HTTP/1.1 200 OK", "{status}");
    drop(server);
}

#[test]
fn a_second_serve_on_the_same_database_refuses() {
    let dir = TempDir::new("serve-twice");
    let db = dir.db();
    let (_server, _port) = start_serve(&db);

    let args = with_db(&db, &["serve", "--bind", "127.0.0.1:0"]);
    let borrowed: Vec<&str> = args.iter().map(String::as_str).collect();
    let second = cli(&borrowed);
    assert_eq!(second.code, 1, "{}", second.stdout);
    assert!(second.stdout.is_empty(), "{}", second.stdout);
    assert_eq!(second.stderr.lines().count(), 1, "{}", second.stderr);
    assert!(
        second
            .stderr
            .contains("another dulynoted serve already has this database"),
        "{}",
        second.stderr
    );
    assert!(
        second.stderr.contains(&db.display().to_string()),
        "{}",
        second.stderr
    );
}

#[test]
fn the_lock_goes_with_the_process() {
    let dir = TempDir::new("serve-relock");
    let db = dir.db();
    create_db(&db);
    let (server, _port) = start_serve(&db);
    // The kernel drops the lock when the process dies: no pid file, no stale state.
    drop(server);

    let (_second, port) = start_serve(&db);
    assert!(
        redeem(port, "AAAAA-AAAAA").starts_with("HTTP/1.1 403"),
        "the next service answers on the same file"
    );
    assert_eq!(open(&db).stats().unwrap().total, 0);
}
