//! Property tests over the router and the PROXY parser: hostile input never panics, the parser
//! round-trips, and two devices driving the sync endpoint leave the store equal to a model.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod http_support;

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::OnceLock;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode, header};
use serde_json::json;
use tear_pbt::prelude::*;
use tokio::runtime::Runtime;

use dulynoted::http::proxy;
use http_support::{Fixture, assert_security, cookie, send, with_client};

fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("runtime")
    })
}

fn known_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::OK
            | StatusCode::BAD_REQUEST
            | StatusCode::UNAUTHORIZED
            | StatusCode::FORBIDDEN
            | StatusCode::NOT_FOUND
            | StatusCode::METHOD_NOT_ALLOWED
            | StatusCode::REQUEST_TIMEOUT
            | StatusCode::PAYLOAD_TOO_LARGE
            | StatusCode::UNSUPPORTED_MEDIA_TYPE
            | StatusCode::TOO_MANY_REQUESTS
            | StatusCode::SERVICE_UNAVAILABLE
            | StatusCode::INSUFFICIENT_STORAGE
            | StatusCode::INTERNAL_SERVER_ERROR
    )
}

/* ---------- random requests ---------- */

#[derive(Clone, Debug)]
struct Probe {
    method: u8,
    path: Vec<u8>,
    headers: Vec<(Vec<u8>, Vec<u8>)>,
    body: Vec<u8>,
}

fn probe_gen() -> Gen<Probe> {
    gens::tuple((
        gens::u8_range(0..=5),
        gens::vec(gens::u8_range(0..=255), 0..=80),
        gens::vec(
            gens::tuple((
                gens::vec(gens::u8_range(32..=126), 1..=20),
                gens::vec(gens::u8_range(0..=255), 0..=40),
            )),
            0..=6,
        ),
        gens::bytes_len(0..=300),
    ))
    .map(|(method, path, headers, body)| Probe {
        method,
        path,
        headers,
        body,
    })
}

/// Percent-encode arbitrary bytes into a path that is always a legal URI.
fn encode_path(bytes: &[u8]) -> String {
    let mut out = String::from("/");
    for byte in bytes {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'.' | b'-' | b'_' | b'~') {
            out.push(char::from(*byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

const METHODS: [Method; 6] = [
    Method::GET,
    Method::POST,
    Method::PUT,
    Method::DELETE,
    Method::OPTIONS,
    Method::PATCH,
];

fn probe_request(probe: &Probe, cookie: &str, client: IpAddr) -> Request<Body> {
    let uri = encode_path(&probe.path);
    let method = METHODS[usize::from(probe.method) % METHODS.len()].clone();
    let mut headers = HeaderMap::new();
    for (name, value) in &probe.headers {
        if let (Ok(name), Ok(value)) =
            (HeaderName::from_bytes(name), HeaderValue::from_bytes(value))
        {
            headers.insert(name, value);
        }
    }
    if !headers.contains_key(header::HOST) {
        headers.insert(header::HOST, HeaderValue::from_static("notes.example"));
    }
    if !headers.contains_key(header::COOKIE)
        && let Ok(value) = HeaderValue::from_str(cookie)
    {
        headers.insert(header::COOKIE, value);
    }
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::from(probe.body.clone()))
        .expect("a percent-encoded path is always a URI");
    *request.headers_mut() = headers;
    with_client(request, client)
}

#[test]
fn a_random_request_never_panics_and_always_answers_a_known_status() {
    property(probe_gen(), |cx, probe: Probe| {
        let fixture = Fixture::new();
        let credential = fixture.credential("phone");
        let good = cookie(&credential);
        let client = IpAddr::V4(Ipv4Addr::new(203, 0, 113, probe.method + 1));
        let request = probe_request(&probe, &good, client);
        let response = runtime().block_on(send(&fixture, request));
        prop_assert!(
            known_status(response.status()),
            "unexpected status {} for {probe:?}",
            response.status()
        );
        assert_security(&response);
        cx.collect("answered");
    })
    .seed(11)
    .runs(120)
    .failure_dir("none")
    .check();
}

/* ---------- the PROXY parser ---------- */

const V1_LINE: usize = 107;

fn address_gen() -> Gen<(IpAddr, u16)> {
    gens::tuple((
        gens::u8_range(0..=1),
        gens::vec(gens::u8_range(0..=255), 16..=16),
        gens::i64_range(1..=65535),
    ))
    .map(|(family, bytes, port)| {
        let ip = if family == 0 {
            IpAddr::V4(Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3]))
        } else {
            let mut octets = [0u8; 16];
            for (index, byte) in bytes.iter().enumerate().take(16) {
                octets[index] = *byte;
            }
            IpAddr::V6(Ipv6Addr::from(octets))
        };
        (ip, u16::try_from(port).unwrap_or(1))
    })
}

fn v1_header(ip: IpAddr, port: u16) -> Vec<u8> {
    match ip {
        IpAddr::V4(ip) => format!("PROXY TCP4 {ip} 0.0.0.0 {port} 443\r\n").into_bytes(),
        IpAddr::V6(ip) => format!("PROXY TCP6 {ip} :: {port} 443\r\n").into_bytes(),
    }
}

fn v2_header(ip: IpAddr, port: u16, tlv: bool) -> Vec<u8> {
    let mut header = Vec::new();
    header.extend_from_slice(&proxy::V2_SIGNATURE);
    header.push(0x21);
    let mut body = Vec::new();
    match ip {
        IpAddr::V4(ip) => {
            header.push(0x11);
            body.extend_from_slice(&ip.octets());
            body.extend_from_slice(&[0, 0, 0, 0]);
        }
        IpAddr::V6(ip) => {
            header.push(0x21);
            body.extend_from_slice(&ip.octets());
            body.extend_from_slice(&[0u8; 16]);
        }
    }
    body.extend_from_slice(&port.to_be_bytes());
    body.extend_from_slice(&443u16.to_be_bytes());
    if tlv {
        body.extend_from_slice(&[0x02, 0x00, 0x04, b'n', b'o', b't', b'e']);
    }
    header.extend_from_slice(&(body.len() as u16).to_be_bytes());
    header.extend_from_slice(&body);
    header
}

#[test]
fn the_proxy_parser_never_panics_on_random_bytes() {
    property(
        gens::vec(gens::u8_range(0..=255), 0..=64),
        |cx, bytes: Vec<u8>| match proxy::parse(&bytes) {
            Ok(parsed) => {
                prop_assert!(
                    parsed.consumed <= bytes.len(),
                    "consumed {} of {} bytes",
                    parsed.consumed,
                    bytes.len()
                );
                prop_assert!(parsed.consumed >= 15, "a header is at least fifteen bytes");
                cx.collect("parsed");
            }
            Err(proxy::Error::NeedMore) => cx.collect("need-more"),
            Err(proxy::Error::Invalid) => cx.collect("invalid"),
        },
    )
    .seed(12)
    .runs(200)
    .failure_dir("none")
    .check();
}

#[test]
fn generated_v1_and_v2_headers_round_trip() {
    property(
        gens::tuple((address_gen(), gens::bool())),
        |cx, ((ip, port), tlv): ((IpAddr, u16), bool)| {
            let v1 = v1_header(ip, port);
            let parsed = proxy::parse(&v1).expect("a generated v1 header parses");
            prop_assert_eq!(parsed.source, Some(ip));
            prop_assert_eq!(parsed.consumed, v1.len());
            prop_assert!(v1.len() <= V1_LINE, "a v1 line fits in 107 bytes");

            let v2 = v2_header(ip, port, tlv);
            let parsed = proxy::parse(&v2).expect("a generated v2 header parses");
            prop_assert_eq!(parsed.source, Some(ip));
            prop_assert_eq!(parsed.consumed, v2.len());
            cx.collect(if tlv { "v2-tlv" } else { "v2-plain" });
        },
    )
    .seed(13)
    .runs(200)
    .failure_dir("none")
    .check();
}

/* ---------- two devices against a model ---------- */

const IDS: [&str; 6] = ["n0", "n1", "n2", "n3", "n4", "n5"];
const TEXTS: [&str; 4] = ["a", "b", "aa", "two words"];
const OUTCOMES: [Option<&str>; 3] = [None, Some(""), Some("done")];

#[derive(Clone, Debug)]
struct TestOp {
    kind: u8,
    id: u8,
    text: u8,
    outcome: u8,
}

#[derive(Clone, Debug)]
struct Step {
    device: u8,
    claim: u8,
    ops: Vec<TestOp>,
}

fn step_gen() -> Gen<Step> {
    gens::tuple((
        gens::u8_range(0..=1),
        gens::u8_range(0..=2),
        gens::vec(
            gens::tuple((
                gens::u8_range(0..=3),
                gens::u8_range(0..=5),
                gens::u8_range(0..=3),
                gens::u8_range(0..=2),
            )),
            0..=6,
        ),
    ))
    .map(|(device, claim, ops)| Step {
        device,
        claim,
        ops: ops
            .into_iter()
            .map(|(kind, id, text, outcome)| TestOp {
                kind,
                id,
                text,
                outcome,
            })
            .collect(),
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ModelNote {
    text: String,
    deleted: bool,
    handled: bool,
    outcome: Option<String>,
    created_ms: i64,
    origin: String,
}

/// The createdMs every generated put carries.
const CREATED_MS: i64 = 123;

#[derive(Clone, Debug)]
enum ModelOp {
    Put { id: String, text: String },
    Delete { id: String },
    Handle { id: String, outcome: Option<String> },
    Unhandle { id: String },
}

impl ModelOp {
    fn id(&self) -> &str {
        match self {
            ModelOp::Put { id, .. }
            | ModelOp::Delete { id }
            | ModelOp::Handle { id, .. }
            | ModelOp::Unhandle { id } => id,
        }
    }

    fn to_json(&self) -> serde_json::Value {
        match self {
            ModelOp::Put { id, text } => {
                json!({"op": "put", "id": id, "text": text, "createdMs": CREATED_MS})
            }
            ModelOp::Delete { id } => json!({"op": "delete", "id": id}),
            ModelOp::Handle { id, outcome } => match outcome {
                Some(outcome) => json!({"op": "handle", "id": id, "outcome": outcome}),
                None => json!({"op": "handle", "id": id}),
            },
            ModelOp::Unhandle { id } => json!({"op": "unhandle", "id": id}),
        }
    }

    /// What the server must answer, given the model before this operation.
    fn predict(&self, model: &BTreeMap<String, ModelNote>) -> &'static str {
        let current = model.get(self.id());
        match self {
            ModelOp::Put { text, .. } => match current {
                None => "created",
                Some(note) if !note.deleted && note.text == *text => "unchanged",
                Some(_) => "edited",
            },
            ModelOp::Delete { .. } => match current {
                None => "notFound",
                Some(note) if note.deleted => "unchanged",
                Some(_) => "deleted",
            },
            ModelOp::Handle { .. } => match current {
                None => "notFound",
                Some(note) if note.deleted => "notFound",
                Some(note) if note.handled => "unchanged",
                Some(_) => "changed",
            },
            ModelOp::Unhandle { .. } => match current {
                None => "notFound",
                Some(note) if note.deleted => "notFound",
                Some(note) if note.handled => "changed",
                Some(_) => "unchanged",
            },
        }
    }

    fn apply(&self, model: &mut BTreeMap<String, ModelNote>, _now: i64, device: &str) {
        let result = self.predict(model);
        if result != "changed" && result != "created" && result != "edited" && result != "deleted" {
            return;
        }
        let entry = model.entry(self.id().to_owned()).or_default();
        match self {
            ModelOp::Put { text, .. } => {
                if result == "created" {
                    // The server keeps the client's creation time (clamped to 0..=now).
                    entry.created_ms = CREATED_MS;
                }
                entry.text = text.clone();
                entry.deleted = false;
                entry.origin = device.to_owned();
            }
            ModelOp::Delete { .. } => {
                entry.text = String::new();
                entry.deleted = true;
                entry.origin = device.to_owned();
            }
            ModelOp::Handle { outcome, .. } => {
                entry.handled = true;
                entry.outcome = Some(outcome.clone().unwrap_or_default());
            }
            ModelOp::Unhandle { .. } => {
                entry.handled = false;
                entry.outcome = None;
            }
        }
    }
}

fn model_ops(step: &Step) -> Vec<ModelOp> {
    step.ops
        .iter()
        .map(|op| {
            let id = IDS[usize::from(op.id) % IDS.len()].to_owned();
            match op.kind % 4 {
                0 => ModelOp::Put {
                    id,
                    text: TEXTS[usize::from(op.text) % TEXTS.len()].to_owned(),
                },
                1 => ModelOp::Delete { id },
                2 => ModelOp::Handle {
                    id,
                    outcome: OUTCOMES[usize::from(op.outcome) % OUTCOMES.len()].map(str::to_owned),
                },
                _ => ModelOp::Unhandle { id },
            }
        })
        .collect()
}

#[test]
fn two_devices_keep_the_store_equal_to_a_model() {
    property(gens::vec(step_gen(), 1..=10), |cx, steps: Vec<Step>| {
        let fixture = Fixture::new();
        let store_id = fixture.store_id();
        let devices = ["phone", "tablet"];
        let cookies = devices
            .iter()
            .map(|device| cookie(&fixture.credential(device)))
            .collect::<Vec<_>>();
        let now = fixture.clock.now();
        let mut model: BTreeMap<String, ModelNote> = BTreeMap::new();

        for step in &steps {
            let device = devices[usize::from(step.device) % devices.len()];
            let ops = model_ops(step);
            let claim = match step.claim % 3 {
                0 => serde_json::Value::Null,
                1 => json!(store_id),
                _ => json!("0000000000000000"),
            };
            // Results are order-dependent: each operation is predicted against the model the
            // ones before it produced.
            let mut projected = model.clone();
            let mut expected: Vec<&str> = Vec::with_capacity(ops.len());
            for op in &ops {
                expected.push(op.predict(&projected));
                op.apply(&mut projected, now, device);
            }
            let body = json!({
                "store": claim,
                "after": 0,
                "ops": ops.iter().map(ModelOp::to_json).collect::<Vec<_>>(),
            })
            .to_string();
            let cookie = cookies[usize::from(step.device) % cookies.len()].clone();
            let request = http_support::post("/api/sync", &body, Some(&cookie));
            let response = runtime().block_on(send(&fixture, request));
            prop_assert_eq!(response.status(), StatusCode::OK);
            let reply = runtime().block_on(http_support::json(response));
            let results: Vec<&str> = reply["results"]
                .as_array()
                .expect("results")
                .iter()
                .map(|entry| entry["result"].as_str().expect("result"))
                .collect();
            prop_assert_eq!(&results, &expected, "results for {ops:?} on {device}");
            prop_assert_eq!(
                reply["reset"].as_bool(),
                Some(step.claim % 3 == 2),
                "a wrong store id must reset, a matching or absent one must not"
            );
            prop_assert_eq!(reply["more"].as_bool(), Some(false));
            prop_assert_eq!(reply["device"].as_str(), Some(device));

            let head = fixture.store().head_rev().expect("rev");
            prop_assert_eq!(reply["cursor"].as_i64(), Some(head));
            // The feed describes the store after the operations, so the model moves first.
            model = projected;
            let changes = reply["changes"].as_array().expect("changes");
            prop_assert_eq!(changes.len(), model.len(), "the feed must list every row");

            let mut seen: BTreeMap<String, &serde_json::Value> = BTreeMap::new();
            for change in changes {
                let id = change["id"].as_str().expect("id").to_owned();
                seen.insert(id, change);
            }
            for (id, note) in &model {
                let change = seen
                    .get(id)
                    .unwrap_or_else(|| panic!("note {id} missing from the feed"));
                prop_assert_eq!(
                    change["text"].as_str(),
                    Some(note.text.as_str()),
                    "{id} text"
                );
                prop_assert_eq!(
                    change["deleted"].as_bool(),
                    Some(note.deleted),
                    "{id} deleted"
                );
                prop_assert_eq!(
                    change["handled"].as_bool(),
                    Some(note.handled),
                    "{id} handled"
                );
                prop_assert_eq!(
                    change["handledOutcome"].as_str(),
                    note.outcome.as_deref(),
                    "{id} outcome"
                );
                prop_assert_eq!(
                    change["origin"].as_str(),
                    Some(note.origin.as_str()),
                    "{id} origin"
                );
                prop_assert_eq!(
                    change["createdMs"].as_i64(),
                    Some(note.created_ms),
                    "{id} created"
                );
            }
            cx.collect("step");
        }
    })
    .seed(14)
    .runs(60)
    .failure_dir("none")
    .check();
}
