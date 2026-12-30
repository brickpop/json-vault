mod body;
mod cgi;
mod maintenance;
use crate::{Result, control, hooks};
use bytes::Bytes;
use futures_util::TryStreamExt;
use http_body_util::{BodyExt, Full, StreamBody, combinators::BoxBody};
use hyper::{
    HeaderMap, Method, Request, Response, StatusCode,
    body::{Frame, Incoming},
    header,
};
use hyper_util::rt::TokioIo;
use std::{
    collections::HashMap,
    convert::Infallible,
    fs,
    future::Future,
    io,
    net::SocketAddr,
    os::{
        fd::AsRawFd,
        unix::{fs::PermissionsExt, process::CommandExt},
    },
    path::{Path, PathBuf},
    pin::Pin,
    process::Stdio,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    fs::File,
    io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::{TcpListener, TcpStream},
    process::Command,
    sync::{Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore, oneshot},
    time::{Sleep, timeout},
};
use tokio_util::io::ReaderStream;

const MAX_REPLY: u64 = 4 * 1024 * 1024 * 1024;
const CHILD_TIMEOUT: Duration = Duration::from_secs(300);
const BODY_IDLE: Duration = Duration::from_secs(60);
const BODY_TOTAL: Duration = Duration::from_secs(3600);
const HEADER_TIMEOUT: Duration = Duration::from_secs(15);
const MIN_FREE: u64 = 1024 * 1024 * 1024;
const MAX_CONNECTIONS: usize = 32;
const MAX_VAULT_REQUESTS: usize = 4;
type Reply = Response<BoxBody<Bytes, io::Error>>;

fn body_idle() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(milliseconds) = std::env::var("LSOND_TEST_BODY_IDLE_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
    {
        return Duration::from_millis(milliseconds);
    }
    BODY_IDLE
}
fn body_total() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(milliseconds) = std::env::var("LSOND_TEST_BODY_TOTAL_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
    {
        return Duration::from_millis(milliseconds);
    }
    BODY_TOTAL
}
fn min_free() -> u64 {
    #[cfg(debug_assertions)]
    if let Some(bytes) = std::env::var("LSOND_TEST_MIN_FREE_BYTES")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
    {
        return bytes;
    }
    MIN_FREE
}
fn connection_cap() -> usize {
    #[cfg(debug_assertions)]
    if let Some(cap) = std::env::var("LSOND_TEST_CONNECTION_CAP")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|cap| *cap > 0)
    {
        return cap;
    }
    MAX_CONNECTIONS
}
fn write_idle() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(milliseconds) = std::env::var("LSOND_TEST_WRITE_IDLE_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
    {
        return Duration::from_millis(milliseconds);
    }
    BODY_IDLE
}
struct TimedWrite {
    stream: TcpStream,
    idle: Option<Pin<Box<Sleep>>>,
}
impl TimedWrite {
    fn new(stream: TcpStream) -> Self {
        Self { stream, idle: None }
    }
}
impl AsyncRead for TimedWrite {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}
impl AsyncWrite for TimedWrite {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match Pin::new(&mut self.stream).poll_write(cx, buf) {
            Poll::Ready(Ok(n)) if n > 0 => {
                self.idle = None;
                Poll::Ready(Ok(n))
            }
            Poll::Ready(result) => Poll::Ready(result),
            Poll::Pending => {
                let idle = self
                    .idle
                    .get_or_insert_with(|| Box::pin(tokio::time::sleep(write_idle())));
                if idle.as_mut().poll(cx).is_ready() {
                    Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "socket write stalled",
                    )))
                } else {
                    Poll::Pending
                }
            }
        }
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}
#[cfg(debug_assertions)]
async fn pause_clone(pid: u32, sent: usize) {
    if let Some(path) = std::env::var_os("LSOND_TEST_CLONE_PAUSE") {
        let path = PathBuf::from(path);
        let tmp = path.with_extension("starting");
        fs::write(&tmp, format!("{sent} {pid}")).unwrap();
        fs::rename(tmp, &path).unwrap();
        for _ in 0..1000 {
            if path.with_extension("continue").exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("clone pause timed out");
    }
}
async fn stream_test_pause() {
    #[cfg(debug_assertions)]
    if let Some(milliseconds) = std::env::var("LSOND_TEST_STREAM_PAUSE_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
    {
        tokio::time::sleep(Duration::from_millis(milliseconds)).await;
    }
}

struct State {
    control: control::Cache,
    root: PathBuf,
    git: PathBuf,
    locks: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    waiters: Mutex<HashMap<String, Arc<Semaphore>>>,
    requests: Mutex<HashMap<String, Arc<Semaphore>>>,
    connections: Arc<Semaphore>,
    serve_lock: control::FolderLock,
    retry: Mutex<HashMap<String, std::time::Instant>>,
}
#[derive(Clone, Copy)]
enum Action {
    Advertise,
    Upload,
    Receive,
}

struct GitRequest {
    name: String,
    key_id: String,
    action: Action,
    query: String,
    content_type: String,
    protocol: String,
}

fn full(bytes: impl Into<Bytes>) -> BoxBody<Bytes, io::Error> {
    Full::new(bytes.into())
        .map_err(|never: Infallible| match never {})
        .boxed()
}
fn response(status: StatusCode, body: &'static str, origin: Option<&str>) -> Reply {
    let mut reply = Response::builder()
        .status(status)
        .header(header::VARY, "Origin")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(header::CONTENT_LENGTH, body.len());
    if let Some(origin) = origin {
        reply = reply.header(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    }
    if status == StatusCode::UNAUTHORIZED {
        reply = reply.header(header::WWW_AUTHENTICATE, "Basic realm=\"lsond\"");
    }
    reply.body(full(body)).expect("fixed response")
}
fn route(method: &Method, path: &str, query: Option<&str>) -> Option<(String, Action, String)> {
    let rest = path.strip_prefix('/')?;
    let (name, action) = rest.split_once(".git/")?;
    control::valid_name(name).ok()?;
    let action = match (method, action, query) {
        (&Method::GET | &Method::OPTIONS, "info/refs", Some("service=git-upload-pack")) => {
            (Action::Advertise, "service=git-upload-pack")
        }
        (&Method::GET | &Method::OPTIONS, "info/refs", Some("service=git-receive-pack")) => {
            (Action::Advertise, "service=git-receive-pack")
        }
        (&Method::POST | &Method::OPTIONS, "git-upload-pack", None) => (Action::Upload, ""),
        (&Method::POST | &Method::OPTIONS, "git-receive-pack", None) => (Action::Receive, ""),
        _ => return None,
    };
    Some((name.to_owned(), action.0, action.1.to_owned()))
}
fn credential(headers: &HeaderMap) -> Option<String> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let header = values.next()?.to_str().ok()?;
    if values.next().is_some() {
        return None;
    }
    let encoded = header.strip_prefix("Basic ")?;
    if encoded.len() > 256 {
        return None;
    }
    let decoded = STANDARD.decode(encoded).ok()?;
    let colon = decoded.iter().position(|byte| *byte == b':')?;
    if colon == 0 || colon > 64 {
        return None;
    }
    let key = std::str::from_utf8(&decoded[colon + 1..]).ok()?;
    if key.len() != 43 {
        return None;
    }
    Some(key.to_owned())
}
fn lock(state: &State, name: &str) -> Arc<AsyncMutex<()>> {
    state
        .locks
        .lock()
        .expect("lock table")
        .entry(name.to_owned())
        .or_insert_with(|| Arc::new(AsyncMutex::new(())))
        .clone()
}
fn vault_limit(
    table: &Mutex<HashMap<String, Arc<Semaphore>>>,
    name: &str,
    size: usize,
) -> Arc<Semaphore> {
    table
        .lock()
        .expect("limit table")
        .entry(name.to_owned())
        .or_insert_with(|| Arc::new(Semaphore::new(size)))
        .clone()
}
fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}
fn hooks_at(state: &Path) -> Result<()> {
    let binary = std::env::current_exe()?.canonicalize()?;
    let directory = state.join("hooks");
    fs::create_dir_all(&directory)?;
    for (name, args) in [
        (
            "pre-receive",
            "hook-pre \"$LSOND_STATE\" \"$LSOND_VAULT\" \"$LSOND_GIT\" \"$REMOTE_USER\"",
        ),
        (
            "update",
            "hook-update \"$LSOND_STATE\" \"$LSOND_VAULT\" \"$@\"",
        ),
    ] {
        let path = directory.join(name);
        fs::write(
            &path,
            format!("#!/bin/sh\nexec {} {args}\n", shell_quote(&binary)),
        )?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    fs::File::open(directory)?.sync_all()?;
    Ok(())
}

/// A bound loopback listener with exclusive use of the state folder.
pub struct Server {
    listener: TcpListener,
    state: State,
    local: SocketAddr,
    own: Arc<str>,
}

/// Checks Basic credentials against the current control vault.
pub struct DeviceKeys {
    state: Arc<State>,
}

impl DeviceKeys {
    /// Returns false for a missing, invalid, revoked or out-of-scope credential.
    pub async fn valid(&self, vault: &str, headers: &HeaderMap) -> Result<bool> {
        let Some(key) = credential(headers) else {
            return Ok(false);
        };
        let state = self.state.clone();
        let name = vault.to_owned();
        tokio::task::spawn_blocking(move || {
            let view = state.control.load(&state.root)?;
            Ok(control::known(&view, &name)? && control::key_id(&view, &name, &key)?.is_some())
        })
        .await?
    }
}

impl Server {
    /// Check existing data, take the lock and install Git hooks for this executable.
    /// An external address replaces the default listener origin. Registered origins still apply.
    pub async fn bind(
        state: &Path,
        address: SocketAddr,
        git: &Path,
        external: Option<&str>,
    ) -> Result<Self> {
        let root = match state.canonicalize() {
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err("missing state folder, run init first".into());
            }
            other => other?,
        };
        let serve_lock = control::owned_folder(&root)?;
        if serve_lock.metadata()?.permissions().mode() & 0o777 != 0o700 {
            return Err("state folder must be private, run chmod 700 on the folder".into());
        }
        let lock = control::FolderLock::acquire(serve_lock)?;
        Self::bind_locked(root, lock, address, git, external).await
    }

    async fn bind_locked(
        root: PathBuf,
        serve_lock: control::FolderLock,
        address: SocketAddr,
        git: &Path,
        external: Option<&str>,
    ) -> Result<Self> {
        if !root.join("control.git").try_exists()? {
            return Err("missing control data, run init in an empty folder".into());
        }
        let control = control::Cache::default();
        control.load(&root)?;
        if let Some(origin) = external {
            control::validate_origin(origin)?;
        }
        if !address.ip().is_loopback() {
            return Err("bind only to loopback".into());
        }
        let git = git.canonicalize()?;
        if !git.is_file() || !git.is_absolute() {
            return Err("Git executable required".into());
        }
        control::check_git(&git)?;
        clean_interrupted(&root)?;
        hooks_at(&root)?;
        let state = State {
            control,
            root,
            git,
            locks: Mutex::new(HashMap::new()),
            waiters: Mutex::new(HashMap::new()),
            requests: Mutex::new(HashMap::new()),
            connections: Arc::new(Semaphore::new(connection_cap())),
            serve_lock,
            retry: Mutex::default(),
        };
        let listener = TcpListener::bind(address).await?;
        let local = listener.local_addr()?;
        let origin = match external {
            Some(origin) => origin.to_owned(),
            None => url::Url::parse(&format!("http://{local}"))?
                .origin()
                .ascii_serialization(),
        };
        eprintln!("lsond listening on {local}");
        Ok(Self {
            listener,
            state,
            local,
            own: origin.into(),
        })
    }

    /// The canonical browser origin, independent of request headers.
    pub fn origin(&self) -> &str {
        &self.own
    }

    /// The bound loopback socket, including the port selected for a port-zero bind.
    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    /// Apply common response headers to Git, fallback and error responses.
    /// Hyper itself can reject malformed HTTP before these headers apply.
    /// The callback handles paths whose first segment does not end in `.git`.
    /// It receives only the request head and must check access for private routes.
    /// After 30 seconds the callback is dropped and the server returns 503.
    /// Common headers cannot include Vary or Access-Control-* fields.
    pub async fn run<F, Fut>(self, headers: HeaderMap, other: F) -> Result<()>
    where
        F: Fn(hyper::http::request::Parts, DeviceKeys) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Response<Bytes>> + Send,
    {
        if headers
            .keys()
            .any(|name| name == header::VARY || name.as_str().starts_with("access-control-"))
        {
            return Err("Vary and Access-Control-* are reserved for per-request responses".into());
        }
        let Self {
            listener,
            mut state,
            own,
            ..
        } = self;
        state.serve_lock.start_serving();
        let state = Arc::new(state);
        let other = Arc::new(other);
        let headers = Arc::new(headers);
        loop {
            let (stream, _) = match listener.accept().await {
                Ok(connection) => connection,
                Err(error) => {
                    eprintln!("lsond accept: {error}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
            #[cfg(debug_assertions)]
            if let Some(bytes) = std::env::var("LSOND_TEST_SEND_BUFFER_BYTES")
                .ok()
                .and_then(|v| v.parse::<libc::c_int>().ok())
                && unsafe {
                    libc::setsockopt(
                        stream.as_raw_fd(),
                        libc::SOL_SOCKET,
                        libc::SO_SNDBUF,
                        (&bytes as *const libc::c_int).cast(),
                        std::mem::size_of_val(&bytes) as libc::socklen_t,
                    )
                } != 0
            {
                return Err(io::Error::last_os_error().into());
            }
            let Ok(permit) = state.connections.clone().try_acquire_owned() else {
                continue;
            };
            let state = state.clone();
            let own = own.clone();
            let headers = headers.clone();
            let other = other.clone();
            tokio::spawn(async move {
                let _permit = permit;
                let reply_permit = Arc::new(Mutex::new(None));
                let completion_permit = reply_permit.clone();
                let service = hyper::service::service_fn(move |request: Request<Incoming>| {
                    let state = state.clone();
                    let reply_permit = reply_permit.clone();
                    let own = own.clone();
                    let headers = headers.clone();
                    let other = other.clone();
                    async move {
                        let mut reply = if request
                            .uri()
                            .path()
                            .split('/')
                            .nth(1)
                            .is_some_and(|segment| segment.ends_with(".git"))
                        {
                            handle(request, state, reply_permit, own).await
                        } else {
                            let (head, _) = request.into_parts();
                            match timeout(
                                Duration::from_secs(30),
                                other(head, DeviceKeys { state }),
                            )
                            .await
                            {
                                Ok(reply) => reply.map(full),
                                Err(_) => {
                                    response(StatusCode::SERVICE_UNAVAILABLE, "Unavailable\n", None)
                                }
                            }
                        };
                        reply.headers_mut().extend((*headers).clone());
                        Ok::<_, Infallible>(reply)
                    }
                });
                let mut http = hyper::server::conn::http1::Builder::new();
                http.timer(hyper_util::rt::TokioTimer::new())
                    .keep_alive(false)
                    .header_read_timeout(HEADER_TIMEOUT);
                let _ = http
                    .serve_connection(TokioIo::new(TimedWrite::new(stream)), service)
                    .await;
                #[cfg(debug_assertions)]
                if let Some(ms) = std::env::var("LSOND_TEST_COMPLETION_PAUSE_MS")
                    .ok()
                    .and_then(|value| value.parse::<u64>().ok())
                {
                    if let Some(path) = std::env::var_os("LSOND_TEST_COMPLETION_MARKER") {
                        use std::io::Write;
                        if let Err(error) = fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(path)
                            .and_then(|mut file| file.write_all(b"C"))
                        {
                            eprintln!("lsond completion marker: {error}");
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                }
                drop(completion_permit);
            });
        }
    }
}

async fn handle(
    req: Request<Incoming>,
    state: Arc<State>,
    reply_permit: Arc<Mutex<Option<OwnedSemaphorePermit>>>,
    own: Arc<str>,
) -> Reply {
    match checked(req, state, &reply_permit, own).await {
        Ok(reply) => reply,
        Err(error) => {
            eprintln!("lsond request: {error}");
            response(StatusCode::INTERNAL_SERVER_ERROR, "Server error\n", None)
        }
    }
}
async fn checked(
    req: Request<Incoming>,
    state: Arc<State>,
    reply_permit: &Mutex<Option<OwnedSemaphorePermit>>,
    own: Arc<str>,
) -> Result<Reply> {
    let (name, action, query) = match route(req.method(), req.uri().path(), req.uri().query()) {
        Some(route) => route,
        None => return Ok(response(StatusCode::NOT_FOUND, "Not found\n", None)),
    };
    let mut origins = req.headers().get_all(header::ORIGIN).iter();
    let origin = match (origins.next().map(|value| value.to_str()), origins.next()) {
        (None, None) => None,
        (Some(Ok(value)), None) => Some(value.to_owned()),
        _ => return Ok(response(StatusCode::FORBIDDEN, "Forbidden\n", None)),
    };
    let name_for_lookup = name.clone();
    let origin_for_lookup = origin.clone();
    let credential = credential(req.headers());
    let lookup_state = state.clone();
    let lookup = tokio::task::spawn_blocking(move || -> Result<_> {
        let control = lookup_state.control.load(&lookup_state.root)?;
        let known = control::known(&control, &name_for_lookup)?;
        let allowed = match &origin_for_lookup {
            Some(origin) => {
                known
                    && (origin == own.as_ref()
                        || control::allowed_origin(&control, &name_for_lookup, origin)?)
            }
            None => true,
        };
        let key_id = credential.and_then(|key| {
            control::key_id(&control, &name_for_lookup, &key)
                .ok()
                .flatten()
        });
        Ok((known, allowed, key_id))
    })
    .await?;
    let (known, allowed, key_id) = match lookup {
        Ok(result) => result,
        Err(error) => {
            eprintln!("lsond control {name}: {error}");
            return Ok(response(
                StatusCode::SERVICE_UNAVAILABLE,
                "Unavailable\n",
                None,
            ));
        }
    };
    let cors = if allowed { origin.as_deref() } else { None };
    if req.method() == Method::OPTIONS {
        if key_id.is_none() && !(origin.is_some() && allowed && known) {
            return Ok(response(StatusCode::UNAUTHORIZED, "Unauthorized\n", None));
        }
        if !allowed || !known {
            return Ok(response(StatusCode::FORBIDDEN, "Forbidden\n", cors));
        }
        let mut reply = response(StatusCode::NO_CONTENT, "", cors);
        reply.headers_mut().insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            "GET, POST, OPTIONS".parse()?,
        );
        reply.headers_mut().insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            "authorization,content-type,git-protocol".parse()?,
        );
        return Ok(reply);
    }
    let key_id = match key_id {
        Some(id) if known => id,
        _ => {
            eprintln!("lsond {name} anonymous 401");
            return Ok(response(StatusCode::UNAUTHORIZED, "Unauthorized\n", cors));
        }
    };
    if !allowed {
        return Ok(response(StatusCode::FORBIDDEN, "Forbidden\n", None));
    }
    let content_type = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let encoding = req
        .headers()
        .get(header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    if !matches!(encoding.as_str(), "" | "gzip") {
        return Ok(response(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Wrong content encoding\n",
            cors,
        ));
    }
    let protocol = req
        .headers()
        .get("Git-Protocol")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    if req.method() == Method::POST
        && !matches!(
            (action, content_type.as_str()),
            (Action::Upload, "application/x-git-upload-pack-request")
                | (Action::Receive, "application/x-git-receive-pack-request")
        )
    {
        return Ok(response(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Wrong content type\n",
            cors,
        ));
    }
    if req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .is_some_and(|size| size > hooks::MAX_BODY)
    {
        return Ok(response(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Request body too large\n",
            cors,
        ));
    }
    let permit = match vault_limit(&state.requests, &name, MAX_VAULT_REQUESTS).try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => {
            return Ok(response(
                StatusCode::SERVICE_UNAVAILABLE,
                "Vault busy\n",
                cors,
            ));
        }
    };
    {
        let mut held = reply_permit.lock().expect("reply permit");
        if held.is_some() {
            return Ok(response(
                StatusCode::SERVICE_UNAVAILABLE,
                "Vault busy\n",
                cors,
            ));
        }
        *held = Some(permit);
    }
    let input = match body::admit(req.into_body(), &state.root, encoding == "gzip").await {
        Ok(input) => input,
        Err(error) => {
            eprintln!("lsond request body {name}: {error:?}");
            return Ok(error.reply(cors));
        }
    };
    let request = GitRequest {
        name,
        key_id,
        action,
        query,
        content_type,
        protocol,
    };
    let log_name = request.name.clone();
    let log_id = request.key_id.clone();
    if matches!(action, Action::Receive) {
        let (mut sender, receiver) = oneshot::channel();
        tokio::spawn(async move {
            let gate = lock(&state, &request.name);
            let guard = match gate.clone().try_lock_owned() {
                Ok(guard) => guard,
                Err(_) => {
                    let waiter =
                        match vault_limit(&state.waiters, &request.name, 1).try_acquire_owned() {
                            Ok(waiter) => waiter,
                            Err(_) => {
                                let _ = sender.send(Err("Upload queue full".into()));
                                return;
                            }
                        };
                    let guard = tokio::select! {
                        guard = gate.lock_owned() => guard,
                        _ = sender.closed() => return,
                    };
                    drop(waiter);
                    guard
                }
            };
            if sender.is_closed() {
                return;
            }
            let output = git_backend(&state, &request, input, guard).await;
            let (file, guard) = match output {
                Ok(pair) => pair,
                Err(error) => {
                    let _ = sender.send(Err(error));
                    return;
                }
            };
            let root = state.root.clone();
            let name = request.name.clone();
            let flush = tokio::task::spawn_blocking(move || hooks::flush_refs(&root, &name)).await;
            let result = match flush {
                Ok(Ok(())) => Ok(file),
                _ => Err("Flush failed; read main before retry".into()),
            };
            let success = result.is_ok();
            let _ = sender.send(result);
            if success && let Err(error) = maintain(&state, &request.name, guard).await {
                eprintln!("lsond maintenance {}: {error}", request.name);
            }
        });
        let reply = match receiver.await {
            Ok(Ok(file)) => match cgi::reply(file, cors).await {
                Ok(reply) => reply,
                Err(error) => {
                    eprintln!("lsond response {log_name}: {error}");
                    response(StatusCode::BAD_GATEWAY, "Git backend failed\n", cors)
                }
            },
            Ok(Err(error)) if error.to_string() == "Flush failed; read main before retry" => {
                response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Flush failed; read main before retry\n",
                    cors,
                )
            }
            Ok(Err(error)) if error.to_string() == "Upload queue full" => {
                response(StatusCode::SERVICE_UNAVAILABLE, "Vault busy\n", cors)
            }
            _ => response(StatusCode::BAD_GATEWAY, "Git backend failed\n", cors),
        };
        eprintln!("lsond {log_name} {log_id} {}", reply.status());
        Ok(reply)
    } else {
        let reply = match git_backend_stream(&state, &request, input, cors, body_idle()).await {
            Ok(reply) => reply,
            Err(error) => {
                eprintln!("lsond download {log_name}: {error}");
                response(StatusCode::BAD_GATEWAY, "Git backend failed\n", cors)
            }
        };
        eprintln!("lsond {log_name} {log_id} {}", reply.status());
        Ok(reply)
    }
}

fn kill_group(pid: u32) {
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
}
type Guard = tokio::sync::OwnedMutexGuard<()>;

fn probe_group(pid: u32) -> io::Result<()> {
    #[cfg(debug_assertions)]
    if let Some(delay) = std::env::var_os("LSOND_TEST_DRAIN")
        && Path::new(&delay).try_exists()?
    {
        return Err(io::Error::from_raw_os_error(libc::EPERM));
    }
    if unsafe { libc::kill(-(pid as i32), 0) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

async fn wait_for_group(
    child: &mut tokio::process::Child,
    pid: u32,
    name: &str,
    alert: Duration,
    mut on_alert: impl FnMut(),
) {
    let start = std::time::Instant::now();
    let mut warned = false;
    let mut alerted = false;
    let mut reaped = false;
    loop {
        if !reaped {
            reaped = !matches!(child.try_wait(), Ok(None));
        }
        if reaped && matches!(probe_group(pid), Err(e) if e.raw_os_error() == Some(libc::ESRCH)) {
            break;
        }
        if !warned && start.elapsed() >= Duration::from_secs(5) {
            eprintln!("lsond {name}: waiting for Git process group {pid} to exit");
            warned = true;
        }
        if !alerted && start.elapsed() >= alert {
            on_alert();
            alerted = true;
        }
        tokio::time::sleep(if alerted {
            Duration::from_secs(5)
        } else {
            Duration::from_millis(100)
        })
        .await;
    }
}

// Return the failure to the client without admitting a second writer.
// The task owns exclusion through child reaping, group exit and cleanup.
fn retire(
    mut child: tokio::process::Child,
    mut kill: KillOnDrop,
    state: &State,
    name: &str,
    guard: Arc<Guard>,
) {
    let pid = kill.0;
    kill_group(pid);
    kill.1 = false;
    let root = state.root.clone();
    let name = name.to_owned();
    tokio::spawn(async move {
        let alert = Duration::from_secs(60);
        #[cfg(debug_assertions)]
        let alert = if std::env::var_os("LSOND_TEST_SHORT_ALERT").is_some() {
            Duration::from_secs(6)
        } else {
            alert
        };
        wait_for_group(&mut child, pid, &name, alert, || {
            eprintln!("lsond {name}: still blocked by Git process group {pid}, check the host");
        })
        .await;
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            if let Err(error) = clean_vault(&root, &name) {
                eprintln!("lsond cleanup {name}: {error}");
            }
        })
        .await
        .ok();
    });
}

fn git_started() -> Result<()> {
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("LSOND_TEST_GIT_STARTED") {
        fs::write(path, b"started")?;
    }
    Ok(())
}
struct KillOnDrop(u32, bool);
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if self.1 {
            kill_group(self.0);
        }
    }
}
fn clean_main_lock(root: &Path, name: &str) -> Result<()> {
    let path = root
        .join("repos")
        .join(format!("{name}.git/refs/heads/main.lock"));
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}
fn clean_interrupted(root: &Path) -> Result<()> {
    for entry in fs::read_dir(root.join("repos"))? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str().and_then(|name| name.strip_suffix(".git")) else {
            continue;
        };
        control::valid_name(name)?;
        clean_vault(root, name)?;
    }
    Ok(())
}

fn clean_vault(root: &Path, name: &str) -> Result<()> {
    let incoming = root.join("repos").join(format!("{name}.git/objects"));
    match fs::symlink_metadata(&incoming) {
        Ok(meta) if meta.is_dir() => (),
        Ok(_) => return Err("invalid objects directory".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    }
    clean_main_lock(root, name)?;
    maintenance::clean(&incoming)?;
    for object in fs::read_dir(incoming)? {
        let object = object?;
        if object.file_type()?.is_dir()
            && (object
                .file_name()
                .to_string_lossy()
                .starts_with("incoming-")
                || object
                    .file_name()
                    .to_string_lossy()
                    .starts_with("tmp_objdir-incoming-"))
        {
            fs::remove_dir_all(object.path())?;
        }
    }
    Ok(())
}

async fn maintain(state: &State, name: &str, guard: Guard) -> Result<()> {
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("LSOND_TEST_GC_READY") {
        let path = PathBuf::from(path);
        fs::write(&path, b"ready")?;
        let release = path.with_extension("continue");
        for _ in 0..500 {
            if release.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        if !release.exists() {
            return Err("test maintenance pause timed out".into());
        }
    }
    if state
        .retry
        .lock()
        .unwrap()
        .get(name)
        .is_some_and(|last| last.elapsed() < Duration::from_secs(3600))
    {
        return Ok(());
    }
    // Retain exclusion until backoff is recorded, even if a failed child
    // has already been reaped by the cleanup task.
    let guard = Arc::new(guard);
    let result = maintenance::run(state, name, &guard).await;
    if result.is_err() {
        // A retiring process group owns cleanup until it exits.
        if Arc::strong_count(&guard) == 1 {
            let objects = state.root.join("repos").join(format!("{name}.git/objects"));
            if let Ok(Err(error)) =
                tokio::task::spawn_blocking(move || maintenance::clean(&objects)).await
            {
                eprintln!("lsond maintenance cleanup {name}: {error}");
            }
        }
        state
            .retry
            .lock()
            .unwrap()
            .insert(name.to_owned(), std::time::Instant::now());
    }
    result
}

fn supervise(state: &State, command: &mut Command) {
    command.as_std_mut().process_group(0);
    let fd = state.serve_lock.file.as_raw_fd();
    unsafe {
        command.as_std_mut().pre_exec(move || {
            if libc::dup2(fd, 3) < 0 || libc::fcntl(3, libc::F_SETFD, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

fn feed_git(
    child: &mut tokio::process::Child,
    (mut source, len): (File, u64),
) -> Result<tokio::task::JoinHandle<io::Result<()>>> {
    let mut stdin = child.stdin.take().ok_or("Git stdin")?;
    Ok(tokio::spawn(async move {
        if tokio::io::copy(&mut source, &mut stdin).await? != len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "short Git input",
            ));
        }
        Ok(())
    }))
}

async fn git_backend_stream(
    state: &State,
    request: &GitRequest,
    input: (File, u64),
    origin: Option<&str>,
    idle: Duration,
) -> Result<Reply> {
    let mut command = git_command(state, request, input.1)?;
    git_started()?;
    let mut child = command.spawn()?;
    let pid = child.id().ok_or("Git child ID")?;
    let kill = KillOnDrop(pid, true);
    let writer = feed_git(&mut child, input)?;
    let mut stdout = child.stdout.take().ok_or("Git stdout")?;
    let (status, content_type, initial) = cgi::headers(&mut stdout).await?;
    // Eight data slots, plus one reserved for proof of successful completion.
    let (sender, receiver) = tokio::sync::mpsc::channel::<Option<Bytes>>(9);
    let finish = sender.clone().try_reserve_owned().expect("new stream");
    #[cfg(debug_assertions)]
    let action = request.action;
    let audit_name = request.name.clone();
    let audit_id = request.key_id.clone();
    tokio::spawn(async move {
        let mut kill = kill;
        let download = async {
            let mut sent = initial.len();
            if !initial.is_empty() {
                timeout(idle, sender.send(Some(initial))).await??;
                stream_test_pause().await;
            }
            let mut buffer = vec![0u8; 32 * 1024];
            loop {
                let read = timeout(idle, stdout.read(&mut buffer)).await??;
                if read == 0 {
                    break;
                }
                timeout(
                    idle,
                    sender.send(Some(Bytes::copy_from_slice(&buffer[..read]))),
                )
                .await??;
                if sent == 0 {
                    stream_test_pause().await;
                }
                #[cfg(debug_assertions)]
                if matches!(action, Action::Upload)
                    && sent < 1024 * 1024
                    && sent + read >= 1024 * 1024
                {
                    pause_clone(pid, sent + read).await;
                }
                sent += read;
            }
            timeout(CHILD_TIMEOUT, writer).await???;
            let status = timeout(CHILD_TIMEOUT, child.wait()).await??;
            kill.1 = false;
            if !status.success() {
                return Err("Git process failed".into());
            }
            Ok(())
        };
        let result: Result<()> = tokio::select! {
            _ = sender.closed() => Err("channel closed".into()),
            result = download => result,
        };
        if let Err(error) = result {
            if kill.1 {
                kill_group(pid);
                let _ = child.wait().await;
                kill.1 = false;
            }
            eprintln!("lsond {audit_name} {audit_id} download failed: {error}");
        } else {
            finish.send(None);
            eprintln!("lsond {audit_name} {audit_id} download complete");
        }
    });
    let stream = futures_util::stream::unfold(Some(receiver), |next| async move {
        let mut receiver = next?;
        match receiver.recv().await {
            Some(Some(bytes)) => Some((Ok(Frame::data(bytes)), Some(receiver))),
            Some(None) => None,
            None => Some((Err(io::Error::other("incomplete Git download")), None)),
        }
    });
    let reply = cgi::builder(status, content_type, origin);
    Ok(reply.body(BodyExt::boxed(StreamBody::new(stream)))?)
}

fn git_command(state: &State, request: &GitRequest, length: u64) -> Result<Command> {
    let path = match request.action {
        Action::Advertise => "info/refs",
        Action::Upload => "git-upload-pack",
        Action::Receive => "git-receive-pack",
    };
    let method = if matches!(request.action, Action::Advertise) {
        "GET"
    } else {
        "POST"
    };
    let mut command = Command::new(&state.git);
    command
        .arg("http-backend")
        .env_clear()
        .env("PATH", state.git.parent().ok_or("Git directory")?)
        .env("HOME", "/nonexistent")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_PROJECT_ROOT", state.root.join("repos"))
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("PATH_INFO", format!("/{}.git/{path}", request.name))
        .env("QUERY_STRING", &request.query)
        .env("REQUEST_METHOD", method)
        .env("CONTENT_TYPE", &request.content_type)
        .env("CONTENT_LENGTH", length.to_string())
        .env("REMOTE_USER", &request.key_id)
        .env("HTTP_GIT_PROTOCOL", &request.protocol)
        .env("LSOND_STATE", &state.root)
        .env("LSOND_VAULT", &request.name)
        .env("LSOND_GIT", &state.git)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let hooks_path = state.root.join("hooks");
    let settings = [
        ("core.fsync", "all"),
        ("core.hooksPath", hooks_path.to_str().ok_or("hook path")?),
        ("transfer.fsckObjects", "true"),
        ("receive.fsckObjects", "true"),
        ("receive.denyNonFastForwards", "true"),
        ("receive.denyDeletes", "true"),
        ("receive.maxInputSize", "4294967296"),
        ("receive.autogc", "false"),
        ("http.receivepack", "true"),
    ];
    command.env("GIT_CONFIG_COUNT", settings.len().to_string());
    #[cfg(debug_assertions)]
    for key in ["LSOND_TEST_FAIL_PRE", "LSOND_TEST_FAIL_UPDATE"] {
        if std::env::var_os(key).is_some() {
            command.env(key, "1");
        }
    }
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("LSOND_TEST_PRE_READY") {
        command.env("LSOND_TEST_PRE_READY", path);
    }
    #[cfg(debug_assertions)]
    if let Some(vault) = std::env::var_os("LSOND_TEST_PRE_VAULT") {
        command.env("LSOND_TEST_PRE_VAULT", vault);
    }
    for (index, (key, value)) in settings.iter().enumerate() {
        command
            .env(format!("GIT_CONFIG_KEY_{index}"), key)
            .env(format!("GIT_CONFIG_VALUE_{index}"), value);
    }
    supervise(state, &mut command);
    Ok(command)
}

async fn git_backend(
    state: &State,
    request: &GitRequest,
    input: (File, u64),
    guard: Guard,
) -> Result<(File, Guard)> {
    let root = state.root.clone();
    let mut output =
        File::from_std(tokio::task::spawn_blocking(move || tempfile::tempfile_in(root)).await??);
    let mut command = git_command(state, request, input.1)?;
    git_started()?;
    let mut child = command.spawn()?;
    let pid = child.id().ok_or("child ID")?;
    let mut kill = KillOnDrop(pid, true);
    let writer = feed_git(&mut child, input)?;
    let stdout = child.stdout.take().ok_or("Git stdout")?;
    let transfer: Result<()> = async {
        let limit = MAX_REPLY + cgi::MAX_HEADERS as u64;
        let size = timeout(
            CHILD_TIMEOUT,
            tokio::io::copy(&mut stdout.take(limit + 1), &mut output),
        )
        .await??;
        if size > limit {
            return Err("Git output too large".into());
        }
        timeout(CHILD_TIMEOUT, writer).await???;
        if !timeout(CHILD_TIMEOUT, child.wait()).await??.success() {
            return Err("Git process failed".into());
        }
        Ok(())
    }
    .await;
    if let Err(error) = transfer {
        retire(child, kill, state, &request.name, Arc::new(guard));
        return Err(error);
    }
    kill.1 = false;
    output.flush().await?;
    output.rewind().await?;
    Ok((output, guard))
}

#[cfg(test)]
mod lifecycle;
