//! The socket shell around the router: a hand-written accept loop, because the PROXY header, the
//! connection cap and the deadlines all live below HTTP.
//!
//! HTTP/1.1 only. No HTTP/2, no upgrades, no `Server` header. A connection that cannot say who it
//! is, or cannot finish a request in time, is closed rather than left to occupy a worker.
use std::collections::HashMap;
use std::convert::Infallible;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{StatusCode, header};
use axum::response::Response;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinHandle;
use tower::ServiceExt;

use super::errors;
use super::gate::{self, ClientAddr};
use super::proxy;
use super::router::AppState;

/// How long in-flight requests get after SIGINT/SIGTERM before the process returns.
const GRACE: Duration = Duration::from_secs(5);
/// The reading buffer for a PROXY header, and the cap on how much is read for one.
const PROXY_READ: usize = 512;
/// The HTTP read buffer hyper keeps: small enough that 256 connections cannot hold megabytes.
const HTTP_BUFFER: usize = 16 * 1024;
/// The most request headers accepted, so a header flood is a 431 rather than memory.
const MAX_HEADERS: usize = 64;

/// Everything the shell needs that a test may want to shorten or replace.
#[derive(Clone)]
pub struct ServerConfig {
    pub addr: SocketAddr,
    pub proxy_protocol: bool,
    pub header_timeout: Duration,
    pub request_timeout: Duration,
    pub idle_timeout: Duration,
    pub proxy_timeout: Duration,
    pub max_connections: usize,
    /// Concurrent connections one client address may hold, counted after the PROXY header is
    /// parsed. Only enforced with `--proxy-protocol`: without it every visitor is one address.
    pub max_connections_per_address: usize,
    pub body_limit: usize,
    /// One line per request, for stderr in production and a buffer in tests.
    pub log: Arc<dyn Fn(&str) + Send + Sync>,
}

impl ServerConfig {
    /// The production shape: 256 connections (16 per address through the tunnel), 10 s to send
    /// headers, 30 s per request, 60 s idle.
    pub fn new(addr: SocketAddr) -> Self {
        Self {
            addr,
            proxy_protocol: false,
            header_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(30),
            idle_timeout: Duration::from_secs(60),
            proxy_timeout: Duration::from_secs(5),
            max_connections: 256,
            max_connections_per_address: 16,
            body_limit: gate::BODY_LIMIT,
            log: Arc::new(|line: &str| eprintln!("{line}")),
        }
    }

    pub fn with_proxy_protocol(mut self, proxy_protocol: bool) -> Self {
        self.proxy_protocol = proxy_protocol;
        self
    }

    pub fn with_log(mut self, log: Arc<dyn Fn(&str) + Send + Sync>) -> Self {
        self.log = log;
        self
    }
}

/// A listening server. Dropping it (or [`Running::stop`]) tells the accept loop to stop.
pub struct Running {
    addr: SocketAddr,
    shutdown: Option<watch::Sender<bool>>,
    task: Option<JoinHandle<()>>,
}

impl Running {
    /// The address actually bound, which is how a test learns the ephemeral port.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Stop accepting, let the current request finish, then return.
    pub async fn stop(mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            tell(shutdown);
        }
        if let Some(task) = self.task.take() {
            drop(task.await);
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            tell(shutdown);
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Ask every connection and the accept loop to stop. They may all be gone already.
fn tell(shutdown: watch::Sender<bool>) {
    if shutdown.send(true).is_err() {
        // Nobody is listening any more; there is nothing to tell.
    }
}

/// The concurrent connections one client address holds, so one address cannot take every slot.
#[derive(Default)]
struct Connections {
    counts: Mutex<HashMap<IpAddr, usize>>,
}

impl Connections {
    /// Take a slot for `address`, or `None` at the cap.
    fn enter(self: &Arc<Self>, address: IpAddr, cap: usize) -> Option<Slot> {
        let mut counts = self
            .counts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let held = counts.entry(address).or_insert(0);
        if *held >= cap {
            return None;
        }
        *held += 1;
        Some(Slot {
            connections: Arc::clone(self),
            address,
        })
    }
}

/// One taken slot; dropping it gives the slot back.
struct Slot {
    connections: Arc<Connections>,
    address: IpAddr,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut counts = self
            .connections
            .counts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(held) = counts.get_mut(&self.address) {
            *held = held.saturating_sub(1);
            if *held == 0 {
                counts.remove(&self.address);
            }
        }
    }
}

/// The rate table behind its lock; a panic elsewhere must not poison it.
fn limits(state: &AppState) -> std::sync::MutexGuard<'_, super::limits::Limiter> {
    state
        .limits
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Count a connection refused at a cap, and log the summary line when one is due.
fn note_drop(state: &AppState, config: &ServerConfig) {
    let line = limits(state).note_connection_dropped();
    if let Some(line) = line {
        (config.log)(&line);
    }
}

/// True for the API routes whose checks live in the gate; the gate runs the general bucket for
/// them so the contract's 403, 415, 413, 429 order holds.
fn gated_route(method: &axum::http::Method, path: &str) -> bool {
    *method == axum::http::Method::POST && matches!(path, "/api/pair" | "/api/sync" | "/api/logout")
}

/// Bind and start accepting. Only a loopback address is accepted: the public side is the tunnel.
pub async fn start(state: AppState, config: ServerConfig) -> Result<Running, String> {
    if !config.addr.ip().is_loopback() {
        return Err(format!(
            "refusing to serve on {}: only a loopback address is allowed",
            config.addr.ip()
        ));
    }
    let config = Arc::new(config);
    let listener = TcpListener::bind(config.addr)
        .await
        .map_err(|error| format!("cannot listen on {}: {error}", config.addr))?;
    let addr = listener
        .local_addr()
        .map_err(|error| format!("cannot read the bound address: {error}"))?;
    let router = super::router(state.clone());
    let permits = Arc::new(Semaphore::new(config.max_connections));
    let connections = Arc::new(Connections::default());
    let (shutdown, _) = watch::channel(false);
    let task = tokio::spawn(accept_loop(
        listener,
        router,
        state,
        Arc::clone(&config),
        Arc::clone(&permits),
        connections,
        shutdown.subscribe(),
    ));
    Ok(Running {
        addr,
        shutdown: Some(shutdown),
        task: Some(task),
    })
}

async fn accept_loop(
    listener: TcpListener,
    router: Router,
    state: AppState,
    config: Arc<ServerConfig>,
    permits: Arc<Semaphore>,
    connections: Arc<Connections>,
    mut shutdown: watch::Receiver<bool>,
) {
    loop {
        let accepted = tokio::select! {
            // A dropped sender means the same thing as a closed flag.
            _ = shutdown.changed() => break,
            accepted = listener.accept() => accepted,
        };
        let (stream, peer) = match accepted {
            Ok(accepted) => accepted,
            Err(_) => continue,
        };
        // At the cap the connection is accepted and dropped at once: no unauthenticated client may
        // make the next visitor wait for a slot. The drop is counted into the summary line, not
        // logged per connection.
        let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
            drop(stream);
            note_drop(&state, &config);
            continue;
        };
        let router = router.clone();
        let config = Arc::clone(&config);
        let state = state.clone();
        let connections = Arc::clone(&connections);
        let shutdown = shutdown.clone();
        tokio::spawn(async move {
            serve_connection(stream, peer, router, state, config, connections, shutdown).await;
            drop(permit);
        });
    }
    // Wait for the connections in flight, but not forever.
    let wanted = u32::try_from(config.max_connections).unwrap_or(u32::MAX);
    drop(tokio::time::timeout(GRACE, Arc::clone(&permits).acquire_many_owned(wanted)).await);
}

async fn serve_connection(
    mut stream: TcpStream,
    peer: SocketAddr,
    router: Router,
    state: AppState,
    config: Arc<ServerConfig>,
    connections: Arc<Connections>,
    mut shutdown: watch::Receiver<bool>,
) {
    drop(stream.set_nodelay(true));
    let (client, prefix) = if config.proxy_protocol {
        match read_proxy(&mut stream, peer.ip(), config.proxy_timeout).await {
            Some(read) => read,
            None => return,
        }
    } else {
        (peer.ip(), Vec::new())
    };
    // The per-address cap is only meaningful once the header names the visitor: without the
    // PROXY protocol every connection shares the loopback address.
    let _address_slot = if config.proxy_protocol {
        match connections.enter(client, config.max_connections_per_address) {
            Some(slot) => Some(slot),
            None => {
                // Over this address's cap: answer a well-formed refusal, then close.
                let bytes = errors::raw_json_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    errors::CONNECTIONS,
                    Some(5),
                );
                drop(stream.write_all(&bytes).await);
                drop(stream.flush().await);
                note_drop(&state, &config);
                return;
            }
        }
    } else {
        None
    };
    let io = Prefixed {
        prefix,
        offset: 0,
        inner: stream,
    };
    let activity = Arc::new(AtomicU64::new(0));
    let base = tokio::time::Instant::now();
    let service = {
        let router = router.clone();
        let state = state.clone();
        let config = Arc::clone(&config);
        let activity = Arc::clone(&activity);
        service_fn(move |request: Request<Incoming>| {
            let router = router.clone();
            let state = state.clone();
            let config = Arc::clone(&config);
            let activity = Arc::clone(&activity);
            async move {
                let response =
                    serve_request(request, router, state, config, client, activity, base).await;
                Ok::<Response<Body>, Infallible>(response)
            }
        })
    };
    let mut builder = http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(config.header_timeout)
        .keep_alive(true)
        .half_close(false)
        .max_buf_size(HTTP_BUFFER)
        .max_headers(MAX_HEADERS);
    let connection = builder.serve_connection(TokioIo::new(io), service);
    tokio::pin!(connection);
    // Keep-alive connections are closed once they have been quiet for the idle window. The stamp
    // is the end of the last request, so a busy connection is never cut and a quiet one closes
    // promptly.
    loop {
        let seen = activity.load(Ordering::Relaxed);
        let quiet = Duration::from_millis(seen);
        let wait = config.idle_timeout.saturating_sub(quiet);
        let idle = tokio::time::sleep(wait.max(Duration::from_millis(1)));
        tokio::pin!(idle);
        tokio::select! {
            result = &mut connection => {
                // A client that vanished mid-request is an ordinary disconnect, not a failure
                // worth a log line of its own.
                drop(result);
                break;
            }
            _ = &mut idle => {
                if activity.load(Ordering::Relaxed) == seen {
                    break;
                }
            }
            changed = shutdown.changed() => {
                // Finish what is already being written, then close: an idle keep-alive
                // connection must not hold the process open for the whole grace period.
                if changed.is_err() || *shutdown.borrow() {
                    connection.as_mut().graceful_shutdown();
                }
                drop((&mut connection).await);
                break;
            }
        }
    }
}

/// One request: a size guard before the router, an overall deadline around it, then the log line.
async fn serve_request(
    request: Request<Incoming>,
    router: Router,
    state: AppState,
    config: Arc<ServerConfig>,
    client: IpAddr,
    activity: Arc<AtomicU64>,
    base: tokio::time::Instant,
) -> Response<Body> {
    mark(&activity, base);
    let method = request.method().clone();
    let uri_path = request.uri().path();
    let path = log_path(uri_path);
    // An API request is the gate's to refuse so its status order holds (a cross-site request with
    // a huge declared body is 403, not 413). Everything else answers without reading a body, so
    // there is nothing to gain by accepting a large one.
    if !uri_path.starts_with("/api/")
        && let Some(length) = declared_length(&request)
        && length > config.body_limit as u64
    {
        let response = errors::with_security_headers(errors::json_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            errors::TOO_LARGE,
        ));
        write_log(&config, &method, &path, response.status(), None, client);
        mark(&activity, base);
        return response;
    }
    // The general bucket covers every request. The three gated API routes are left to the gate so
    // 403, 415 and 413 still come before their 429; everything else is checked here, before the
    // router or a body is touched.
    if !gated_route(&method, uri_path) {
        let refusal = limits(&state).general(client);
        if let Err(retry) = refusal {
            let response = errors::with_security_headers(errors::too_many(retry));
            let line = limits(&state).note_rate_limited(client);
            if let Some(line) = line {
                (config.log)(&line);
            }
            mark(&activity, base);
            return response;
        }
    }
    let mut request = request.map(Body::new);
    request.extensions_mut().insert(ClientAddr(client));
    let response = match tokio::time::timeout(config.request_timeout, router.oneshot(request)).await
    {
        Ok(Ok(response)) => response,
        Ok(Err(never)) => match never {},
        Err(_) => errors::with_security_headers(errors::json_error(
            StatusCode::REQUEST_TIMEOUT,
            errors::TIMEOUT,
        )),
    };
    if gate::rate_limited(&response) {
        // A general-bucket refusal is not logged per request: a flood must not fill the log.
        let line = limits(&state).note_rate_limited(client);
        if let Some(line) = line {
            (config.log)(&line);
        }
    } else {
        let device = gate::device_label(&response);
        write_log(
            &config,
            &method,
            &path,
            response.status(),
            device.as_deref(),
            client,
        );
    }
    mark(&activity, base);
    response
}

/// Record when the last request touched this connection, in milliseconds since it was accepted.
fn mark(activity: &AtomicU64, base: tokio::time::Instant) {
    let millis = u64::try_from(base.elapsed().as_millis()).unwrap_or(u64::MAX);
    activity.store(millis, Ordering::Relaxed);
}
fn declared_length(request: &Request<Incoming>) -> Option<u64> {
    request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok())
}

/// One line per request: method, path without query and never over 200 bytes, status, device, ip.
fn write_log(
    config: &ServerConfig,
    method: &axum::http::Method,
    path: &str,
    status: StatusCode,
    device: Option<&str>,
    client: IpAddr,
) {
    (config.log)(&format!(
        "{} {} {} device={} ip={client}",
        method.as_str(),
        path,
        status.as_u16(),
        device.unwrap_or("-")
    ));
}

fn log_path(path: &str) -> String {
    if path.len() > 200 || path.chars().any(char::is_control) {
        "/...".to_owned()
    } else {
        path.to_owned()
    }
}

/// Read the PROXY header, returning the client address and the bytes that belong to HTTP.
async fn read_proxy(
    stream: &mut TcpStream,
    peer: IpAddr,
    deadline: Duration,
) -> Option<(IpAddr, Vec<u8>)> {
    let read = tokio::time::timeout(deadline, async {
        let mut buffer = Vec::new();
        loop {
            match proxy::parse(&buffer) {
                Ok(parsed) => {
                    let source = parsed.source.unwrap_or(peer);
                    return Some((source, buffer[parsed.consumed..].to_vec()));
                }
                Err(proxy::Error::NeedMore) => {}
                Err(proxy::Error::Invalid) => return None,
            }
            let mut chunk = [0u8; PROXY_READ];
            let taken = stream.read(&mut chunk).await.ok()?;
            if taken == 0 {
                return None;
            }
            buffer.extend_from_slice(&chunk[..taken]);
            if buffer.len() > proxy::V2_MAX_BODY + 16 {
                return None;
            }
        }
    })
    .await;
    read.ok().flatten()
}

/// The stream with the bytes that followed the PROXY header put back in front of it.
struct Prefixed<T> {
    prefix: Vec<u8>,
    offset: usize,
    inner: T,
}

impl<T: AsyncRead + Unpin> AsyncRead for Prefixed<T> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.offset < this.prefix.len() {
            let rest = &this.prefix[this.offset..];
            let take = rest.len().min(buf.remaining());
            buf.put_slice(&rest[..take]);
            this.offset += take;
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut this.inner).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Prefixed<T> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, data)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}
