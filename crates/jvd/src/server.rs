use crate::{Result, control, hooks};
use bytes::Bytes;
use futures_util::TryStreamExt;
use http_body_util::{BodyExt, Full, StreamBody, combinators::BoxBody};
use hyper::{
    Method, Request, Response, StatusCode,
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
    if let Some(milliseconds) = std::env::var("JVD_TEST_BODY_IDLE_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
    {
        return Duration::from_millis(milliseconds);
    }
    BODY_IDLE
}
fn body_total() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(milliseconds) = std::env::var("JVD_TEST_BODY_TOTAL_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
    {
        return Duration::from_millis(milliseconds);
    }
    BODY_TOTAL
}
fn min_free() -> u64 {
    #[cfg(debug_assertions)]
    if let Some(bytes) = std::env::var("JVD_TEST_MIN_FREE_BYTES")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
    {
        return bytes;
    }
    MIN_FREE
}
fn connection_cap() -> usize {
    #[cfg(debug_assertions)]
    if let Some(cap) = std::env::var("JVD_TEST_CONNECTION_CAP")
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
    if let Some(milliseconds) = std::env::var("JVD_TEST_WRITE_IDLE_MS")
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
async fn stream_test_pause() {
    #[cfg(debug_assertions)]
    if let Some(milliseconds) = std::env::var("JVD_TEST_STREAM_PAUSE_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
    {
        tokio::time::sleep(Duration::from_millis(milliseconds)).await;
    }
}

struct State {
    root: PathBuf,
    git: PathBuf,
    locks: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    waiters: Mutex<HashMap<String, Arc<Semaphore>>>,
    requests: Mutex<HashMap<String, Arc<Semaphore>>>,
    connections: Arc<Semaphore>,
    serve_lock: fs::File,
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
    encoding: String,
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
        reply = reply.header(header::WWW_AUTHENTICATE, "Basic realm=\"jvd\"");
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
fn credential(req: &Request<Incoming>) -> Option<String> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let header = req.headers().get(header::AUTHORIZATION)?.to_str().ok()?;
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
            "hook-pre \"$JVD_STATE\" \"$JVD_VAULT\" \"$JVD_GIT\" \"$REMOTE_USER\"",
        ),
        ("update", "hook-update \"$JVD_STATE\" \"$JVD_VAULT\" \"$@\""),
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

pub async fn serve(state: &Path, address: &str, git: &Path) -> Result<()> {
    let root = control::state(state)?;
    let _ = control::open(&root)?;
    let git = git.canonicalize()?;
    if !git.is_file() || !git.is_absolute() {
        return Err("Git executable required".into());
    }
    let serve_lock = fs::File::open(&root)?;
    serve_lock.try_lock()?;
    clean_interrupted(&root)?;
    hooks_at(&root)?;
    let address: SocketAddr = address.parse()?;
    if !address.ip().is_loopback() {
        return Err("bind only to loopback".into());
    }
    let state = Arc::new(State {
        root,
        git,
        locks: Mutex::new(HashMap::new()),
        waiters: Mutex::new(HashMap::new()),
        requests: Mutex::new(HashMap::new()),
        connections: Arc::new(Semaphore::new(connection_cap())),
        serve_lock,
    });
    let listener = TcpListener::bind(address).await?;
    eprintln!("jvd listening on {}", listener.local_addr()?);
    loop {
        let (stream, _) = match listener.accept().await {
            Ok(connection) => connection,
            Err(error) => {
                eprintln!("jvd accept: {error}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        #[cfg(debug_assertions)]
        if let Some(bytes) = std::env::var("JVD_TEST_SEND_BUFFER_BYTES")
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
        tokio::spawn(async move {
            let _permit = permit;
            let reply_permit = Arc::new(Mutex::new(None));
            let completion_permit = reply_permit.clone();
            let service = hyper::service::service_fn(move |request| {
                let state = state.clone();
                let reply_permit = reply_permit.clone();
                async move { Ok::<_, Infallible>(handle(request, state, reply_permit).await) }
            });
            let mut http = hyper::server::conn::http1::Builder::new();
            http.timer(hyper_util::rt::TokioTimer::new())
                .keep_alive(false)
                .header_read_timeout(HEADER_TIMEOUT);
            let _ = http
                .serve_connection(TokioIo::new(TimedWrite::new(stream)), service)
                .await;
            #[cfg(debug_assertions)]
            if let Some(ms) = std::env::var("JVD_TEST_COMPLETION_PAUSE_MS")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
            {
                if let Some(path) = std::env::var_os("JVD_TEST_COMPLETION_MARKER") {
                    use std::io::Write;
                    if let Err(error) = fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(path)
                        .and_then(|mut file| file.write_all(b"C"))
                    {
                        eprintln!("jvd completion marker: {error}");
                    }
                }
                tokio::time::sleep(Duration::from_millis(ms)).await;
            }
            drop(completion_permit);
        });
    }
}

async fn handle(
    req: Request<Incoming>,
    state: Arc<State>,
    reply_permit: Arc<Mutex<Option<OwnedSemaphorePermit>>>,
) -> Reply {
    match checked(req, state, &reply_permit).await {
        Ok(reply) => reply,
        Err(error) => {
            eprintln!("jvd request: {error}");
            response(StatusCode::INTERNAL_SERVER_ERROR, "Server error\n", None)
        }
    }
}
async fn checked(
    req: Request<Incoming>,
    state: Arc<State>,
    reply_permit: &Mutex<Option<OwnedSemaphorePermit>>,
) -> Result<Reply> {
    let (name, action, query) = match route(req.method(), req.uri().path(), req.uri().query()) {
        Some(route) => route,
        None => return Ok(response(StatusCode::NOT_FOUND, "Not found\n", None)),
    };
    let origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let name_for_lookup = name.clone();
    let origin_for_lookup = origin.clone();
    let credential = credential(&req);
    let root = state.root.clone();
    let lookup = tokio::task::spawn_blocking(move || -> Result<_> {
        let control = control::open(&root)?;
        let known = control::known(&control, &name_for_lookup)?;
        let allowed = match &origin_for_lookup {
            Some(origin) => known && control::allowed_origin(&control, &name_for_lookup, origin)?,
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
            eprintln!("jvd control {name}: {error}");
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
            eprintln!("jvd {name} anonymous 401");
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
    let input = match request_body(req.into_body(), &state.root).await {
        Ok(input) => input,
        Err(error) => {
            eprintln!("jvd request body {name}: {error}");
            return Ok(body_refusal(error.as_ref(), cors));
        }
    };
    let input = if encoding == "gzip" {
        match decode_gzip(input, state.root.clone()).await {
            Ok(input) => input,
            Err(error) => {
                let message = error.to_string();
                return Ok(
                    if message.contains("too large") || message.contains("free space") {
                        body_refusal(error.as_ref(), cors)
                    } else {
                        response(StatusCode::BAD_REQUEST, "Invalid gzip body\n", cors)
                    },
                );
            }
        }
    } else {
        input
    };
    let request = GitRequest {
        name,
        key_id,
        action,
        query,
        content_type,
        encoding: String::new(),
        protocol,
    };
    let log_name = request.name.clone();
    let log_id = request.key_id.clone();
    if matches!(action, Action::Receive) {
        let (mut sender, receiver) = oneshot::channel();
        tokio::spawn(async move {
            let gate = lock(&state, &request.name);
            let _guard = match gate.clone().try_lock_owned() {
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
            let output = git_backend(&state, &request, input).await;
            let result = match output {
                Ok(file) => {
                    let root = state.root.clone();
                    let name = request.name.clone();
                    let flush =
                        tokio::task::spawn_blocking(move || hooks::flush_refs(&root, &name)).await;
                    match flush {
                        Ok(Ok(())) => Ok(file),
                        _ => Err("Flush failed; read main before retry".into()),
                    }
                }
                Err(error) => Err(error),
            };
            let success = result.is_ok();
            let _ = sender.send(result);
            if success && let Err(error) = git_gc(&state, &request.name).await {
                eprintln!("jvd maintenance {}: {error}", request.name);
            }
        });
        let reply = match receiver.await {
            Ok(Ok(file)) => match cgi_reply(file, cors).await {
                Ok(reply) => reply,
                Err(error) => {
                    eprintln!("jvd response {log_name}: {error}");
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
        eprintln!("jvd {log_name} {log_id} {}", reply.status());
        Ok(reply)
    } else {
        let reply = match git_backend_stream(&state, &request, input, cors).await {
            Ok(reply) => reply,
            Err(error) => {
                eprintln!("jvd download {log_name}: {error}");
                response(StatusCode::BAD_GATEWAY, "Git backend failed\n", cors)
            }
        };
        eprintln!("jvd {log_name} {log_id} {}", reply.status());
        Ok(reply)
    }
}

fn body_refusal(error: &(dyn std::error::Error + Send + Sync), origin: Option<&str>) -> Reply {
    let message = error.to_string();
    let (status, body) = if message.contains("too large") || message.contains("body overflow") {
        (StatusCode::PAYLOAD_TOO_LARGE, "Request body too large\n")
    } else if message.contains("free space") || message.contains("No space left on device") {
        (StatusCode::INSUFFICIENT_STORAGE, "Insufficient storage\n")
    } else if message.contains("gzip") || message.contains("deflate") || message.contains("corrupt")
    {
        (StatusCode::BAD_REQUEST, "Invalid gzip body\n")
    } else {
        (StatusCode::REQUEST_TIMEOUT, "Request body refused\n")
    };
    response(status, body, origin)
}

async fn request_body(mut body: Incoming, root: &Path) -> Result<(File, u64)> {
    timeout(body_total(), async move {
        let root = root.to_path_buf();
        let mut output = tokio::task::spawn_blocking({
            let root = root.clone();
            move || tempfile::tempfile_in(root)
        })
        .await??;
        let mut total = 0u64;
        while let Some(frame) = timeout(body_idle(), body.frame())
            .await
            .map_err(|_| "idle request")?
        {
            if let Ok(data) = frame?.into_data() {
                total = total
                    .checked_add(data.len() as u64)
                    .ok_or("body overflow")?;
                if total > hooks::MAX_BODY {
                    return Err("request too large".into());
                }
                output = tokio::task::spawn_blocking({
                    let root = root.clone();
                    move || -> Result<_> {
                        use std::io::Write;
                        if free_bytes(&root)? < min_free() {
                            return Err("insufficient free space".into());
                        }
                        output.write_all(&data)?;
                        Ok(output)
                    }
                })
                .await??;
            }
        }
        let output = tokio::task::spawn_blocking(move || -> Result<_> {
            use std::io::{Seek, Write};
            output.flush()?;
            output.rewind()?;
            Ok(output)
        })
        .await??;
        Ok((File::from_std(output), total))
    })
    .await
    .map_err(|_| io::Error::other("request deadline exceeded"))?
}

fn free_bytes(path: &Path) -> Result<u64> {
    let path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())?;
    let mut info = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    if unsafe { libc::statvfs(path.as_ptr(), info.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    let info = unsafe { info.assume_init() };
    Ok(available_bytes(info.f_bavail, info.f_frsize))
}

fn available_bytes(blocks: impl Into<u64>, size: u64) -> u64 {
    blocks.into().saturating_mul(size)
}

#[test]
fn available_space_above_four_gib() {
    assert_eq!(available_bytes(2_097_152u32, 4096), 8u64 << 30);
}

async fn decode_gzip(input: (File, u64), root: PathBuf) -> Result<(File, u64)> {
    let compressed = input.0.into_std().await;
    let (file, total) =
        tokio::task::spawn_blocking(move || decode_gzip_file(compressed, &root, hooks::MAX_BODY))
            .await??;
    Ok((File::from_std(file), total))
}

fn decode_gzip_file(compressed: fs::File, root: &Path, max: u64) -> Result<(fs::File, u64)> {
    use std::io::{Read, Seek, Write};
    let mut reader = flate2::read::MultiGzDecoder::new(compressed);
    let mut output = tempfile::tempfile_in(root)?;
    let mut total = 0u64;
    let mut chunk = [0u8; 32 * 1024];
    loop {
        let read = reader.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        total = total.checked_add(read as u64).ok_or("body overflow")?;
        if total > max {
            return Err("inflated request too large".into());
        }
        if free_bytes(root)? < min_free() {
            return Err("insufficient free space".into());
        }
        output.write_all(&chunk[..read])?;
    }
    output.rewind()?;
    Ok((output, total))
}

fn kill_group(pid: u32) {
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
}
async fn wait_group_gone(pid: u32) -> Result<()> {
    for _ in 0..500 {
        if unsafe { libc::kill(-(pid as i32), 0) } != 0 {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Err("Git process group remained".into())
}
fn git_started() -> Result<()> {
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("JVD_TEST_GIT_STARTED") {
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
        if !entry.path().join("objects").is_dir() {
            continue;
        }
        clean_main_lock(root, name)?;
        let incoming = entry.path().join("objects");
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
    }
    Ok(())
}

async fn git_gc(state: &State, name: &str) -> Result<()> {
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("JVD_TEST_GC_READY") {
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
    let mut command = Command::new(&state.git);
    command
        .args([
            "-c",
            "core.fsync=all",
            "-c",
            "gc.autoDetach=false",
            "gc",
            "--auto",
        ])
        .current_dir(state.root.join("repos").join(format!("{name}.git")))
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    command.as_std_mut().process_group(0);
    let fd = state.serve_lock.as_raw_fd();
    unsafe {
        command.as_std_mut().pre_exec(move || {
            if libc::dup2(fd, 3) < 0 || libc::fcntl(3, libc::F_SETFD, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    let pid = child.id().ok_or("maintenance child ID")?;
    let mut kill = KillOnDrop(pid, true);
    match timeout(CHILD_TIMEOUT, child.wait()).await {
        Ok(Ok(status)) => {
            kill.1 = false;
            if status.success() {
                Ok(())
            } else {
                Err("Git maintenance failed".into())
            }
        }
        _ => {
            kill_group(pid);
            let _ = child.wait().await;
            kill.1 = false;
            Err("Git maintenance failed".into())
        }
    }
}

async fn git_backend_stream(
    state: &State,
    request: &GitRequest,
    input: (File, u64),
    origin: Option<&str>,
) -> Result<Reply> {
    let mut command = git_command(state, request, input.1)?;
    git_started()?;
    let mut child = command.spawn()?;
    let pid = child.id().ok_or("Git child ID")?;
    let mut kill = KillOnDrop(pid, true);
    let mut stdin = child.stdin.take().ok_or("Git stdin")?;
    let mut source = input.0;
    let writer = tokio::spawn(async move {
        let result = tokio::io::copy(&mut source, &mut stdin).await;
        drop(stdin);
        result
    });
    let mut stdout = child.stdout.take().ok_or("Git stdout")?;
    let mut prefix = Vec::new();
    let split = loop {
        if let Some(at) = prefix.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
            break at;
        }
        if prefix.len() >= 16 * 1024 {
            kill_group(pid);
            let _ = child.wait().await;
            kill.1 = false;
            return Err("CGI headers too large".into());
        }
        let mut chunk = [0u8; 1024];
        let read = timeout(CHILD_TIMEOUT, stdout.read(&mut chunk)).await??;
        if read == 0 {
            kill_group(pid);
            let _ = child.wait().await;
            kill.1 = false;
            return Err("CGI headers missing".into());
        }
        prefix.extend_from_slice(&chunk[..read]);
    };
    let (status, content_type) = cgi_headers(&prefix[..split])?;
    let initial = Bytes::copy_from_slice(&prefix[split + 4..]);
    let (sender, receiver) = tokio::sync::mpsc::channel::<io::Result<Bytes>>(8);
    let audit_name = request.name.clone();
    let audit_id = request.key_id.clone();
    tokio::spawn(async move {
        let mut kill = kill;
        let result: Result<()> = async {
            let mut first_sent = false;
            if !initial.is_empty() {
                timeout(body_idle(), sender.send(Ok(initial))).await??;
                first_sent = true;
                stream_test_pause().await;
            }
            let mut buffer = vec![0u8; 32 * 1024];
            loop {
                let read = timeout(body_idle(), stdout.read(&mut buffer)).await??;
                if read == 0 {
                    break;
                }
                timeout(
                    body_idle(),
                    sender.send(Ok(Bytes::copy_from_slice(&buffer[..read]))),
                )
                .await??;
                if !first_sent {
                    first_sent = true;
                    stream_test_pause().await;
                }
            }
            let _ = timeout(CHILD_TIMEOUT, writer).await??;
            let status = timeout(CHILD_TIMEOUT, child.wait()).await??;
            kill.1 = false;
            if !status.success() {
                return Err("Git process failed".into());
            }
            Ok(())
        }
        .await;
        if let Err(error) = result {
            if kill.1 {
                kill_group(pid);
                let _ = child.wait().await;
                kill.1 = false;
            }
            eprintln!("jvd {audit_name} {audit_id} download failed: {error}");
            let _ = sender.send(Err(io::Error::other(error.to_string()))).await;
        } else {
            eprintln!("jvd {audit_name} {audit_id} download complete");
        }
    });
    let stream = futures_util::stream::unfold(receiver, |mut receiver| async move {
        receiver
            .recv()
            .await
            .map(|frame| (frame.map(Frame::data), receiver))
    });
    let mut reply = Response::builder()
        .status(status)
        .header(header::VARY, "Origin")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::CONTENT_TYPE, content_type);
    if let Some(origin) = origin {
        reply = reply.header(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    }
    Ok(reply.body(BodyExt::boxed(StreamBody::new(stream)))?)
}

fn cgi_headers(bytes: &[u8]) -> Result<(StatusCode, String)> {
    let header = std::str::from_utf8(bytes)?;
    let mut status = StatusCode::OK;
    let mut content_type = "application/octet-stream".to_owned();
    for line in header.split("\r\n") {
        if let Some(value) = line.strip_prefix("Status: ") {
            status = StatusCode::from_bytes(value.as_bytes().get(..3).ok_or("CGI status")?)?;
        }
        if let Some(value) = line.strip_prefix("Content-Type: ") {
            content_type = value.to_owned();
        }
    }
    Ok((status, content_type))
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
        .env("HTTP_CONTENT_ENCODING", &request.encoding)
        .env("JVD_STATE", &state.root)
        .env("JVD_VAULT", &request.name)
        .env("JVD_GIT", &state.git)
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
    for key in ["JVD_TEST_FAIL_PRE", "JVD_TEST_FAIL_UPDATE"] {
        if std::env::var_os(key).is_some() {
            command.env(key, "1");
        }
    }
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("JVD_TEST_PRE_READY") {
        command.env("JVD_TEST_PRE_READY", path);
    }
    #[cfg(debug_assertions)]
    if let Some(vault) = std::env::var_os("JVD_TEST_PRE_VAULT") {
        command.env("JVD_TEST_PRE_VAULT", vault);
    }
    for (index, (key, value)) in settings.iter().enumerate() {
        command
            .env(format!("GIT_CONFIG_KEY_{index}"), key)
            .env(format!("GIT_CONFIG_VALUE_{index}"), value);
    }
    command.as_std_mut().process_group(0);
    let fd = state.serve_lock.as_raw_fd();
    unsafe {
        command.as_std_mut().pre_exec(move || {
            if libc::dup2(fd, 3) < 0 || libc::fcntl(3, libc::F_SETFD, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(command)
}

async fn git_backend(state: &State, request: &GitRequest, input: (File, u64)) -> Result<File> {
    let root = state.root.clone();
    let mut output =
        File::from_std(tokio::task::spawn_blocking(move || tempfile::tempfile_in(root)).await??);
    let mut command = git_command(state, request, input.1)?;
    git_started()?;
    let mut child = command.spawn()?;
    let pid = child.id().ok_or("child ID")?;
    let mut kill = KillOnDrop(pid, true);
    let mut stdin = child.stdin.take().ok_or("Git stdin")?;
    let mut source = input.0;
    let writer = tokio::spawn(async move {
        let result = tokio::io::copy(&mut source, &mut stdin).await;
        drop(stdin);
        result
    });
    let stdout = child.stdout.take().ok_or("Git stdout")?;
    let copied = match timeout(
        CHILD_TIMEOUT,
        tokio::io::copy(&mut stdout.take(MAX_REPLY + 16 * 1024 + 1), &mut output),
    )
    .await
    {
        Ok(Ok(size)) => size,
        _ => {
            kill_group(pid);
            let _ = child.wait().await;
            kill.1 = false;
            wait_group_gone(pid).await?;
            clean_main_lock(&state.root, &request.name)?;
            return Err("Git output stalled".into());
        }
    };
    if copied > MAX_REPLY + 16 * 1024 {
        kill_group(pid);
        let _ = child.wait().await;
        kill.1 = false;
        wait_group_gone(pid).await?;
        clean_main_lock(&state.root, &request.name)?;
        return Err("Git output too large".into());
    }
    if !matches!(timeout(CHILD_TIMEOUT, writer).await, Ok(Ok(Ok(_)))) {
        kill_group(pid);
        let _ = child.wait().await;
        kill.1 = false;
        wait_group_gone(pid).await?;
        clean_main_lock(&state.root, &request.name)?;
        return Err("Git input failed".into());
    }
    let status = match timeout(CHILD_TIMEOUT, child.wait()).await {
        Ok(Ok(status)) => status,
        _ => {
            kill_group(pid);
            let _ = child.wait().await;
            kill.1 = false;
            wait_group_gone(pid).await?;
            clean_main_lock(&state.root, &request.name)?;
            return Err("Git process stalled".into());
        }
    };
    kill.1 = false;
    if !status.success() {
        kill_group(pid);
        wait_group_gone(pid).await?;
        clean_main_lock(&state.root, &request.name)?;
        return Err("Git process failed".into());
    }
    output.flush().await?;
    output.rewind().await?;
    Ok(output)
}

async fn cgi_reply(mut file: File, origin: Option<&str>) -> Result<Reply> {
    let size = file.metadata().await?.len();
    let mut prefix = Vec::new();
    let split = loop {
        if let Some(at) = prefix.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
            break at;
        }
        if prefix.len() >= 16 * 1024 {
            return Err("CGI headers too large".into());
        }
        let mut chunk = [0u8; 1024];
        let read = file.read(&mut chunk).await?;
        if read == 0 {
            return Err("CGI headers missing".into());
        }
        prefix.extend_from_slice(&chunk[..read]);
    };
    let (status, content_type) = cgi_headers(&prefix[..split])?;
    let body_at = (split + 4) as u64;
    file.seek(std::io::SeekFrom::Start(body_at)).await?;
    let stream = ReaderStream::new(file).map_ok(Frame::data);
    let body = BodyExt::boxed(StreamBody::new(stream));
    let mut reply = Response::builder()
        .status(status)
        .header(header::VARY, "Origin")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, size - body_at);
    if let Some(origin) = origin {
        reply = reply.header(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    }
    Ok(reply.body(body)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Seek, Write};

    #[test]
    fn inflated_body_stops_at_bound() {
        let root = tempfile::tempdir().unwrap();
        let compressed = tempfile::tempfile_in(root.path()).unwrap();
        let mut writer = flate2::write::GzEncoder::new(compressed, flate2::Compression::fast());
        writer.write_all(&[b'x'; 4096]).unwrap();
        let mut compressed = writer.finish().unwrap();
        compressed.rewind().unwrap();
        assert!(decode_gzip_file(compressed.try_clone().unwrap(), root.path(), 4095).is_err());
        compressed.rewind().unwrap();
        let (_, size) = decode_gzip_file(compressed, root.path(), 4096).unwrap();
        assert_eq!(size, 4096);
    }
}
