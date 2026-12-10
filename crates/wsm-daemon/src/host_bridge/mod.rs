//! Host bridge: the HTTP services macOS uses to reach host files (replaces the old
//! `scripts/orchard-host-bridge.py` WSL script and runs inside `wsmd` on Windows and Linux).
//!
//! - Drops server (default `:47905`): `GET /<token>/to-macos/<name>`, `PUT /<token>/from-macos/<name>`,
//!   `GET /<token>/host-ports`.
//! - WebDAV server (default `:47906`): RFC 4918 class 1 + 2 subset that macOS Finder
//!   (`webdavfs`, `NetFSMountURLSync`) needs, rooted at `/<token>/Host/`, exposing the virtual roots
//!   from [`wsm_integration::path_bridge::bridge_roots`]. The root list is re-read on every
//!   top-level listing and at most [`ROOTS_TTL`] apart otherwise, so drives plugged in or mapped
//!   after `wsmd` started (USB sticks, `net use`) appear without a restart.
//! - Every filesystem access is confined to the root a request maps to: symlinks and junctions
//!   that resolve outside it are neither served, listed, copied from, nor written through.
//!
//! Both bind loopback by default; QEMU user networking reaches them from the guest as `10.0.2.2`.
//! Every request must carry a secret as its first path segment, and the `Host` header must name a
//! loopback / QEMU gateway address (blocks DNS rebinding from host web pages). The drops server
//! (which also runs host programs through interop) takes only the raw bridge token; the WebDAV
//! server takes only [`webdav_secret`] of it, because the WebDAV URL is the macOS mount source
//! and `mount` shows it to every local macOS user.
//!
//! The WebDAV subset is implemented directly on hyper 1.x (already in the dependency tree through
//! reqwest) rather than with a generic WebDAV crate: the bridge needs per-request policy that cuts
//! across a generic filesystem abstraction (virtual root listing, root delete/move protection,
//! read-only roots, Finder litter kept in memory, Windows path hardening), and this is a port of
//! the request handling already proven against Finder in the Python bridge.

mod drops;
mod changes;
mod interop;
mod litter;
mod ports;
mod webdav;

#[cfg(test)]
mod tests;

use std::convert::Infallible;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use http_body_util::{BodyExt, Empty, Full, combinators::BoxBody};
use hyper::body::Incoming;
use hyper::header::{CONTENT_LENGTH, HOST};
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinSet;
use wsm_core::{DaemonConfig, HostOs, SharedFolderConfig};
use wsm_integration::path_bridge::{BridgeRoot, bridge_roots};

pub use wsm_integration::agent::webdav_secret;

/// Default drops (drag and drop staging + host port discovery) port.
pub const DEFAULT_DROPS_PORT: u16 = 47905;
/// Default WebDAV (host drives) port.
pub const DEFAULT_WEBDAV_PORT: u16 = 47906;

/// Host header values (port ignored) the bridge answers to.
const ALLOWED_HOSTS: [&str; 4] = ["127.0.0.1", "localhost", "10.0.2.2", "[::1]"];

/// How long a computed root list is reused before [`RootsProvider`] is consulted again.
/// Top-level `PROPFIND`s (Finder opening `/Volumes/Host`) always refresh immediately.
pub const ROOTS_TTL: Duration = Duration::from_secs(2);

/// Recomputes the virtual roots on demand (drive letters can appear and disappear while the
/// daemon runs). Must be cheap: it runs on request paths at most once per [`ROOTS_TTL`].
#[derive(Clone)]
pub struct RootsProvider(Arc<dyn Fn() -> Vec<BridgeRoot> + Send + Sync>);

impl RootsProvider {
    pub fn new(f: impl Fn() -> Vec<BridgeRoot> + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }
}

impl std::fmt::Debug for RootsProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RootsProvider(..)")
    }
}

/// Configuration of the host bridge servers.
#[derive(Debug, Clone)]
pub struct HostBridgeConfig {
    /// Listen address for both servers (loopback by default; never expose host drives on the LAN).
    pub bind: IpAddr,
    /// Drops server port (0 = ephemeral).
    pub drops_port: u16,
    /// WebDAV server port (0 = ephemeral).
    pub webdav_port: u16,
    /// Shared secret; every request path must start with `/<token>/`.
    pub token: String,
    /// Virtual roots under `/<token>/Host/` (the initial list when `roots_provider` is set).
    pub roots: Vec<BridgeRoot>,
    /// When set, `roots` is refreshed from this provider (see [`ROOTS_TTL`]).
    pub roots_provider: Option<RootsProvider>,
    /// Drops directory holding `to-macos/` and `from-macos/`.
    pub drops_dir: PathBuf,
    /// Allow macOS to run host programs through `POST /<token>/interop/exec` (WSL interop).
    pub interop: bool,
    /// Extra host ports never reported by `/host-ports` (on top of every Orchard instance's
    /// port block, see `ports::is_orchard_port`). Use [`HostBridgeConfig::exclude_daemon_ports`].
    pub excluded_ports: Vec<u16>,
}

impl HostBridgeConfig {
    /// Defaults: `127.0.0.1`, ports 47905/47906.
    pub fn new(token: impl Into<String>, roots: Vec<BridgeRoot>, drops_dir: PathBuf) -> Self {
        Self {
            bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
            drops_port: DEFAULT_DROPS_PORT,
            webdav_port: DEFAULT_WEBDAV_PORT,
            token: token.into(),
            roots,
            roots_provider: None,
            drops_dir,
            interop: false,
            excluded_ports: Vec::new(),
        }
    }

    /// Never report the running daemon's own ports (control, guest agent, QMP, VNC, WebDriver,
    /// bridge) to macOS, even when they were moved outside the default instance blocks.
    pub fn exclude_daemon_ports(&mut self, d: &DaemonConfig) {
        self.excluded_ports.extend(
            [&d.control_addr, &d.guest_agent_addr, &d.qmp_addr, &d.vnc_addr]
                .into_iter()
                .filter_map(|a| ports::addr_port(a)),
        );
        self.excluded_ports
            .extend([d.webdriver_port, d.bridge_drops_port, d.bridge_webdav_port]);
    }

    /// Defaults for this machine: roots from [`bridge_roots`] for the running host OS plus
    /// `shares` (re-enumerated while running, so new drive letters appear), drops under
    /// `wsm_core::default_data_dir()/drops`.
    pub fn for_this_host(token: impl Into<String>, shares: &[SharedFolderConfig]) -> Self {
        let host_os = if cfg!(windows) {
            HostOs::Windows
        } else {
            HostOs::Linux
        };
        let mut cfg = Self::new(
            token,
            bridge_roots(host_os, shares),
            wsm_core::default_data_dir().join("drops"),
        );
        let shares = shares.to_vec();
        cfg.roots_provider = Some(RootsProvider::new(move || bridge_roots(host_os, &shares)));
        cfg
    }
}

/// Running host bridge. Dropping it without [`HostBridgeHandle::shutdown`] leaves the servers
/// running until the runtime stops.
pub struct HostBridgeHandle {
    drops_addr: SocketAddr,
    webdav_addr: SocketAddr,
    shutdown_tx: watch::Sender<bool>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    host_changes: watch::Receiver<u64>,
}

impl HostBridgeHandle {
    /// Bumps whenever a host folder macOS has been reading through the share changes on the
    /// host. Use it to make macOS drop its WebDAV caches (see `changes.rs`).
    pub fn host_changes(&self) -> watch::Receiver<u64> {
        self.host_changes.clone()
    }

    /// Bound address of the drops server.
    pub fn drops_addr(&self) -> SocketAddr {
        self.drops_addr
    }

    /// Bound address of the WebDAV server.
    pub fn webdav_addr(&self) -> SocketAddr {
        self.webdav_addr
    }

    /// Stop accepting, abort open connections, and wait for both servers to exit.
    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        for t in self.tasks {
            let _ = t.await;
        }
    }
}

/// Bind both servers and run them in the background.
pub async fn start_host_bridge(cfg: HostBridgeConfig) -> Result<HostBridgeHandle> {
    if cfg.token.is_empty()
        || !cfg
            .token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        bail!("host bridge token must be non-empty and URL-safe ([A-Za-z0-9_-])");
    }
    for sub in ["to-macos", "from-macos"] {
        let dir = cfg.drops_dir.join(sub);
        tokio::fs::create_dir_all(&dir)
            .await
            .with_context(|| format!("creating drops directory {}", dir.display()))?;
    }

    let drops_listener = TcpListener::bind(SocketAddr::new(cfg.bind, cfg.drops_port))
        .await
        .with_context(|| {
            format!(
                "binding host bridge drops server on {}:{}",
                cfg.bind, cfg.drops_port
            )
        })?;
    let webdav_listener = TcpListener::bind(SocketAddr::new(cfg.bind, cfg.webdav_port))
        .await
        .with_context(|| {
            format!(
                "binding host bridge WebDAV server on {}:{}",
                cfg.bind, cfg.webdav_port
            )
        })?;
    let drops_addr = drops_listener.local_addr()?;
    let webdav_addr = webdav_listener.local_addr()?;

    let mut excluded = ports::INTERNAL_EXCLUDED_PORTS.to_vec();
    excluded.extend(cfg.excluded_ports);
    excluded.extend([drops_addr.port(), webdav_addr.port()]);
    excluded.sort_unstable();
    excluded.dedup();

    let state = Arc::new(BridgeState {
        webdav_secret: webdav_secret(&cfg.token),
        token: cfg.token,
        roots: RootSet::new(cfg.roots, cfg.roots_provider),
        drops_dir: cfg.drops_dir,
        interop: cfg.interop,
        excluded_ports: excluded,
        litter: litter::LitterStore::default(),
        lock_prefix: wsm_integration::random_token_hex(8)?,
        lock_seq: AtomicU64::new(1),
        changes: changes::HostChanges::new(),
    });
    let host_changes = state.changes.subscribe();

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let pruner = {
        let state = state.clone();
        let mut shutdown = shutdown_rx.clone();
        async move {
            let mut tick = tokio::time::interval(changes::PRUNE_INTERVAL);
            loop {
                tokio::select! {
                    _ = shutdown.changed() => break,
                    _ = tick.tick() => state.changes.prune(),
                }
            }
        }
    };
    let tasks = vec![
        tokio::spawn(pruner),
        tokio::spawn(accept_loop(
            drops_listener,
            state.clone(),
            Service::Drops,
            shutdown_rx.clone(),
        )),
        tokio::spawn(accept_loop(
            webdav_listener,
            state,
            Service::WebDav,
            shutdown_rx,
        )),
    ];
    tracing::info!(%drops_addr, %webdav_addr, "host bridge listening");
    Ok(HostBridgeHandle {
        drops_addr,
        webdav_addr,
        shutdown_tx,
        tasks,
        host_changes,
    })
}

/// Run the host bridge until `shutdown` completes.
pub async fn serve_host_bridge(
    cfg: HostBridgeConfig,
    shutdown: impl Future<Output = ()>,
) -> Result<()> {
    let handle = start_host_bridge(cfg).await?;
    shutdown.await;
    handle.shutdown().await;
    Ok(())
}

#[derive(Clone, Copy)]
enum Service {
    Drops,
    WebDav,
}

/// The current virtual roots, refreshed from an optional [`RootsProvider`].
pub(crate) struct RootSet {
    provider: Option<RootsProvider>,
    cached: Mutex<(Instant, Arc<Vec<BridgeRoot>>)>,
}

impl RootSet {
    fn new(initial: Vec<BridgeRoot>, provider: Option<RootsProvider>) -> Self {
        Self {
            provider,
            cached: Mutex::new((Instant::now(), Arc::new(initial))),
        }
    }

    /// Roots no older than [`ROOTS_TTL`].
    pub(crate) fn snapshot(&self) -> Arc<Vec<BridgeRoot>> {
        self.get(false)
    }

    /// Roots recomputed right now (top-level listing).
    pub(crate) fn refreshed(&self) -> Arc<Vec<BridgeRoot>> {
        self.get(true)
    }

    fn get(&self, force: bool) -> Arc<Vec<BridgeRoot>> {
        // The provider is cheap (GetLogicalDrives + config), so it runs under the lock: one
        // refresh at a time, never across an await.
        let mut g = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        let Some(provider) = &self.provider else {
            return g.1.clone();
        };
        if !force && g.0.elapsed() < ROOTS_TTL {
            return g.1.clone();
        }
        let fresh = Arc::new((provider.0)());
        if *g.1 != *fresh {
            tracing::info!(
                roots = ?fresh.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
                "host bridge roots changed"
            );
        }
        *g = (Instant::now(), fresh.clone());
        fresh
    }
}

pub(crate) struct BridgeState {
    /// Raw bridge token: the drops server's path secret.
    token: String,
    /// [`webdav_secret`] of `token`: the WebDAV server's path secret.
    webdav_secret: String,
    roots: RootSet,
    drops_dir: PathBuf,
    interop: bool,
    excluded_ports: Vec<u16>,
    litter: litter::LitterStore,
    lock_prefix: String,
    lock_seq: AtomicU64,
    changes: changes::HostChanges,
}

async fn accept_loop(
    listener: TcpListener,
    state: Arc<BridgeState>,
    service: Service,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut conns = JoinSet::new();
    loop {
        while conns.try_join_next().is_some() {}
        let accepted = tokio::select! {
            _ = shutdown.changed() => break,
            r = listener.accept() => r,
        };
        let (stream, _) = match accepted {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!("host bridge accept failed: {e}");
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                continue;
            }
        };
        let _ = stream.set_nodelay(true);
        let state = state.clone();
        conns.spawn(async move {
            let svc = hyper::service::service_fn(move |req| {
                let state = state.clone();
                async move { Ok::<_, Infallible>(dispatch(&state, service, req).await) }
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .keep_alive(true)
                .serve_connection(TokioIo::new(stream), svc)
                .await;
        });
    }
    conns.shutdown().await;
}

async fn dispatch(state: &BridgeState, service: Service, req: Request<Incoming>) -> Response<Body> {
    if !host_allowed(&req) {
        return status(StatusCode::FORBIDDEN);
    }
    let secret = match service {
        Service::Drops => &state.token,
        Service::WebDav => &state.webdav_secret,
    };
    let Some(rest) = strip_token(req.uri().path(), secret).map(str::to_owned) else {
        return status(StatusCode::NOT_FOUND);
    };
    match service {
        Service::Drops => drops::handle(state, req, &rest).await,
        Service::WebDav => webdav::handle(state, req, &rest).await,
    }
}

fn host_allowed<B>(req: &Request<B>) -> bool {
    let host = match req.headers().get(HOST).and_then(|h| h.to_str().ok()) {
        Some(h) => h.trim().to_ascii_lowercase(),
        None => match req.uri().authority() {
            Some(a) => a.as_str().to_ascii_lowercase(),
            None => return false,
        },
    };
    let name = if host.starts_with('[') {
        match host.find(']') {
            Some(i) => &host[..=i],
            None => return false,
        }
    } else {
        host.rsplit_once(':').map_or(host.as_str(), |(h, _)| h)
    };
    ALLOWED_HOSTS.contains(&name)
}

/// Raw path after `/<token>` (without the leading `/`), or `None` if the token does not match.
fn strip_token<'a>(path: &'a str, token: &str) -> Option<&'a str> {
    let p = path.strip_prefix('/')?;
    let (first, rest) = p.split_once('/').unwrap_or((p, ""));
    constant_time_eq(first.as_bytes(), token.as_bytes()).then_some(rest)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

// ---------------------------------------------------------------------------------------------
// Shared HTTP helpers

pub(crate) type Body = BoxBody<Bytes, std::io::Error>;

fn empty() -> Body {
    Empty::new().map_err(|never| match never {}).boxed()
}

fn full(data: impl Into<Bytes>) -> Body {
    Full::new(data.into())
        .map_err(|never| match never {})
        .boxed()
}

fn status(code: StatusCode) -> Response<Body> {
    let mut r = Response::new(empty());
    *r.status_mut() = code;
    r.headers_mut().insert(CONTENT_LENGTH, 0.into());
    r
}

fn io_status(e: &std::io::Error) -> StatusCode {
    match e.kind() {
        std::io::ErrorKind::NotFound => StatusCode::NOT_FOUND,
        std::io::ErrorKind::AlreadyExists => StatusCode::METHOD_NOT_ALLOWED,
        _ => StatusCode::FORBIDDEN,
    }
}

/// Read a whole request body that must fit in `max` bytes. A larger body is drained (so the
/// client reliably sees the answer on a healthy connection) and refused with 413; nothing of it
/// is returned.
async fn read_body_capped(body: Incoming, max: usize) -> std::result::Result<Bytes, StatusCode> {
    let mut body = body;
    let mut kept = Vec::new();
    let mut too_large = false;
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|_| StatusCode::BAD_REQUEST)?;
        if let Ok(data) = frame.into_data()
            && !too_large
        {
            if data.len() > max - kept.len() {
                too_large = true;
                kept = Vec::new();
            } else {
                kept.extend_from_slice(&data);
            }
        }
    }
    if too_large {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    Ok(Bytes::from(kept))
}

/// Read and discard the rest of a request body, keeping at most `max` bytes (for bodies the
/// handler ignores or only inspects, never for data that is stored).
async fn read_body_limited(body: Incoming, max: usize) -> std::result::Result<Bytes, StatusCode> {
    let mut body = body;
    let mut kept = Vec::new();
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|_| StatusCode::BAD_REQUEST)?;
        if let Ok(data) = frame.into_data()
            && kept.len() < max
        {
            let take = (max - kept.len()).min(data.len());
            kept.extend_from_slice(&data[..take]);
        }
    }
    Ok(Bytes::from(kept))
}

/// Stream a request body into `path` (truncating). Returns bytes written.
async fn write_body_to_file(body: Incoming, path: &Path) -> std::io::Result<u64> {
    use tokio::io::AsyncWriteExt;
    let file = tokio::fs::File::create(path).await?;
    let mut out = tokio::io::BufWriter::with_capacity(256 * 1024, file);
    let mut body = body;
    let mut total = 0u64;
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(std::io::Error::other)?;
        if let Ok(data) = frame.into_data() {
            out.write_all(&data).await?;
            total += data.len() as u64;
        }
    }
    out.flush().await?;
    Ok(total)
}

/// Body streaming `len` bytes of `file` from its current position.
fn file_body(file: tokio::fs::File, len: u64) -> Body {
    use futures::TryStreamExt;
    use tokio::io::AsyncReadExt;
    let stream = tokio_util::io::ReaderStream::with_capacity(file.take(len), 256 * 1024)
        .map_ok(hyper::body::Frame::data);
    http_body_util::StreamBody::new(stream).boxed()
}

/// Decode and validate one percent-encoded path segment. Rejects anything that could change
/// which directory a path resolves to (`.`, `..`, separators, NUL, and on Windows drive/stream
/// colons, reserved device names, and trailing dots or spaces that Win32 silently strips).
fn decode_segment(raw: &str) -> Option<String> {
    let seg = percent_encoding::percent_decode_str(raw)
        .decode_utf8()
        .ok()?;
    valid_segment(&seg).then(|| seg.into_owned())
}

/// True if a decoded name is safe to append to a host path as exactly one component.
fn valid_segment(seg: &str) -> bool {
    if seg.is_empty() || seg == "." || seg == ".." || seg.contains(['/', '\\', '\0']) {
        return false;
    }
    if cfg!(windows) {
        if seg
            .chars()
            .any(|c| c < ' ' || matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*'))
        {
            return false;
        }
        if seg.ends_with(['.', ' ']) {
            return false;
        }
        let stem = seg
            .split('.')
            .next()
            .unwrap_or("")
            .trim_end()
            .to_ascii_uppercase();
        let reserved = matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit());
        if reserved {
            return false;
        }
    }
    true
}

/// Decode every non-empty segment of a raw path.
fn decode_segments(raw: &str) -> Option<Vec<String>> {
    raw.split('/')
        .filter(|s| !s.is_empty())
        .map(decode_segment)
        .collect()
}

const HREF_ENCODE: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

fn encode_segment(seg: &str) -> String {
    percent_encoding::utf8_percent_encode(seg, HREF_ENCODE).to_string()
}
