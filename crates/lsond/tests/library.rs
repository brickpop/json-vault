use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::net::SocketAddr;
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn cli(command: &str, root: &Path) -> Command {
    let mut process = Command::new(env!("CARGO_BIN_EXE_lsond"));
    process.arg(command).arg(root);
    process
}

#[test]
fn init_requires_an_empty_folder() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let file = root.join(".keep");
    fs::write(&file, b"keep").unwrap();
    fs::set_permissions(root, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!cli("init", root).output().unwrap().status.success());
    assert_eq!(fs::read(&file).unwrap(), b"keep");
    assert_eq!(fs::read_dir(root).unwrap().count(), 1);
    assert_eq!(
        fs::metadata(root).unwrap().permissions().mode() & 0o777,
        0o755
    );
    fs::remove_file(file).unwrap();
    assert!(cli("init", root).output().unwrap().status.success());
    assert_eq!(
        fs::metadata(root).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert!(!cli("init", root).output().unwrap().status.success());
}

#[test]
fn serve_checks_privacy_before_writing_hooks() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    assert!(cli("init", root).output().unwrap().status.success());
    fs::set_permissions(root, fs::Permissions::from_mode(0o755)).unwrap();
    // A non-loopback address also prevents a broken check from hanging the test.
    let output = cli("serve", root).arg("0.0.0.0:0").output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("chmod 700"));
    assert_eq!(fs::read_dir(root.join("hooks")).unwrap().count(), 0);
    assert_eq!(
        fs::metadata(root).unwrap().permissions().mode() & 0o777,
        0o755
    );
}

fn git() -> std::path::PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("git"))
        .find(|path| path.is_file())
        .expect("Git is required")
}
const INFO: &str = "/networth.git/info/refs?service=git-receive-pack";

fn issue(root: &Path, name: &str) -> (String, String) {
    let output = cli("issue-key", root)
        .args([name, "example"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let line = String::from_utf8(output.stdout).unwrap();
    let (id, key) = line.trim().split_once(' ').unwrap();
    let auth = STANDARD.encode(format!("device:{key}"));
    (id.into(), format!("Authorization: Basic {auth}\r\n"))
}

async fn get(address: SocketAddr, path: &str, auth: &str, origin: &str) -> String {
    tokio::time::timeout(std::time::Duration::from_secs(45), async {
        let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let request = format!("GET {path} HTTP/1.1\r\nHost: other.example\r\n{auth}{origin}\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes).await.unwrap();
        let response = String::from_utf8_lossy(&bytes);
        response.split_once("\r\n\r\n").unwrap().0.to_string()
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn standalone_origin_comes_from_the_listener() {
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, BufReader};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    lsond::init(root).unwrap();
    lsond::add_vault(root, "networth", "sha256", &git()).unwrap();
    let (_, auth) = issue(root, "networth");
    let mut child = tokio::process::Command::from(cli("serve", root))
        .kill_on_drop(true)
        .arg("127.0.0.1:0")
        .arg(git())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut log = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    tokio::time::timeout(std::time::Duration::from_secs(10), log.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    let address = line
        .trim()
        .strip_prefix("lsond listening on ")
        .unwrap()
        .parse()
        .unwrap();
    let own = format!("Origin: http://{address}\r\n");
    let allowed = get(address, INFO, &auth, &own).await;
    let denied = get(address, INFO, &auth, "Origin: https://other.example\r\n").await;
    child.kill().await.unwrap();
    assert!(allowed.starts_with("HTTP/1.1 200"), "{allowed}");
    assert!(denied.starts_with("HTTP/1.1 403"), "{denied}");
}

#[tokio::test]
async fn embedded_site() {
    use hyper::{HeaderMap, Response};
    use lsond::Server;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let git = &git();
    lsond::init(root).unwrap();
    for name in ["networth", "second"] {
        lsond::add_vault(root, name, "sha256", git).unwrap();
    }
    lsond::set_origin(root, "networth", "https://other.example", true).unwrap();
    let (id, auth) = issue(root, "networth");
    let (_, other) = issue(root, "second");
    let listen = "127.0.0.1:0".parse().unwrap();
    assert!(
        Server::bind(root, listen, git, Some("http://remote.example"))
            .await
            .is_err()
    );
    let server = Server::bind(root, listen, git, Some("https://app.example"))
        .await
        .unwrap();
    assert_eq!(server.origin(), "https://app.example");
    let address = server.local_addr();
    assert!(Server::bind(root, listen, git, None).await.is_err());
    let mut competing = tokio::process::Command::from(cli("serve", root));
    competing.arg("127.0.0.1:0").arg(git).kill_on_drop(true);
    let output = tokio::time::timeout(std::time::Duration::from_secs(10), competing.output())
        .await
        .unwrap()
        .unwrap();
    assert!(!output.status.success());
    let mut headers = HeaderMap::new();
    headers.insert("x-content-type-options", "nosniff".parse().unwrap());
    let task = tokio::spawn(server.run(headers, |req, keys| async move {
        let status = match req.uri.path() {
            "/" => 200,
            "/slow" => std::future::pending().await,
            "/price" if keys.valid("networth", &req.headers).await.unwrap() => 200,
            "/price" => 401,
            _ => 418,
        };
        Response::builder()
            .status(status)
            .header("x-content-type-options", "callback")
            .body(bytes::Bytes::new())
            .unwrap()
    }));
    let own = "Origin: https://app.example\r\n";
    let repeated = auth.repeat(2);
    let local = format!("Origin: http://{address}\r\n");
    for (path, key, origin, status) in [
        ("/slow", "", "", 503),
        ("/", "", "", 200),
        (INFO, &auth, own, 200),
        (INFO, "", own, 401),
        (INFO, &repeated, own, 401),
        ("/price", &repeated, own, 401),
        (INFO, &auth, local.as_str(), 403),
        (INFO, &auth, "Origin: https://other.example\r\n", 200),
        (INFO, &auth, "Origin: https://foreign.example\r\n", 403),
        (INFO, &auth, "Origin: https://é.example\r\n", 403),
        (INFO, &other, own, 401),
        (
            INFO,
            &auth,
            "Origin: https://app.example\r\nOrigin: https://other.example\r\n",
            403,
        ),
        (
            "/second.git/info/refs?service=git-receive-pack",
            &other,
            "",
            200,
        ),
        ("/networth.git/unknown", &auth, "", 404),
        ("/price", &auth, own, 200),
        ("/price", &other, own, 401),
        ("/price", "", own, 401),
    ] {
        let reply = get(address, path, key, origin).await;
        assert!(
            reply.starts_with(&format!("HTTP/1.1 {status}")),
            "{path} {reply}"
        );
        assert_eq!(
            reply
                .lines()
                .filter(|line| line.starts_with("x-content-type-options:"))
                .collect::<Vec<_>>(),
            ["x-content-type-options: nosniff"]
        );
        if path == INFO && status == 200 {
            let expected = origin.trim().strip_prefix("Origin: ").unwrap();
            assert!(reply.contains(&format!("access-control-allow-origin: {expected}")));
        }
    }
    lsond::revoke_key(root, &id).unwrap();
    assert!(
        get(address, "/price", &auth, own)
            .await
            .starts_with("HTTP/1.1 401")
    );
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
}

#[tokio::test]
async fn serve_never_initializes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("missing");
    let listen = "127.0.0.1:0".parse().unwrap();
    let git = git();
    let bind = || lsond::Server::bind(&root, listen, &git, None);
    assert!(bind().await.err().unwrap().to_string().contains("init"));
    assert!(!root.exists());
    fs::create_dir(&root).unwrap();
    for (mode, diagnostic) in [
        (0o755, "chmod 700"),
        (0o700, "missing control data"),
        (0o2700, "missing control data"),
    ] {
        fs::set_permissions(&root, fs::Permissions::from_mode(mode)).unwrap();
        let before = fs::metadata(&root).unwrap().permissions();
        assert!(bind().await.err().unwrap().to_string().contains(diagnostic));
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        assert_eq!(fs::metadata(&root).unwrap().permissions(), before);
    }
}

#[tokio::test]
async fn common_headers_cannot_override_cors() {
    let dir = tempfile::tempdir().unwrap();
    lsond::init(dir.path()).unwrap();
    for name in [
        "vary",
        "access-control-allow-origin",
        "access-control-allow-credentials",
    ] {
        let server = lsond::Server::bind(dir.path(), "127.0.0.1:0".parse().unwrap(), &git(), None)
            .await
            .unwrap();
        let mut headers = hyper::HeaderMap::new();
        headers.insert(name, "*".parse().unwrap());
        let run = server.run(headers, |_, _| async { unreachable!() });
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), run)
                .await
                .unwrap()
                .is_err()
        );
    }
}
