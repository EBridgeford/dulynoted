//! Response construction in one place: the fixed JSON error bodies, the security headers every
//! response carries, and the static-content helper.
//!
//! Everything the client sees that is not a route's own body comes from here, so a status can
//! never ship without the headers the contract requires.
use axum::body::Body;
use axum::http::StatusCode;
use axum::http::header::{self, ALLOW, HeaderValue};
use axum::response::Response;

/// The exact policy the contract fixes. Inline script and style are impossible by design.
pub const CONTENT_SECURITY_POLICY: &str = concat!(
    "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; ",
    "connect-src 'self'; manifest-src 'self'; worker-src 'self'; base-uri 'none'; ",
    "form-action 'none'; frame-ancestors 'none'",
);

const SECURITY_HEADERS: [(&str, &str); 8] = [
    ("content-security-policy", CONTENT_SECURITY_POLICY),
    ("x-content-type-options", "nosniff"),
    ("referrer-policy", "no-referrer"),
    ("x-frame-options", "DENY"),
    ("cross-origin-opener-policy", "same-origin"),
    ("cross-origin-resource-policy", "same-origin"),
    ("x-robots-tag", "noindex, nofollow"),
    ("strict-transport-security", "max-age=31536000"),
];

pub const CROSS_SITE: &str = "cross-site request";
pub const CONTENT_TYPE: &str = "expected application/json";
pub const TOO_LARGE: &str = "request body too large";
pub const RATE: &str = "too many requests";
pub const UNAUTHORIZED: &str = "not paired";
pub const INVALID: &str = "invalid request";
pub const STORE: &str = "store failed";
pub const NOT_FOUND: &str = "not found";
pub const METHOD: &str = "method not allowed";
pub const PAIR: &str = "invalid or expired code";
pub const TIMEOUT: &str = "request timed out";
pub const FULL: &str = "store full";
pub const CONNECTIONS: &str = "too many connections";

/// Attach every security header. The only place the list is applied, for router responses and for
/// the responses the socket shell makes itself (408, a pre-emptive 413).
pub fn with_security_headers(mut response: Response) -> Response {
    for (name, value) in SECURITY_HEADERS {
        let name = header::HeaderName::from_static(name);
        if let Ok(value) = HeaderValue::from_str(value) {
            response.headers_mut().insert(name, value);
        }
    }
    response
}

/// A fixed JSON error body. The message is one of the constants above, never request text.
pub fn json_error(status: StatusCode, message: &'static str) -> Response {
    debug_assert!(
        !message.contains('"') && !message.contains('\\'),
        "an error sentence must not need escaping"
    );
    let body = format!("{{\"error\":\"{message}\"}}");
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// A `429` with how long the client should wait before trying again.
pub fn too_many(retry_after: u64) -> Response {
    let mut response = json_error(StatusCode::TOO_MANY_REQUESTS, RATE);
    if let Ok(value) = HeaderValue::from_str(&retry_after.to_string()) {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

/// A `405` with the methods the route accepts.
pub fn method_not_allowed(allow: &'static str) -> Response {
    let mut response = json_error(StatusCode::METHOD_NOT_ALLOWED, METHOD);
    if let Ok(value) = HeaderValue::from_str(allow) {
        response.headers_mut().insert(ALLOW, value);
    }
    response
}

/// A complete HTTP/1.1 response as bytes, for a refusal written straight to the socket before
/// hyper speaks: the per-address connection cap. It carries the same headers as every other
/// response and always closes the connection.
pub fn raw_json_error(
    status: StatusCode,
    message: &'static str,
    retry_after: Option<u64>,
) -> Vec<u8> {
    let body = format!("{{\"error\":\"{message}\"}}");
    let mut out = format!(
        "HTTP/1.1 {} {}\r\n",
        status.as_u16(),
        status.canonical_reason().unwrap_or("")
    );
    out.push_str("content-type: application/json\r\ncache-control: no-store\r\n");
    if let Some(retry) = retry_after {
        out.push_str(&format!("retry-after: {retry}\r\n"));
    }
    for (name, value) in SECURITY_HEADERS {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str(&format!(
        "content-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    ));
    out.push_str(&body);
    out.into_bytes()
}

/// A serialised JSON document, for the successful API answers.
pub fn json<T: serde::Serialize>(status: StatusCode, value: &T) -> Response {
    let body = serde_json::to_vec(value).unwrap_or_default();
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// One of the embedded files. Static content is revalidated on every load so a deploy is visible
/// at once; the service worker is what makes it work offline.
pub fn static_response(content_type: &'static str, body: impl Into<Body>) -> Response {
    let mut response = Response::new(body.into());
    *response.status_mut() = StatusCode::OK;
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}
