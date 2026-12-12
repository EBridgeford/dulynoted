//! Shared helpers for the HTTP tests: a router driven in-process, request builders, and the
//! assertions every response must satisfy.
#![allow(dead_code)]

use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode, header};
use dulynoted::http::{AppState, ClientAddr, Stores, router};
use dulynoted_store::Store;
use tower::ServiceExt;

/// A fixed instant so nothing in a test depends on the wall clock.
pub const NOW: i64 = 1_767_000_000_000;
/// The address tests send from unless they are testing the address key.
pub const CLIENT: IpAddr = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9));

/// The exact policy the contract fixes, written out independently of the implementation.
pub const CSP: &str = concat!(
    "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; ",
    "connect-src 'self'; manifest-src 'self'; worker-src 'self'; base-uri 'none'; ",
    "form-action 'none'; frame-ancestors 'none'",
);

pub const SECURITY: [(&str, &str); 8] = [
    ("content-security-policy", CSP),
    ("x-content-type-options", "nosniff"),
    ("referrer-policy", "no-referrer"),
    ("x-frame-options", "DENY"),
    ("cross-origin-opener-policy", "same-origin"),
    ("cross-origin-resource-policy", "same-origin"),
    ("x-robots-tag", "noindex, nofollow"),
    ("strict-transport-security", "max-age=31536000"),
];

/// A clock the test moves by hand.
#[derive(Clone)]
pub struct Clock(Arc<AtomicI64>);

impl Clock {
    pub fn new(now: i64) -> Self {
        Self(Arc::new(AtomicI64::new(now)))
    }

    pub fn now(&self) -> i64 {
        self.0.load(Ordering::Relaxed)
    }

    pub fn advance(&self, by: i64) {
        self.0.fetch_add(by, Ordering::Relaxed);
    }

    pub fn handle(&self) -> Arc<dyn Fn() -> i64 + Send + Sync> {
        let inner = Arc::clone(&self.0);
        Arc::new(move || inner.load(Ordering::Relaxed))
    }
}

/// A router, the store behind it and the clock, all wired the way `serve` wires them.
pub struct Fixture {
    pub router: Router,
    pub store: Arc<Mutex<Store>>,
    pub state: AppState,
    pub clock: Clock,
}

impl Fixture {
    pub fn new() -> Self {
        Self::at(NOW)
    }

    pub fn at(now: i64) -> Self {
        let store = Arc::new(Mutex::new(Store::open_in_memory("amd").expect("store")));
        let clock = Clock::new(now);
        let state = AppState::new(Stores::shared(Arc::clone(&store)), clock.handle());
        Self {
            router: router(state.clone()),
            store,
            state,
            clock,
        }
    }

    /// A fixture whose store refuses a new row past `max_notes`, for the full-store path.
    pub fn limited(max_notes: usize) -> Self {
        let mut store = Store::open_in_memory("amd").expect("store");
        store.set_max_notes(max_notes);
        let store = Arc::new(Mutex::new(store));
        let clock = Clock::new(NOW);
        let state = AppState::new(Stores::shared(Arc::clone(&store)), clock.handle());
        Self {
            router: router(state.clone()),
            store,
            state,
            clock,
        }
    }

    /// A router whose every store call fails, for the 500 path.
    pub fn broken() -> Self {
        let clock = Clock::new(NOW);
        let state = AppState::new(Stores::unavailable(), clock.handle());
        Self {
            router: router(state.clone()),
            store: Arc::new(Mutex::new(Store::open_in_memory("amd").expect("store"))),
            state,
            clock,
        }
    }

    pub fn store(&self) -> std::sync::MutexGuard<'_, Store> {
        self.store.lock().expect("store")
    }

    pub fn store_id(&self) -> String {
        self.store().store_id().to_owned()
    }

    /// A pending pairing code, as `dulynoted pair` would make it.
    pub fn code(&self, device: &str) -> String {
        let now = self.clock.now();
        self.store()
            .pairing_create(device, 600_000, now)
            .expect("pairing code")
    }

    /// A credential for `device`, redeemed directly so a test can skip the pairing round trip.
    pub fn credential(&self, device: &str) -> String {
        let code = self.code(device);
        let now = self.clock.now();
        self.store()
            .pairing_redeem(&code, now)
            .expect("redeem")
            .expect("a paired device")
            .credential
    }

    pub fn cookie(&self, device: &str) -> String {
        cookie(&self.credential(device))
    }
}

/// The `Cookie` header value for a credential.
pub fn cookie(credential: &str) -> String {
    format!("__Host-dulynoted={credential}")
}

/// A GET from the default client address.
pub fn get(path: &str) -> Request<Body> {
    with_client(
        Request::builder()
            .method(Method::GET)
            .uri(path)
            .header(header::HOST, "notes.example")
            .body(Body::empty())
            .expect("request"),
        CLIENT,
    )
}

/// A JSON POST from the default client address, with an optional cookie.
pub fn post(path: &str, body: &str, cookie: Option<&str>) -> Request<Body> {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(header::HOST, "notes.example")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(cookie) = cookie {
        builder = builder.header(header::COOKIE, cookie);
    }
    with_client(
        builder.body(Body::from(body.to_owned())).expect("request"),
        CLIENT,
    )
}

/// The same request, built by hand, for the checks that are about headers.
pub fn raw(method: Method, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    with_client(
        builder.body(Body::from(body.to_vec())).expect("request"),
        CLIENT,
    )
}

pub fn with_client(mut request: Request<Body>, client: IpAddr) -> Request<Body> {
    request.extensions_mut().insert(ClientAddr(client));
    request
}

pub async fn send(fixture: &Fixture, request: Request<Body>) -> Response<Body> {
    fixture
        .router
        .clone()
        .oneshot(request)
        .await
        .expect("the router is infallible")
}

pub async fn text(response: Response<Body>) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("body");
    String::from_utf8_lossy(&bytes).into_owned()
}

pub async fn json(response: Response<Body>) -> serde_json::Value {
    serde_json::from_str(&text(response).await).expect("json body")
}

/// Every response, whatever its status, carries all of the contract's headers.
pub fn assert_security(response: &Response<Body>) {
    for (name, value) in SECURITY {
        assert_eq!(
            response
                .headers()
                .get(name)
                .and_then(|seen| seen.to_str().ok()),
            Some(value),
            "missing or wrong {name} on {}",
            response.status()
        );
    }
}

pub fn header(response: &Response<Body>, name: &str) -> Option<String> {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

pub fn content_type(response: &Response<Body>) -> Option<String> {
    header(response, "content-type")
}

pub fn set_cookies(response: &Response<Body>) -> Vec<String> {
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .into_iter()
        .filter_map(|value| value.to_str().ok().map(str::to_owned))
        .collect()
}

/// The credential out of a `Set-Cookie`.
pub fn credential_from(set_cookie: &str) -> String {
    let value = set_cookie.split(';').next().expect("a cookie pair").trim();
    value.split_once('=').expect("name=value").1.to_owned()
}

/// A sync request body with no operations, for the tests that only need the endpoint to run.
pub fn empty_sync(store: Option<&str>, after: i64) -> String {
    serde_json::json!({
        "store": store,
        "after": after,
        "ops": [],
    })
    .to_string()
}

pub fn status_of(response: &Response<Body>) -> StatusCode {
    response.status()
}
