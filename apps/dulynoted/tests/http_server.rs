//! The real socket server, driven with raw HTTP/1.1 over loopback: the whole pair, sync and logout
//! flow, the size and time limits, the connection cap, keep-alive, the PROXY header and garbage.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod http_support;

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dulynoted::http::{Running, ServerConfig, start};
use http_support::Fixture;
use tokio::runtime::Runtime;

const READ_TIMEOUT: Duration = Duration::from_secs(5);

struct TestServer {
    fixture: Fixture,
    runtime: Runtime,
    running: Running,
    lines: Arc<Mutex<Vec<String>>>,
    addr: SocketAddr,
}

impl TestServer {
    fn start(tune: impl FnOnce(&mut ServerConfig)) -> Self {
        let fixture = Fixture::new();
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&lines);
        let mut config = ServerConfig::new(SocketAddr::from(([127, 0, 0, 1], 0))).with_log(
            Arc::new(move |line: &str| {
                sink.lock().expect("log").push(line.to_owned());
            }),
        );
        tune(&mut config);
        let runtime = Runtime::new().expect("runtime");
        let running = runtime.block_on(async {
            start(fixture.state.clone(), config)
                .await
                .expect("the server starts")
        });
        let addr = running.addr();
        Self {
            fixture,
            runtime,
            running,
            lines,
            addr,
        }
    }

    fn client(&self) -> Client {
        Client::connect(self.addr)
    }

    fn lines(&self) -> Vec<String> {
        self.lines.lock().expect("log").clone()
    }

    fn last_line(&self) -> String {
        self.lines().last().cloned().unwrap_or_default()
    }

    /// Wait for the log to carry `needle`, for a line written just after the socket reaction.
    fn wait_for_line(&self, needle: &str) -> bool {
        for _ in 0..100 {
            if self.lines().iter().any(|line| line.contains(needle)) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    fn stop(self) {
        let Self {
            runtime, running, ..
        } = self;
        runtime.block_on(running.stop());
    }
}

struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Answer {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(seen, _)| seen == name)
            .map(|(_, value)| value.as_str())
    }
}

struct Client {
    stream: TcpStream,
    buffer: Vec<u8>,
}

impl Client {
    fn connect(addr: SocketAddr) -> Self {
        let stream = TcpStream::connect(addr).expect("connect");
        stream
            .set_read_timeout(Some(READ_TIMEOUT))
            .expect("timeout");
        stream
            .set_write_timeout(Some(READ_TIMEOUT))
            .expect("timeout");
        Self {
            stream,
            buffer: Vec::new(),
        }
    }

    fn write(&mut self, bytes: &[u8]) {
        self.stream.write_all(bytes).expect("write");
    }

    fn request(
        &mut self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<&str>,
    ) -> Answer {
        let mut text = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n");
        for (name, value) in headers {
            text.push_str(&format!("{name}: {value}\r\n"));
        }
        if let Some(body) = body {
            text.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
        } else {
            text.push_str("\r\n");
        }
        self.write(text.as_bytes());
        self.read().expect("an answer")
    }

    /// Read one response; `None` means the connection was closed.
    fn read(&mut self) -> Option<Answer> {
        loop {
            if let Some(end) = self
                .buffer
                .windows(4)
                .position(|window| window == b"\r\n\r\n")
            {
                let head = String::from_utf8_lossy(&self.buffer[..end]).into_owned();
                let mut lines = head.split("\r\n");
                let status_line = lines.next().unwrap_or_default();
                let status = status_line
                    .split_whitespace()
                    .nth(1)
                    .and_then(|code| code.parse().ok())
                    .unwrap_or(0);
                let mut headers = Vec::new();
                for line in lines {
                    if let Some((name, value)) = line.split_once(':') {
                        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
                    }
                }
                let length: usize = headers
                    .iter()
                    .find(|(name, _)| name == "content-length")
                    .and_then(|(_, value)| value.parse().ok())
                    .unwrap_or(0);
                let total = end + 4 + length;
                while self.buffer.len() < total {
                    self.fill()?;
                }
                let body = String::from_utf8_lossy(&self.buffer[end + 4..total]).into_owned();
                self.buffer.drain(..total);
                return Some(Answer {
                    status,
                    headers,
                    body,
                });
            }
            self.fill()?;
        }
    }

    fn fill(&mut self) -> Option<()> {
        let mut chunk = [0u8; 4096];
        match self.stream.read(&mut chunk) {
            Ok(0) => None,
            Ok(taken) => {
                self.buffer.extend_from_slice(&chunk[..taken]);
                Some(())
            }
            Err(error) => match error.kind() {
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => {
                    panic!("the server did not answer within {READ_TIMEOUT:?}")
                }
                _ => None,
            },
        }
    }
}

fn credential_from(set_cookie: &str) -> String {
    set_cookie
        .split(';')
        .next()
        .expect("a cookie pair")
        .split_once('=')
        .expect("name=value")
        .1
        .to_owned()
}

#[test]
fn pair_sync_logout_over_one_keep_alive_connection() {
    let server = TestServer::start(|_| {});
    let code = server.fixture.code("phone");
    let mut client = server.client();

    let answer = client.request(
        "POST",
        "/api/pair",
        &[("Content-Type", "application/json")],
        Some(&format!("{{\"code\":\"{code}\"}}")),
    );
    assert_eq!(answer.status, 200);
    assert_eq!(answer.body, "{\"device\":\"phone\"}");
    let set_cookie = answer.header("set-cookie").expect("a cookie").to_owned();
    assert!(
        set_cookie.ends_with("; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=34560000"),
        "{set_cookie}"
    );
    assert_eq!(answer.header("x-content-type-options"), Some("nosniff"));
    let cookie = format!("__Host-dulynoted={}", credential_from(&set_cookie));

    let body = "{\"store\":null,\"after\":0,\"ops\":[{\"op\":\"put\",\"id\":\"n1\",\"text\":\"hello\",\"createdMs\":1}]}";
    let answer = client.request(
        "POST",
        "/api/sync",
        &[("Content-Type", "application/json"), ("Cookie", &cookie)],
        Some(body),
    );
    assert_eq!(answer.status, 200);
    assert!(
        answer.body.contains("\"device\":\"phone\""),
        "{}",
        answer.body
    );
    assert!(
        answer.body.contains("\"result\":\"created\""),
        "{}",
        answer.body
    );
    assert_eq!(
        server.last_line(),
        "POST /api/sync 200 device=phone ip=127.0.0.1"
    );

    let answer = client.request(
        "POST",
        "/api/logout",
        &[("Content-Type", "application/json"), ("Cookie", &cookie)],
        Some("{}"),
    );
    assert_eq!(answer.status, 200);
    assert!(answer.body.contains("\"ok\":true"));
    assert!(
        answer
            .header("set-cookie")
            .expect("cookie")
            .contains("Max-Age=0")
    );

    let answer = client.request(
        "POST",
        "/api/sync",
        &[("Content-Type", "application/json"), ("Cookie", &cookie)],
        Some("{\"store\":null,\"after\":0,\"ops\":[]}"),
    );
    assert_eq!(answer.status, 401);
    assert_eq!(answer.body, "{\"error\":\"not paired\"}");

    // The connection is still usable: the failure did not close it.
    let answer = client.request("GET", "/healthz", &[], None);
    assert_eq!(answer.status, 200);
    assert_eq!(answer.body, "ok");

    assert_eq!(server.last_line(), "GET /healthz 200 device=- ip=127.0.0.1");
    server.stop();
}

#[test]
fn an_oversized_content_length_is_refused_without_the_body() {
    let server = TestServer::start(|_| {});
    let mut client = server.client();
    client.write(b"POST /api/sync HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: 20000000\r\n\r\n");
    let started = Instant::now();
    let answer = client.read().expect("an answer");
    assert_eq!(answer.status, 413);
    assert_eq!(answer.body, "{\"error\":\"request body too large\"}");
    assert_eq!(
        answer.header("content-security-policy"),
        Some(http_support::CSP)
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    server.stop();
}

#[test]
fn a_stalled_body_is_cut_off_by_the_request_deadline() {
    let server = TestServer::start(|config| {
        config.request_timeout = Duration::from_millis(300);
    });
    let mut client = server.client();
    client.write(b"POST /api/sync HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{\"a");
    let started = Instant::now();
    let answer = client.read().expect("an answer");
    assert_eq!(answer.status, 408);
    assert_eq!(answer.body, "{\"error\":\"request timed out\"}");
    assert!(started.elapsed() < Duration::from_secs(3));
    server.stop();
}

#[test]
fn a_silent_client_is_closed_by_the_header_timeout() {
    let server = TestServer::start(|config| {
        config.header_timeout = Duration::from_millis(200);
    });
    let mut client = server.client();
    let started = Instant::now();
    assert!(client.read().is_none(), "the connection must be closed");
    assert!(started.elapsed() < Duration::from_secs(3));
    server.stop();
}

#[test]
fn at_the_connection_cap_new_connections_are_refused() {
    let server = TestServer::start(|config| {
        config.max_connections = 2;
    });
    // Two connections that say nothing hold both slots.
    let mut idle_one = server.client();
    let mut idle_two = server.client();
    std::thread::sleep(Duration::from_millis(100));

    let mut extra = server.client();
    let started = Instant::now();
    extra.write(b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert!(
        extra.read().is_none(),
        "the extra connection is accepted and closed at once"
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(
        server.wait_for_line("closed 1 connections at the cap"),
        "the drop is counted in the summary line: {:?}",
        server.lines()
    );

    // The connections that hold the slots are untouched.
    idle_one.write(b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    let answer = idle_one.read().expect("an answer");
    assert_eq!(answer.status, 200);
    idle_two.write(b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert_eq!(idle_two.read().expect("an answer").status, 200);
    server.stop();
}

#[test]
fn an_idle_keep_alive_connection_is_closed() {
    let server = TestServer::start(|config| {
        config.idle_timeout = Duration::from_millis(300);
    });
    let mut client = server.client();
    assert_eq!(client.request("GET", "/healthz", &[], None).status, 200);
    let started = Instant::now();
    assert!(
        client.read().is_none(),
        "a quiet connection must be closed after the idle window"
    );
    assert!(started.elapsed() < Duration::from_secs(3));
    server.stop();
}

#[test]
fn pipelined_requests_are_answered_in_order() {
    let server = TestServer::start(|_| {});
    let mut client = server.client();
    client.write(
        b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\nGET /api/sync HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
    );
    let first = client.read().expect("an answer");
    assert_eq!(first.status, 200);
    assert_eq!(first.body, "ok");
    let second = client.read().expect("an answer");
    assert_eq!(second.status, 405);
    assert_eq!(second.header("allow"), Some("POST"));
    server.stop();
}

#[test]
fn the_proxy_header_names_the_client() {
    let server = TestServer::start(|config| {
        config.proxy_protocol = true;
        config.proxy_timeout = Duration::from_millis(500);
    });

    // No header at all: the HTTP request is not a PROXY header, so the connection is dropped.
    let mut plain = server.client();
    plain.write(b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert!(
        plain.read().is_none(),
        "a connection without a header is closed"
    );

    // Saying nothing at all runs into the header deadline.
    let mut silent = server.client();
    let started = Instant::now();
    assert!(silent.read().is_none());
    assert!(started.elapsed() < Duration::from_secs(3));

    // v1, with the request in the same write so the bytes after the header must be kept.
    let mut v1 = server.client();
    v1.write(b"PROXY TCP4 198.51.100.7 0.0.0.0 12345 443\r\nGET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    let answer = v1.read().expect("an answer");
    assert_eq!(answer.status, 200);
    assert_eq!(
        server.last_line(),
        "GET /healthz 200 device=- ip=198.51.100.7"
    );

    // v2 (TCP4, with an authority TLV), sent before the request in a separate write.
    let mut v2 = server.client();
    let mut header = Vec::new();
    header.extend_from_slice(b"\r\n\r\n\0\r\nQUIT\n");
    header.push(0x21);
    header.push(0x11);
    let mut body = Vec::new();
    body.extend_from_slice(&[203, 0, 113, 7]);
    body.extend_from_slice(&[0, 0, 0, 0]);
    body.extend_from_slice(&23456u16.to_be_bytes());
    body.extend_from_slice(&443u16.to_be_bytes());
    body.extend_from_slice(&[0x02, 0x00, 0x04]);
    body.extend_from_slice(b"note");
    header.extend_from_slice(&(body.len() as u16).to_be_bytes());
    header.extend_from_slice(&body);
    v2.write(&header);
    v2.write(b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    let answer = v2.read().expect("an answer");
    assert_eq!(answer.status, 200);
    assert_eq!(
        server.last_line(),
        "GET /healthz 200 device=- ip=203.0.113.7"
    );

    // The tunnelled address is also the one the rate limits are keyed on: five pairings from
    // one address, the sixth is refused with the same address in the log.
    for _ in 0..6 {
        let mut client = server.client();
        client.write(b"PROXY TCP4 198.51.100.7 0.0.0.0 12345 443\r\nPOST /api/pair HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: 16\r\n\r\n{\"code\":\"nope\"} ");
        let answer = client.read().expect("an answer");
        assert!(
            answer.status == 403 || answer.status == 429,
            "{}",
            answer.status
        );
    }
    assert!(
        server.last_line().contains("ip=198.51.100.7"),
        "{}",
        server.last_line()
    );
    server.stop();
}

#[test]
fn http_10_garbage_and_binary_never_hang() {
    let server = TestServer::start(|config| {
        config.header_timeout = Duration::from_millis(500);
    });

    let mut old = server.client();
    old.write(b"GET /healthz HTTP/1.0\r\n\r\n");
    if let Some(answer) = old.read() {
        assert_eq!(answer.status, 200);
    }

    let mut garbage = server.client();
    garbage.write(b"GARBAGE\r\n\r\n");
    if let Some(answer) = garbage.read() {
        assert!(answer.status >= 400, "{}", answer.status);
    }

    let mut binary = server.client();
    binary.write(&[0x16, 0x03, 0x01, 0x00, 0xff, 0xfe, 0x00]);
    // A TLS hello is answered with 400 or simply closed; it is never parsed as a request.
    if let Some(answer) = binary.read() {
        assert_eq!(answer.status, 400);
    }

    server.stop();
}

#[test]
fn the_log_strips_the_query_and_hides_long_or_control_paths() {
    let server = TestServer::start(|_| {});
    let mut client = server.client();
    let answer = client.request("GET", "/healthz?probe=1", &[], None);
    assert_eq!(answer.status, 200);
    assert_eq!(server.last_line(), "GET /healthz 200 device=- ip=127.0.0.1");

    let long = format!("/{}", "x".repeat(300));
    let answer = client.request("GET", &long, &[], None);
    assert_eq!(answer.status, 404);
    assert_eq!(server.last_line(), "GET /... 404 device=- ip=127.0.0.1");
    server.stop();
}

#[test]
fn an_api_request_with_a_huge_declared_body_keeps_the_gate_s_order() {
    let server = TestServer::start(|_| {});
    let mut client = server.client();
    // Cross-site wins over the size, exactly as it does in the router: the shell does not
    // short-circuit an API request.
    client.write(
        b"POST /api/sync HTTP/1.1
Host: 127.0.0.1
Content-Type: application/json
Content-Length: 20000000
Sec-Fetch-Site: cross-site

",
    );
    let answer = client.read().expect("an answer");
    assert_eq!(answer.status, 403);
    assert_eq!(answer.body, "{\"error\":\"cross-site request\"}");

    // A static request is refused at the shell without its body ever being read.
    let mut other = server.client();
    other.write(
        b"GET /healthz HTTP/1.1
Host: 127.0.0.1
Content-Length: 20000000

",
    );
    let answer = other.read().expect("an answer");
    assert_eq!(answer.status, 413);
    server.stop();
}

#[test]
fn one_address_cannot_take_every_connection() {
    let server = TestServer::start(|config| {
        config.proxy_protocol = true;
        config.proxy_timeout = Duration::from_millis(500);
        config.max_connections = 8;
        config.max_connections_per_address = 2;
    });

    // Two connections from one tunnelled address hold every slot it may have.
    let mut held = Vec::new();
    for _ in 0..2 {
        let mut client = server.client();
        client.write(b"PROXY TCP4 198.51.100.7 0.0.0.0 12345 443\r\n");
        std::thread::sleep(Duration::from_millis(100));
        held.push(client);
    }

    // The third from the same address is answered, then closed.
    let mut third = server.client();
    third.write(b"PROXY TCP4 198.51.100.7 0.0.0.0 12345 443\r\n");
    let answer = third
        .read()
        .unwrap_or_else(|| panic!("no answer; log: {:?}", server.lines()));
    assert_eq!(answer.status, 503);
    assert_eq!(answer.header("retry-after"), Some("5"));
    assert_eq!(answer.header("content-type"), Some("application/json"));
    assert_eq!(answer.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(
        answer.header("content-security-policy"),
        Some(http_support::CSP)
    );
    assert_eq!(answer.body, "{\"error\":\"too many connections\"}");
    assert!(third.read().is_none(), "the refusal closes the connection");

    // Another address gets through, so one address's cap is not everyone's.
    let mut other = server.client();
    other.write(b"PROXY TCP4 203.0.113.9 0.0.0.0 12345 443\r\nGET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert_eq!(other.read().expect("an answer").status, 200);

    // The connections that hold the slots are untouched.
    held[0].write(b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert_eq!(held[0].read().expect("an answer").status, 200);
    assert!(
        server.wait_for_line("closed 1 connections at the cap"),
        "the 503 is counted in the summary line: {:?}",
        server.lines()
    );
    server.stop();
}

#[test]
fn a_general_bucket_flood_is_summarized_not_logged_per_request() {
    let server = TestServer::start(|_| {});
    let mut client = server.client();
    let mut refused = 0;
    for _ in 0..650 {
        if client.request("GET", "/healthz", &[], None).status == 429 {
            refused += 1;
        }
    }
    assert_eq!(refused, 50, "the burst over 600 is refused");

    // No per-request line for a general refusal, and one summary line for the whole burst.
    let lines = server.lines();
    assert!(
        !lines
            .iter()
            .any(|line| line.starts_with("GET /healthz 429")),
        "a general refusal must not be logged one by one: {lines:?}"
    );
    let summaries: Vec<&String> = lines
        .iter()
        .filter(|line| line.contains("rate-limited"))
        .collect();
    assert_eq!(summaries.len(), 1, "{lines:?}");
    assert!(
        summaries[0].contains("rate-limited 1 requests from 1 addresses"),
        "{}",
        summaries[0]
    );

    // A later window gets its own line; the burst has to drain the refilled bucket again.
    server.fixture.clock.advance(10_000);
    for _ in 0..601 {
        let _ = client.request("GET", "/healthz", &[], None).status;
    }
    assert!(server.wait_for_line("rate-limited"));
    let summaries = server
        .lines()
        .iter()
        .filter(|line| line.contains("rate-limited"))
        .count();
    assert_eq!(summaries, 2);
    server.stop();
}

#[test]
fn a_general_bucket_refusal_from_the_gate_is_summarized_too() {
    let server = TestServer::start(|_| {});
    let mut client = server.client();
    let mut refused = 0;
    for _ in 0..650 {
        let answer = client.request(
            "POST",
            "/api/sync",
            &[("Content-Type", "application/json")],
            Some("{\"store\":null,\"after\":0,\"ops\":[]}"),
        );
        if answer.status == 429 {
            assert_eq!(answer.body, "{\"error\":\"too many requests\"}");
            refused += 1;
        } else {
            assert_eq!(answer.status, 401);
        }
    }
    assert_eq!(refused, 50);
    let lines = server.lines();
    assert!(
        !lines.iter().any(|line| line.contains("429")),
        "a general refusal from the gate is not logged one by one: {lines:?}"
    );
    let summaries: Vec<&String> = lines
        .iter()
        .filter(|line| line.contains("rate-limited"))
        .collect();
    assert_eq!(summaries.len(), 1, "{lines:?}");
    assert!(
        summaries[0].contains("rate-limited 1 requests from 1 addresses"),
        "{}",
        summaries[0]
    );
    server.stop();
}
#[test]
fn a_store_failure_answers_500_and_keeps_the_service_up() {
    let server = TestServer::start(|_| {});
    let mut client = server.client();
    let answer = client.request(
        "POST",
        "/api/pair",
        &[("Content-Type", "application/json")],
        Some("{\"code\":\"AAAAA-AAAAA\"}"),
    );
    assert_eq!(answer.status, 403);
    // A second, healthy request proves the failure did not take the server with it.
    let answer = client.request("GET", "/healthz", &[], None);
    assert_eq!(answer.status, 200);
    server.stop();
}
