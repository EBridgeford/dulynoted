//! The axum router: every route, the state it needs, and the small store-facing handlers.
//!
//! The handlers stay thin. The checks live in [`super::gate`], the wire shapes and the sync rules in
//! [`super::api`], so a handler only turns an extractor result into a body.
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::handler::Handler;
use axum::http::{StatusCode, header};
use axum::response::Response;
use axum::routing::{MethodRouter, get, post};
use dulynoted_store::{Location, Store};

use super::api;
use super::assets::{self, Assets};
use super::errors;
use super::gate::{self, ApiBody, Gated, LogDevice};
use super::limits::Limiter;

/// The rate table behind its lock. A panic elsewhere while it was borrowed must not poison it.
fn limits(state: &AppState) -> std::sync::MutexGuard<'_, Limiter> {
    state
        .limits
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// How many idle store connections the file pool keeps for reuse.
const IDLE_STORES: usize = 4;

/// The routes and their one accepted method, for `405` and its `Allow`.
const ROUTES: [(&str, &str); 13] = [
    ("/", "GET"),
    ("/app.js", "GET"),
    ("/core.js", "GET"),
    ("/style.css", "GET"),
    ("/sw.js", "GET"),
    ("/manifest.webmanifest", "GET"),
    ("/icon.svg", "GET"),
    ("/icon-180.png", "GET"),
    ("/robots.txt", "GET"),
    ("/healthz", "GET"),
    ("/api/pair", "POST"),
    ("/api/sync", "POST"),
    ("/api/logout", "POST"),
];

/// Something to run against a store connection.
pub struct Stores(Arc<Inner>);

struct Inner {
    source: Source,
    idle: Mutex<Vec<Store>>,
}

enum Source {
    File {
        path: PathBuf,
        node: Option<String>,
    },
    Shared(Arc<Mutex<Store>>),
    /// A pool that never works, so a test can see the 500 path without breaking SQLite.
    Unavailable,
}

impl Clone for Stores {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl Stores {
    /// A pool over the database at `location`. It opens (creating when it is the service's
    /// first start) once here so a bad database fails at startup, and the message names the
    /// path and where it came from.
    pub fn open_file(location: &Location, node: Option<&str>) -> Result<Self, String> {
        let path = location.path.clone();
        let store = Store::open(&path, node)
            .map_err(|error| format!("{}: {error}", location.describe()))?;
        Ok(Self(Arc::new(Inner {
            source: Source::File {
                path,
                node: node.map(str::to_owned),
            },
            idle: Mutex::new(vec![store]),
        })))
    }

    /// A pool over one in-memory (or otherwise externally owned) connection.
    pub fn shared(store: Arc<Mutex<Store>>) -> Self {
        Self(Arc::new(Inner {
            source: Source::Shared(store),
            idle: Mutex::new(Vec::new()),
        }))
    }

    pub fn memory(store: Store) -> Self {
        Self::shared(Arc::new(Mutex::new(store)))
    }

    /// Every store call fails: only a test wants this.
    pub fn unavailable() -> Self {
        Self(Arc::new(Inner {
            source: Source::Unavailable,
            idle: Mutex::new(Vec::new()),
        }))
    }

    /// Run `f` on a connection, reusing an idle one when there is one.
    pub fn with<T>(
        &self,
        f: impl FnOnce(&mut Store) -> Result<T, dulynoted_store::Error>,
    ) -> Result<T, String> {
        match &self.0.source {
            Source::Unavailable => Err("the store is unavailable".to_owned()),
            Source::Shared(store) => {
                let mut store = store
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                f(&mut store).map_err(|error| error.to_string())
            }
            Source::File { path, node } => {
                let mut idle = self
                    .0
                    .idle
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let mut store = match idle.pop() {
                    Some(store) => store,
                    None => {
                        Store::open(path, node.as_deref()).map_err(|error| error.to_string())?
                    }
                };
                let outcome = f(&mut store).map_err(|error| error.to_string());
                if idle.len() < IDLE_STORES {
                    idle.push(store);
                }
                outcome
            }
        }
    }
}

/// Everything a handler needs. One value per process, cloned per connection.
#[derive(Clone)]
pub struct AppState {
    pub(crate) stores: Stores,
    pub(crate) limits: Arc<Mutex<Limiter>>,
    pub(crate) assets: Arc<Assets>,
    pub(crate) clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl AppState {
    pub fn new(stores: Stores, clock: Arc<dyn Fn() -> i64 + Send + Sync>) -> Self {
        Self {
            stores,
            limits: Arc::new(Mutex::new(Limiter::new(Arc::clone(&clock)))),
            assets: Arc::new(Assets::new()),
            clock,
        }
    }

    pub fn stores(&self) -> &Stores {
        &self.stores
    }
}

/// Every route, with the fixed error bodies and the security headers layered on top.
pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get_only(page))
        .route("/app.js", get_only(app_js))
        .route("/core.js", get_only(core_js))
        .route("/style.css", get_only(style_css))
        .route("/sw.js", get_only(service_worker))
        .route("/manifest.webmanifest", get_only(manifest))
        .route("/icon.svg", get_only(icon_svg))
        .route("/icon-180.png", get_only(icon_png))
        .route("/robots.txt", get_only(robots))
        .route("/healthz", get_only(health))
        .route("/api/pair", post_only(pair))
        .route("/api/sync", post_only(sync))
        .route("/api/logout", post_only(logout))
        .fallback(route_fallback)
        .layer(axum::middleware::map_response(security_headers))
        .layer(DefaultBodyLimit::disable())
        .with_state(state)
}

/// One handler for GET, with the router's own answer for every other method.
fn get_only<H, T>(handler: H) -> MethodRouter<AppState>
where
    H: Handler<T, AppState>,
    T: 'static,
{
    get(handler).fallback(route_fallback)
}

fn post_only<H, T>(handler: H) -> MethodRouter<AppState>
where
    H: Handler<T, AppState>,
    T: 'static,
{
    post(handler).fallback(route_fallback)
}

/// `404` for an unknown path and `405` for a known path with another method.
pub async fn route_fallback(request: Request) -> Response {
    match allow_for(request.uri().path()) {
        Some(allow) => errors::method_not_allowed(allow),
        None => errors::json_error(StatusCode::NOT_FOUND, errors::NOT_FOUND),
    }
}

fn allow_for(path: &str) -> Option<&'static str> {
    ROUTES
        .iter()
        .find(|(route, _)| *route == path)
        .map(|(_, allow)| *allow)
}

async fn security_headers(response: Response) -> Response {
    errors::with_security_headers(response)
}

/* ---------- static ---------- */

async fn page(State(state): State<AppState>) -> Response {
    errors::static_response(assets::HTML, state.assets.document().to_owned())
}

async fn app_js() -> Response {
    errors::static_response(assets::JAVASCRIPT, assets::APP_JS)
}

async fn core_js() -> Response {
    errors::static_response(assets::JAVASCRIPT, assets::CORE_JS)
}

async fn style_css() -> Response {
    errors::static_response(assets::CSS, assets::STYLE_CSS)
}

async fn service_worker(State(state): State<AppState>) -> Response {
    errors::static_response(assets::JAVASCRIPT, state.assets.sw().to_owned())
}

async fn manifest() -> Response {
    errors::static_response(assets::MANIFEST_JSON, assets::MANIFEST)
}

async fn icon_svg() -> Response {
    errors::static_response(assets::SVG, assets::ICON_SVG)
}

async fn icon_png() -> Response {
    errors::static_response(assets::PNG, assets::ICON_PNG)
}

async fn robots() -> Response {
    errors::static_response(assets::TEXT, assets::ROBOTS_TXT)
}

async fn health() -> Response {
    errors::static_response(assets::TEXT, "ok")
}

/* ---------- api ---------- */

impl ApiBody for api::PairRequest {
    const AUTHENTICATED: bool = false;
}

impl ApiBody for api::SyncRequest {
    const AUTHENTICATED: bool = true;
}

impl ApiBody for api::LogoutRequest {
    const AUTHENTICATED: bool = true;
}

async fn pair(State(state): State<AppState>, gated: Gated<api::PairRequest>) -> Response {
    let now = (state.clock)();
    let stores = state.stores.clone();
    let code = gated.body.code;
    let outcome =
        tokio::task::spawn_blocking(move || stores.with(|store| store.pairing_redeem(&code, now)))
            .await;
    match outcome {
        Ok(Ok(Some(paired))) => {
            let body = serde_json::json!({ "device": paired.device });
            let mut response = errors::json(StatusCode::OK, &body);
            response
                .headers_mut()
                .insert(header::SET_COOKIE, gate::cookie_header(&paired.credential));
            response
                .extensions_mut()
                .insert(LogDevice(Some(paired.device.clone())));
            response
        }
        // Unknown, expired and malformed codes are indistinguishable on purpose. Only a failed
        // redeem spends the pairing budget, so a correct code always gets its attempt.
        Ok(Ok(None)) => {
            limits(&state).pair_spend(gated.client);
            errors::json_error(StatusCode::FORBIDDEN, errors::PAIR)
        }
        Ok(Err(_)) | Err(_) => store_failed(),
    }
}

async fn sync(State(state): State<AppState>, gated: Gated<api::SyncRequest>) -> Response {
    let (Some(device), Some(credential)) = (gated.device.clone(), gated.credential.clone()) else {
        return errors::json_error(StatusCode::UNAUTHORIZED, errors::UNAUTHORIZED);
    };
    let ops = match gated.body.validate() {
        Ok(ops) => ops,
        Err(_) => return errors::json_error(StatusCode::BAD_REQUEST, errors::INVALID),
    };
    let now = (state.clock)();
    let stores = state.stores.clone();
    let request = gated.body;
    let task_device = device.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        stores.with(
            |store| match api::apply_sync(store, &task_device, &request, &ops, now) {
                Ok(reply) => Ok(Some(reply)),
                Err(api::SyncFailure::Full) => Ok(None),
                Err(api::SyncFailure::Store(error)) => Err(error),
            },
        )
    })
    .await;
    match outcome {
        // The store is full: nothing of this batch was applied.
        Ok(Ok(None)) => errors::json_error(StatusCode::INSUFFICIENT_STORAGE, errors::FULL),
        Ok(Ok(Some(reply))) => {
            let mut response = errors::json(StatusCode::OK, &reply);
            if gated.refreshed {
                response
                    .headers_mut()
                    .insert(header::SET_COOKIE, gate::cookie_header(&credential));
            }
            response.extensions_mut().insert(LogDevice(Some(device)));
            response
        }
        Ok(Err(_)) | Err(_) => store_failed(),
    }
}

async fn logout(State(state): State<AppState>, gated: Gated<api::LogoutRequest>) -> Response {
    let Some(device) = gated.device.clone() else {
        return errors::json_error(StatusCode::UNAUTHORIZED, errors::UNAUTHORIZED);
    };
    let stores = state.stores.clone();
    let task_device = device.clone();
    let outcome =
        tokio::task::spawn_blocking(move || stores.with(|store| store.device_revoke(&task_device)))
            .await;
    match outcome {
        Ok(Ok(_)) => {
            let body = serde_json::json!({ "ok": true });
            let mut response = errors::json(StatusCode::OK, &body);
            response
                .headers_mut()
                .insert(header::SET_COOKIE, gate::cleared_cookie());
            response.extensions_mut().insert(LogDevice(Some(device)));
            response
        }
        Ok(Err(_)) | Err(_) => store_failed(),
    }
}

fn store_failed() -> Response {
    errors::json_error(StatusCode::INTERNAL_SERVER_ERROR, errors::STORE)
}
