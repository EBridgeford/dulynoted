//! The gate every `/api/*` request passes, in the contract's fixed order.
//!
//! Holding the order in one extractor is what makes the statuses predictable: a cross-site request
//! is refused before its content type is looked at, a wrong content type before the size, and an
//! unauthenticated client learns nothing about whether its body would have parsed. The checks in
//! order are: cross-site (403), content type (415), body size (413), rate (429), authentication
//! (401), body shape (400). Anything the store cannot do is 500.
//!
//! The rate checks that need nothing but the client address (the general bucket, the pairing peek
//! and the failed-authentication peek) run before the body is read, so a refused client cannot
//! make the service buffer its 2 MiB first.
use std::net::{IpAddr, Ipv4Addr};

use axum::extract::{FromRequest, Request};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;

use super::errors;
use super::router::AppState;

/// The body cap: 2 MiB. Larger bodies are refused before they are read when `Content-Length` says
/// so, and while reading otherwise.
pub const BODY_LIMIT: usize = 2 * 1024 * 1024;

/// The most credential cookies one request may carry. More than this is treated as no cookie at
/// all, so a header full of junk cannot make the service hash credentials without bound.
pub const MAX_COOKIES: usize = 4;

/// The request's client address. The socket shell inserts it; the tests insert it themselves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClientAddr(pub IpAddr);

/// The device name a request was authenticated as, for the access log. Handlers put it on the
/// response; the socket shell reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogDevice(pub Option<String>);

/// Marks a `429` produced by the general per-address bucket. Those refusals are counted into one
/// summary line instead of being logged one by one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RateLimited;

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

        // Every credential the request presents, so a stale cookie in front of a good one cannot
        // shadow it. The list is read before the body because the auth checks need only headers.
        let credentials = cookie_values(&headers);

        let refused = {
            let mut limiter = lock(&state);
            limiter.general(client)
        };
        if let Err(retry) = refused {
            return Err(general_refusal(retry));
        }

        if T::AUTHENTICATED {
            // Only a request that presented a credential can spend the failed-auth budget, so an
            // anonymous flood cannot lock the address's real devices out.
            if !credentials.is_empty() {
                let blocked = {
                    let mut limiter = lock(&state);
                    limiter.failed_auth_blocked(client)
                };
                if let Err(retry) = blocked {
                    return Err(errors::too_many(retry));
                }
            }
        } else {
            // A pairing attempt is checked here but spent only when the redeem fails.
            let blocked = {
                let mut limiter = lock(&state);
                limiter.pair_peek(client)
            };
            if let Err(retry) = blocked {
                return Err(errors::too_many(retry));
            }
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

        let (device, credential, refreshed) = if T::AUTHENTICATED {
            match authenticate(&state, &credentials).await? {
                Some((device, credential, refreshed)) => {
                    (Some(device), Some(credential), refreshed)
                }
                None => {
                    if !credentials.is_empty() {
                        lock(&state).failed_auth(client);
                    }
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
            let request = {
                let mut limiter = lock(&state);
                limiter.device_request(device)
            };
            if let Err(retry) = request {
                return Err(errors::too_many(retry));
            }
        }

        // Only now, once the client is known and welcome, is the body interpreted. An unknown
        // field, a bad number or an unreadable document is 400 and nothing at all is applied.
        let body = match serde_json::from_slice::<T>(&bytes) {
            Ok(body) => body,
            Err(_) => {
                if !T::AUTHENTICATED {
                    lock(&state).pair_spend(client);
                }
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

/// A `429` from the general bucket, marked so the socket shell summarizes instead of logging it.
fn general_refusal(retry: u64) -> Response {
    let mut response = errors::too_many(retry);
    response.extensions_mut().insert(RateLimited);
    response
}

/// Verify every credential the request presented against the store; the first that verifies wins.
/// `Ok(None)` means none is known or every device was revoked; a store failure is 500.
async fn authenticate(
    state: &AppState,
    credentials: &[String],
) -> Result<Option<(String, String, bool)>, Response> {
    if credentials.is_empty() {
        return Ok(None);
    }
    let candidates = credentials.to_vec();
    let now = (state.clock)();
    let stores = state.stores.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        stores.with(|store| {
            for candidate in &candidates {
                if let Some(seen) = store.device_verify(candidate, now)? {
                    return Ok(Some((candidate.clone(), seen.device, seen.refreshed)));
                }
            }
            Ok(None)
        })
    })
    .await;
    match outcome {
        Ok(Ok(Some((credential, device, refreshed)))) => Ok(Some((device, credential, refreshed))),
        Ok(Ok(None)) => Ok(None),
        Ok(Err(_)) | Err(_) => Err(errors::json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            errors::STORE,
        )),
    }
}

/// Every well-formed `__Host-dulynoted` value across all `Cookie` headers, in order. A value must
/// be exactly 64 lowercase hex characters; any other value under that name is ignored. More than
/// [`MAX_COOKIES`] candidates is treated as none, so a header full of junk costs nothing.
pub fn cookie_values(headers: &HeaderMap) -> Vec<String> {
    let mut values = Vec::new();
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
            let value = value.trim();
            if is_credential(value) {
                values.push(value.to_owned());
            }
        }
    }
    if values.len() > MAX_COOKIES {
        return Vec::new();
    }
    values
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

/// True when the response is a `429` from the general bucket, which is summarized in the log.
pub fn rate_limited(response: &Response) -> bool {
    response.extensions().get::<RateLimited>().is_some()
}
