use super::*;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering::SeqCst},
    },
    thread,
    time::Duration,
};

#[derive(Default)]
struct State {
    lost: AtomicBool,
    hold: std::sync::Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    truncated: AtomicBool,
    refusal: AtomicBool,
    race: AtomicBool,
    pack: std::sync::Mutex<Option<Vec<u8>>>,
    upload: AtomicUsize,
    posts: AtomicUsize,
    full: AtomicBool,
    download: AtomicUsize,
    requests: AtomicUsize,
    competitor: std::sync::Mutex<Option<std::path::PathBuf>>,
    status: AtomicU16,
    stop: AtomicBool,
}
pub(crate) struct Host {
    root: tempfile::TempDir,
    addr: SocketAddr,
    state: Arc<State>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Host {
    pub fn new(algo: &str) -> Self {
        Self::listen(algo, TcpListener::bind("127.0.0.1:0").unwrap())
    }
    pub fn listen(algo: &str, listener: TcpListener) -> Self {
        let root = tempfile::tempdir().unwrap();
        git(
            root.path(),
            &[
                "init",
                "--bare",
                "-b",
                "main",
                &format!("--object-format={algo}"),
                "v.git",
            ],
        );
        git(
            &root.path().join("v.git"),
            &["config", "http.receivepack", "true"],
        );
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(State::default());
        let control = state.clone();
        let path = root.path().to_owned();
        let worker = thread::spawn(move || {
            for conn in listener.incoming() {
                if control.stop.load(SeqCst) {
                    break;
                }
                serve(conn.unwrap(), &path, &control);
            }
        });
        Self {
            root,
            addr,
            state,
            worker: Some(worker),
        }
    }
    pub fn remote(&self) -> Remote {
        Remote::new(&format!("http://{}/v.git", self.addr), "fixture").unwrap()
    }
    pub fn head(&self) -> String {
        String::from_utf8(git(&self.root.path().join("v.git"), &["rev-parse", "main"]))
            .unwrap()
            .trim()
            .into()
    }
    pub fn port(&self) -> u16 {
        self.addr.port()
    }
    pub fn ignore_have(&self) {
        self.state.full.store(true, SeqCst);
    }
    pub fn requests(&self) -> usize {
        self.state.requests.load(SeqCst)
    }
    pub fn received(&self) -> usize {
        self.state.download.load(SeqCst)
    }
    pub fn posts(&self) -> usize {
        self.state.posts.load(SeqCst)
    }
    pub fn push_first(&self, path: &Path) {
        *self.state.competitor.lock().unwrap() = Some(path.to_owned());
    }
    pub fn upload_bytes(&self) -> usize {
        self.state.upload.load(SeqCst)
    }
    pub fn truncate_reply(&self) {
        self.state.truncated.store(true, SeqCst)
    }
    pub fn hold_reply(&self) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (ready, paused) = std::sync::mpsc::channel();
        let (release, wait) = std::sync::mpsc::channel();
        *self.state.hold.lock().unwrap() = Some((ready, wait));
        (paused, release)
    }
    pub fn lose_reply(&self) {
        self.state.lost.store(true, SeqCst)
    }
    pub fn refuse_push(&self) {
        self.state.refusal.store(true, SeqCst)
    }
    pub fn report_race(&self) {
        self.state.race.store(true, SeqCst)
    }
    pub fn replace_pack(&self, pack: Vec<u8>) {
        *self.state.pack.lock().unwrap() = Some(pack);
    }
    pub fn add_merge(&self) {
        let dir = self.root.path().join("v.git");
        let merge = git(
            &dir,
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit-tree",
                "main^{tree}",
                "-p",
                "main",
                "-p",
                "main^",
                "-m",
                "merge",
            ],
        );
        git(
            &dir,
            &[
                "update-ref",
                "refs/heads/main",
                std::str::from_utf8(&merge).unwrap().trim(),
            ],
        );
    }
    pub fn status(&self, s: u16) {
        self.state.status.store(s, SeqCst)
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        self.state.stop.store(true, SeqCst);
        let _ = TcpStream::connect(self.addr);
        let joined = self.worker.take().unwrap().join();
        if !thread::panicking() {
            joined.unwrap()
        }
    }
}

fn serve(mut stream: TcpStream, root: &Path, state: &State) {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut input = BufReader::new(&stream);
    let mut line = String::new();
    input.read_line(&mut line).unwrap();
    let mut tokens = line.split_whitespace();
    let method = tokens.next().unwrap();
    let target = tokens.next().unwrap();
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut headers = std::collections::HashMap::new();
    for line in input.by_ref().lines() {
        let s = line.unwrap();
        if s.is_empty() {
            break;
        }
        let (k, v) = s.split_once(':').unwrap();
        headers.insert(k.to_lowercase(), v.trim().to_owned());
    }
    assert_eq!(
        headers["authorization"],
        "Basic eC1hY2Nlc3MtdG9rZW46Zml4dHVyZQ=="
    );
    let mut body = Vec::new();
    if headers.contains_key("transfer-encoding") {
        loop {
            let mut s = String::new();
            input.read_line(&mut s).unwrap();
            let n = usize::from_str_radix(s.trim(), 16).unwrap();
            input
                .by_ref()
                .take(n as u64)
                .read_to_end(&mut body)
                .unwrap();
            input.read_exact(&mut [0; 2]).unwrap();
            if n == 0 {
                break;
            }
        }
    } else if let Some(size) = headers.get("content-length") {
        input
            .take(size.parse().unwrap())
            .read_to_end(&mut body)
            .unwrap();
    }
    if method == "POST" && path.ends_with("git-receive-pack") {
        state.posts.fetch_add(1, SeqCst);
        if let Some(path) = state.competitor.lock().unwrap().take() {
            // Advance main after the advertisement, before Git checks the old ID.
            git(
                &path,
                &["push", root.join("v.git").to_str().unwrap(), "main"],
            );
        }
        state.upload.store(body.len(), SeqCst);
    }
    let status = state.status.load(SeqCst);
    if status != 0 {
        write!(
            stream,
            "HTTP/1.1 {status} Error\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
        )
        .unwrap();
        return;
    }
    if path.ends_with("git-upload-pack")
        && let Some(pack) = state.pack.lock().unwrap().take()
    {
        write!(stream,"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/x-git-upload-pack-result\r\n\r\n0008NAK\n{:04x}\x01",pack.len()+5).unwrap();
        stream.write_all(&pack).unwrap();
        stream.write_all(b"0000").unwrap();
        return;
    }
    if path.ends_with("git-receive-pack") && state.refusal.swap(false, SeqCst) {
        return refuse(stream);
    }
    let download = method == "POST" && path.ends_with("git-upload-pack");
    if download {
        state.requests.fetch_add(1, SeqCst);
    }
    if download && state.full.swap(false, SeqCst) {
        let first = body.windows(5).position(|s| s == b"have ").unwrap() - 4;
        body.truncate(first);
        body.extend_from_slice(b"0009done\n");
    }
    let mut git = Command::new("git")
        .arg("http-backend")
        .env("GIT_PROJECT_ROOT", root)
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("REMOTE_USER", "fixture")
        .env("PATH_INFO", path)
        .env("QUERY_STRING", query)
        .env("REQUEST_METHOD", method)
        .env(
            "CONTENT_TYPE",
            headers.get("content-type").map_or("", String::as_str),
        )
        .env("CONTENT_LENGTH", body.len().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = git.stdin.take().unwrap();
    let writer = thread::spawn(move || stdin.write_all(&body));
    let reply = git.wait_with_output().unwrap();
    writer.join().unwrap().unwrap();
    assert!(reply.status.success());
    if download {
        state.download.store(reply.stdout.len(), SeqCst);
    }
    if method == "POST" && state.race.swap(false, SeqCst) {
        return refuse(stream);
    }
    if method == "POST"
        && let Some((ready, wait)) = state.hold.lock().unwrap().take()
    {
        let _ = ready.send(());
        let _ = wait.recv_timeout(Duration::from_secs(10));
        return;
    }
    if method == "POST" && state.lost.swap(false, SeqCst) {
        return;
    }
    stream
        .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n")
        .unwrap();
    let bytes = if method == "POST" && state.truncated.swap(false, SeqCst) {
        reply.stdout.strip_suffix(b"0000").unwrap()
    } else {
        &reply.stdout
    };
    stream.write_all(bytes).unwrap();
}

fn refuse(mut stream: TcpStream) {
    let message = "ng refs/heads/main denied\n";
    write!(stream,"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/x-git-receive-pack-result\r\n\r\n000eunpack ok\n{:04x}{message}0000",message.len()+4).unwrap();
}

impl Host {
    // Put another vault's tree on top of the original shared history.
    pub fn graft(&self, source: &Path) {
        let dir = self.root.path().join("v.git");
        git(&dir, &["fetch", source.to_str().unwrap(), "main"]);
        let commit = git(
            &dir,
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit-tree",
                "FETCH_HEAD^{tree}",
                "-p",
                "main",
                "-m",
                "fixture",
            ],
        );
        git(
            &dir,
            &[
                "update-ref",
                "refs/heads/main",
                std::str::from_utf8(&commit).unwrap().trim(),
            ],
        );
    }
}
