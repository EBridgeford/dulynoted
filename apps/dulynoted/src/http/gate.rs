//! The gate every `/api/*` request passes, in the contract's fixed order.
//!
//! Holding the order in one extractor is what makes the statuses predictable: a cross-site request
//! is refused before its content type is looked at, a wrong content type before the size, and an
//! unauthenticated client learns nothing about whether its body would have parsed. The checks in
//! order are: cross-site (403), content type (415), body size (413), rate (429), authentication
//! (401), body shape (400). Anything the store cannot do is 500.
use std::net::{IpAddr, Ipv4Addr};

use axum::extract::{FromRequest, Request};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;

use super::errors;
use super::router::AppState;

/// The body cap: 2 MiB. Larger bodies are refused before they are read when `Content-Length` says
/// so, and while reading otherwise.
pub const BODY_LIMIT: usize = 2 * 1024 * 1024;

/// The request's client address. The socket shell inserts it; the tests insert it themselves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClientAddr(pub IpAddr);

/// The device name a request was authenticated as, for the access log. Handlers put it on the
/// response; the socket shell reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogDevice(pub Option<String>);

/// A body type that knows whether it needs a device cookie.
pub trait ApiBody: serde::de::DeserializeOwned + Send {
    /// True for the routes that require a paired device.
    const AUTHENTICATED: bool;
}

/// A request that passed the gate: the parsed body, the client address and the device it was
/// authenticated as.
pub struct Gated<T> {
    pub body: T,
    pub client: IpAddr,
    pub device: Option<String>,
    /// The credential the request presented, kept so a refreshed cookie can be re-sent.
    pub credential: Option<String>,
    /// True when the store rewrote the device's `last_seen`, so the cookie must be re-sent.
    pub refreshed: bool,
}

/// The cookie the page keeps its credential in. The `__Host-` prefix means the browser will only
/// accept it from this origin over HTTPS with `Path=/`.
pub const COOKIE_NAME: &str = "__Host-dulynoted";
const COOKIE_MAX_AGE: &str = "34560000";

impl<T: ApiBody> FromRequest<AppState> for Gated<T> {
    type Rejection = Response;

    async fn from_request(req: Request, state: &AppState) -> Result<Self, Response> {
        let (parts, body) = req.into_parts();
        let headers = parts.headers;
        let client = parts
            .extensions
            .get::<ClientAddr>()
            .map_or(IpAddr::V4(Ipv4Addr::LOCALHOST), |addr| addr.0);
        let state = state.clone();

        // A rejected status must never come from reading more of the request than the contract's
        // order demands, so every check below only looks at what the previous one left.
        if cross_site(&headers) {
            return Err(errors::json_error(
                StatusCode::FORBIDDEN,
                errors::CROSS_SITE,
            ));
        }
        if !is_json(&headers) {
            return Err(errors::json_error(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                errors::CONTENT_TYPE,
            ));
        }
        if declared_length(&headers).is_some_and(|length| length > BODY_LIMIT as u64) {
            return Err(errors::json_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                errors::TOO_LARGE,
            ));
        }
        let bytes = match axum::body::to_bytes(body, BODY_LIMIT).await {
            Ok(bytes) => bytes,
            Err(_) => {
                return Err(errors::json_error(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    errors::TOO_LARGE,
                ));
            }
        };

        // The rate checks come before authentication: a guessing client must be stopped before it
        // can make the service hash a credential.
        if T::AUTHENTICATED {
            let mut limiter = lock(&state);
            if let Err(retry) = limiter.failed_auth_blocked(client) {
                drop(limiter);
                return Err(errors::too_many(retry));
            }
        } else {
            let mut limiter = lock(&state);
            let attempt = limiter.pair_attempt(client);
            drop(limiter);
            if let Err(retry) = attempt {
                return Err(errors::too_many(retry));
            }
        }

        let (device, credential, refreshed) = if T::AUTHENTICATED {
            match authenticate(&state, &headers).await? {
                Some((device, credential, refreshed)) => {
                    (Some(device), Some(credential), refreshed)
                }
                None => {
                    lock(&state).failed_auth(client);
                    return Err(errors::json_error(
                        StatusCode::UNAUTHORIZED,
                        errors::UNAUTHORIZED,
                    ));
                }
            }
        } else {
            (None, None, false)
        };

        if let Some(device) = &device {
            let mut limiter = lock(&state);
            let request = limiter.device_request(device);
            drop(limiter);
            if let Err(retry) = request {
                return Err(errors::too_many(retry));
            }
        }

        // Only now, once the client is known and welcome, is the body interpreted. An unknown
        // field, a bad number or an unreadable document is 400 and nothing at all is applied.
        let body = match serde_json::from_slice::<T>(&bytes) {
            Ok(body) => body,
            Err(_) => {
                return Err(errors::json_error(StatusCode::BAD_REQUEST, errors::INVALID));
            }
        };
        Ok(Gated {
            body,
            client,
            device,
            credential,
            refreshed,
        })
    }
}

fn lock(state: &AppState) -> std::sync::MutexGuard<'_, super::limits::Limiter> {
    // A panic elsewhere while the limiter was borrowed cannot be allowed to turn every later
    // request into a panic: the counters are still usable.
    state
        .limits
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Verify the cookie against the store. `Ok(None)` means the credential is unknown or the device
/// was revoked; a store failure is 500.
async fn authenticate(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Option<(String, String, bool)>, Response> {
    let Some(credential) = cookie_value(headers) else {
        return Ok(None);
    };
    let now = (state.clock)();
    let stores = state.stores.clone();
    let presented = credential.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        stores.with(|store| store.device_verify(&presented, now))
    })
    .await;
    match outcome {
        Ok(Ok(Some(seen))) => Ok(Some((seen.device, credential, seen.refreshed))),
        Ok(Ok(None)) => Ok(None),
        Ok(Err(_)) | Err(_) => Err(errors::json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            errors::STORE,
        )),
    }
}

/// The cookie value, if it is exactly 64 lowercase hex characters. Anything else counts as no
/// cookie at all, so a malformed or truncated cookie is simply unauthenticated.
pub fn cookie_value(headers: &HeaderMap) -> Option<String> {
    for header in headers.get_all(header::COOKIE) {
        let Ok(text) = header.to_str() else {
            continue;
        };
        for pair in text.split(';') {
            let Some((name, value)) = pair.split_once('=') else {
                continue;
            };
            if name.trim() != COOKIE_NAME {
                continue;
            }
            if is_credential(value.trim()) {
                return Some(value.trim().to_owned());
            }
        }
    }
    None
}

fn is_credential(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The `Set-Cookie` for a freshly paired or refreshed device.
pub fn cookie_header(credential: &str) -> header::HeaderValue {
    let text = format!(
        "{COOKIE_NAME}={credential}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age={COOKIE_MAX_AGE}"
    );
    header::HeaderValue::from_str(&text).unwrap_or_else(|_| header::HeaderValue::from_static(""))
}

/// The `Set-Cookie` that drops the cookie on logout: same attributes, expired and empty.
pub fn cleared_cookie() -> header::HeaderValue {
    header::HeaderValue::from_static(
        "__Host-dulynoted=; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=0",
    )
}

/// `Sec-Fetch-Site` must be `same-origin` when present; an `Origin`, when present, must name the
/// same host and port as `Host`. This is what keeps another site's page from posting here with the
/// user's cookie.
fn cross_site(headers: &HeaderMap) -> bool {
    if let Some(site) = headers.get("sec-fetch-site")
        && site.as_bytes() != b"same-origin"
    {
        return true;
    }
    let Some(origin) = headers.get(header::ORIGIN) else {
        return false;
    };
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    let origin = origin.to_str().ok().and_then(authority);
    match (origin, host) {
        (Some(origin), Some(host)) => !origin.eq_ignore_ascii_case(host),
        _ => true,
    }
}

/// `https://example.com:443` -> `example.com:443`.
fn authority(origin: &str) -> Option<&str> {
    let (_, rest) = origin.split_once("://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    if authority.is_empty() {
        return None;
    }
    Some(authority)
}

fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .eq_ignore_ascii_case("application/json")
        })
        .unwrap_or(false)
}

fn declared_length(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok())
}

/// The device name a request was authenticated as, if any, for the access log.
pub fn device_label(response: &Response) -> Option<String> {
    response
        .extensions()
        .get::<LogDevice>()
        .and_then(|label| label.0.clone())
}
