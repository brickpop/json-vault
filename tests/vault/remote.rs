use super::*;
use lsondb::Remote;
use std::io::ErrorKind;

#[test]
fn literal_addresses_only() {
    for url in [
        "http://localhost/v",
        "http://127.1/v",
        "http://0x7f000001/v",
        "http://127.0.0.1.example/v",
        "http://[::ffff:127.0.0.1]/v",
        "http://[::1]@example.org/v",
        "http://127.0.0.1\\@example.org/v",
        "https://key@host/v",
        "https://host/v?",
        "https://host/v#x",
        "file:///tmp/v",
        "ssh://example.org/v",
        "https:///host",
        "https://example.org/v\n",
    ] {
        assert!(
            matches!(
                Remote::new(url, "fixture"),
                Err(VaultError::Io(ErrorKind::InvalidInput))
            ),
            "{url}"
        );
    }
    for url in [
        "http://127.0.0.1:8000/v",
        "http://[::1]:8000/v",
        "https://example.org/org/v.git",
    ] {
        Remote::new(url, "fixture").unwrap();
    }
}

#[path = "remote/server.rs"]
pub(super) mod server;
use server::Host;

#[test]
fn push_and_restore() {
    for (format, algo) in [
        (ObjectFormat::Sha1, "sha1"),
        (ObjectFormat::Sha256, "sha256"),
    ] {
        let host = Host::new(algo);
        let r = host.remote();
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("v");
        let q = tmp.path().join("copy");
        let options = || {
            if format == ObjectFormat::Sha1 {
                Options::plain()
            } else {
                Options::password("private".into())
            }
        };
        assert!(matches!(
            Vault::download(&r, &p, schema(), options()),
            Err(VaultError::NotFound)
        ));
        let v = Vault::create(&p, schema(), options(), format).unwrap();
        put(&v, "saved");
        let a = v.save().unwrap();
        put(&v, "not saved");
        host.lose_reply();
        assert!(matches!(v.push(&r), Err(VaultError::Io(_))));
        assert_eq!(host.head(), a.to_string());
        assert!(host.upload_bytes() > 0);
        assert_eq!(host.posts(), 1);
        assert_eq!(v.push(&r), Ok(a));
        assert_eq!(host.posts(), 1);
        if format == ObjectFormat::Sha256 {
            assert!(matches!(
                Vault::download(&r, &q, schema(), Options::password("wrong".into())),
                Err(VaultError::Password)
            ));
            assert!(!q.exists());
            assert_eq!(tmp.path().read_dir().unwrap().count(), 1);
        }
        let other = Vault::download(&r, &q, schema(), options()).unwrap();
        assert_eq!(get(&other), "saved");
        assert_eq!(other.head(), a);
        assert!(matches!(
            Vault::download(&r, &q, schema(), options()),
            Err(VaultError::Exists)
        ));
        put(&other, "second");
        let b = other.save().unwrap();
        host.truncate_reply();
        assert!(matches!(other.push(&r), Err(VaultError::Io(_))));
        assert_eq!(host.head(), b.to_string());
        v.save().unwrap();
        assert_eq!(v.push(&r), Err(VaultError::Conflict));
        assert_eq!(host.posts(), 2);
        assert_eq!(get(&v), "not saved");
        put(&other, "third");
        other.save().unwrap();
        other.push(&r).unwrap();
        let dest = tmp.path().join("third");
        let copy = Vault::download(&r, &dest, schema(), options()).unwrap();
        assert_eq!(get(&copy), "third");
        assert_eq!(copy.head(), other.head());
        git(&dest, &["fsck", "--strict"]);
        assert!(
            !std::fs::read_to_string(dest.join("config"))
                .unwrap()
                .contains("fixture")
        );
    }
}

#[test]
fn denied() {
    let dir = tempfile::tempdir().unwrap();
    for status in [401, 403, 404] {
        let host = Host::new("sha1");
        host.status(status);
        let p = dir.path().join("copy");
        assert!(
            matches!(
                Vault::download(&host.remote(), &p, schema(), Options::plain()),
                Err(VaultError::Denied)
            ),
            "{status}"
        );
        assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    }
}

#[test]
fn loopback_ignores_proxy() {
    const CHILD: &str = "LSONDB_LOOPBACK_TEST";
    if std::env::var_os(CHILD).is_some() {
        let mut hosts = vec![Host::new("sha1")];
        if let Ok(listener) = std::net::TcpListener::bind("[::1]:0") {
            hosts.push(Host::listen("sha1", listener));
        }
        for host in hosts {
            let dir = tempfile::tempdir().unwrap();
            assert!(matches!(
                Vault::download(
                    &host.remote(),
                    &dir.path().join("v"),
                    schema(),
                    Options::plain()
                ),
                Err(VaultError::NotFound)
            ));
        }
        return;
    }
    let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", proxy.local_addr().unwrap());
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "remote::loopback_ignores_proxy"])
        .env(CHILD, "1")
        .env("http_proxy", &url)
        .env("HTTP_PROXY", &url)
        .env("no_proxy", "")
        .env("NO_PROXY", "")
        .output()
        .unwrap();
    proxy.set_nonblocking(true).unwrap();
    assert_eq!(proxy.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"));
}

#[test]
fn push_uses_the_callers_saved_head() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("v");
    let v = Vault::create(&p, schema(), Options::plain(), ObjectFormat::Sha1).unwrap();
    let other = Vault::open(&p, schema(), Options::plain()).unwrap();
    put(&other, "later");
    other.save().unwrap();
    let host = Host::new("sha1");
    assert_eq!(v.push(&host.remote()), Ok(v.head()));
    assert_eq!(host.head(), v.head().to_string());
    assert_eq!(other.push(&host.remote()), Ok(other.head()));
    assert_eq!(host.head(), other.head().to_string());
    assert_eq!(v.push(&host.remote()), Err(VaultError::Conflict));
}

#[cfg(target_os = "linux")]
#[test]
fn tls_trust() {
    // Isolate the temporary trust store from all other tests.
    if let Ok(port) = std::env::var("LSONDB_TLS_TEST_PORT") {
        let port: u16 = port.parse().unwrap();
        let r = Remote::new(&format!("https://127.0.0.1:{port}/v"), "fixture").unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let result = Vault::download(&r, &tmp.path().join("v"), schema(), Options::plain());
        if std::env::var_os("LSONDB_TLS_TRUST").is_some() {
            assert!(matches!(result, Err(VaultError::Denied)));
        } else {
            assert!(matches!(result, Err(VaultError::Io(_))));
        }
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let status = Command::new("python3")
        .arg("-I")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vault/remote/tls.py"))
        .arg(std::env::current_exe().unwrap())
        .current_dir(tmp.path())
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn refused_update_uses_the_actual_host_head() {
    let host = Host::new("sha1");
    let r = host.remote();
    let tmp = tempfile::tempdir().unwrap();
    let v = Vault::create(
        &tmp.path().join("v"),
        schema(),
        Options::plain(),
        ObjectFormat::Sha1,
    )
    .unwrap();
    v.push(&r).unwrap();
    let previous = v.head();
    put(&v, "pending");
    v.save().unwrap();
    host.refuse_push();
    assert!(matches!(v.push(&r), Err(VaultError::Io(_))));
    assert_eq!(host.head(), previous.to_string());
    host.report_race();
    v.push(&r).unwrap();
    assert_eq!(host.head(), v.head().to_string());
}

#[test]
fn incomplete_history_never_installs() {
    use std::{io::Write, process::Stdio};
    for merge in [false, true] {
        let host = Host::new("sha1");
        let r = host.remote();
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("v");
        let v = Vault::create(&source, schema(), Options::plain(), ObjectFormat::Sha1).unwrap();
        git(
            tmp.path(),
            &["clone", "-q", "--bare", "--no-hardlinks", "v", "local"],
        );
        let local = Vault::open(&tmp.path().join("local"), schema(), Options::plain()).unwrap();
        put(&v, "old");
        let old = v.save().unwrap();
        put(&v, "new");
        v.save().unwrap();
        v.push(&r).unwrap();
        let dest = tmp.path().join("restore");
        if merge {
            host.add_merge();
            assert!(matches!(
                Vault::download(&r, &dest, schema(), Options::plain()),
                Err(VaultError::Unsupported)
            ));
        } else {
            // Leave the tip and all trees intact, omitting only the old row.
            let omit = git(&source, &["rev-parse", &format!("{old}:books/6b.jsonl")]);
            let ids = git(
                &source,
                &["rev-list", "--objects", "--no-object-names", "main"],
            );
            let mut child = Command::new("git")
                .current_dir(&source)
                .args(["pack-objects", "--stdout"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut input = child.stdin.take().unwrap();
            for id in ids.split_inclusive(|c| *c == b'\n') {
                if id != omit {
                    input.write_all(id).unwrap();
                }
            }
            drop(input);
            let pack = child.wait_with_output().unwrap();
            assert!(pack.status.success());
            host.replace_pack(pack.stdout.clone());
            assert!(matches!(local.fetch(&r, &[]), Err(VaultError::Damaged)));
            // The alternate can supply this intermediate row during fetch.
            // If it disappears before save, the new chain must not become main.
            let name = std::str::from_utf8(&omit).unwrap().trim();
            let relative = Path::new("objects").join(&name[..2]).join(&name[2..]);
            let extra = tmp.path().join("local").join(&relative);
            std::fs::create_dir_all(extra.parent().unwrap()).unwrap();
            std::fs::copy(source.join(&relative), &extra).unwrap();
            host.replace_pack(pack.stdout.clone());
            let prior = local.head();
            let incoming = local.fetch(&r, &[]).unwrap().unwrap();
            local.merge(&incoming, vec![]).unwrap();
            std::fs::remove_file(extra).unwrap();
            assert_eq!(local.save(), Err(VaultError::Damaged));
            assert_eq!(local.head(), prior);
            local.discard().unwrap();
            host.replace_pack(pack.stdout);
            assert!(matches!(
                Vault::download(&r, &dest, schema(), Options::plain()),
                Err(VaultError::Damaged)
            ));
        }
        assert!(!dest.exists());
        assert_eq!(tmp.path().read_dir().unwrap().count(), 2);
    }
}

#[test]
fn https_proxy_sees_only_the_tunnel() {
    const CHILD: &str = "LSONDB_PROXY_TEST";
    if std::env::var_os(CHILD).is_some() {
        let remote = Remote::new("https://localhost/v.git", "fixture").unwrap();
        let dir = tempfile::tempdir().unwrap();
        assert!(
            Vault::download(&remote, &dir.path().join("v"), schema(), Options::plain()).is_err()
        );
        return;
    }
    let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = proxy.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        use std::io::{BufRead, BufReader, Write};
        let (mut stream, _) = proxy.accept().unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let mut lines = BufReader::new(&stream).lines();
        assert_eq!(
            lines.next().unwrap().unwrap(),
            "CONNECT localhost:443 HTTP/1.1"
        );
        for line in lines {
            let line = line.unwrap();
            if line.is_empty() {
                stream.write_all(b"HTTP/1.1 403 Forbidden\r\n\r\n").unwrap();
                return;
            }
            assert!(!line.to_ascii_lowercase().starts_with("authorization:"));
        }
        panic!("incomplete CONNECT");
    });
    let url = format!("http://{addr}");
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "remote::https_proxy_sees_only_the_tunnel"])
        .env(CHILD, "1")
        .env("HTTPS_PROXY", &url)
        .env("https_proxy", &url)
        .env("no_proxy", "")
        .env("NO_PROXY", "")
        .output()
        .unwrap();
    // Wake accept if the client skipped the proxy.
    drop(std::net::TcpStream::connect(addr));
    server.join().unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"));
}

#[test]
fn competing_writer_wins_after_advertisement() {
    let host = Host::new("sha1");
    let remote = host.remote();
    let dir = tempfile::tempdir().unwrap();
    let create = |name, format| {
        Vault::create(&dir.path().join(name), schema(), Options::plain(), format).unwrap()
    };
    let local = create("local", ObjectFormat::Sha1);
    let base = local.push(&remote).unwrap();
    let incompatible = create("other", ObjectFormat::Sha256);
    assert_eq!(incompatible.push(&remote), Err(VaultError::Unsupported));
    assert_eq!(host.posts(), 1);
    assert_eq!(host.head(), base.to_string());

    let path = dir.path().join("competitor");
    let competitor = Vault::download(&remote, &path, schema(), Options::plain()).unwrap();
    put(&competitor, "winner");
    let winner = competitor.save().unwrap();
    put(&local, "local");
    let mine = local.save().unwrap();
    host.push_first(&path);
    assert_eq!(local.push(&remote), Err(VaultError::Conflict));
    assert_eq!(host.posts(), 2);
    assert_eq!(host.head(), winner.to_string());
    assert_eq!(local.head(), mine);
    assert_eq!(get(&local), "local");
}

#[path = "remote/merge.rs"]
mod merge;

#[test]
#[cfg(unix)]
fn unreadable_advertised_tip_is_not_a_conflict() {
    use std::os::unix::fs::PermissionsExt;
    let host = Host::new("sha1");
    let remote = host.remote();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("local");
    let other = dir.path().join("other");
    let writer = Vault::create(&other, schema(), Options::plain(), ObjectFormat::Sha1).unwrap();
    put(&writer, "remote");
    writer.save().unwrap();
    let base = writer.push(&remote).unwrap().to_string();

    // The local walk cannot reach this object. Only the advertised-tip lookup reads it.
    let v = Vault::create(&path, schema(), Options::plain(), ObjectFormat::Sha1).unwrap();
    let relative = Path::new("objects").join(&base[..2]).join(&base[2..]);
    let object = path.join(&relative);
    std::fs::create_dir_all(object.parent().unwrap()).unwrap();
    std::fs::copy(other.join(relative), &object).unwrap();
    std::fs::set_permissions(&object, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::File::open(&object).is_ok() {
        return;
    } // Privileged test process.
    assert!(matches!(v.push(&remote), Err(VaultError::Io(_))));
    assert_eq!(host.posts(), 1);
    assert_eq!(host.head(), base);
}

#[test]
fn cancel_transfer() {
    use std::{sync::mpsc, thread, time::Duration};
    let host = Host::new("sha1");
    let remote = host.remote();
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("v");
    let other = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("download");
    let vault = Vault::create(&path, schema(), Options::plain(), ObjectFormat::Sha1).unwrap();
    remote.cancel();
    remote.cancel();
    let stopped = VaultError::Io(ErrorKind::Interrupted);
    assert_eq!(vault.push(&remote), Err(stopped));
    assert_eq!(vault.fetch(&remote, &[]).err(), Some(stopped));
    let download = |r: &Remote| Vault::download(r, &dest, schema(), Options::plain());
    assert_eq!(download(&remote).err(), Some(stopped));
    assert_eq!(host.requests(), 0);
    let mut pending = None;
    for action in ["push", "download", "fetch"] {
        let before = tmp.path().read_dir().unwrap().count();
        let remote = host.remote();
        let (paused, release) = host.hold_reply();
        let (tx, rx) = mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(|| {
                let error = match action {
                    "push" => vault.push(&remote).err(),
                    "download" => download(&remote).err(),
                    _ => vault.fetch(&remote, &[]).err(),
                };
                let _ = tx.send(error);
            });
            paused.recv_timeout(Duration::from_secs(5)).unwrap();
            remote.cancel();
            let result = rx.recv_timeout(Duration::from_secs(2));
            let _ = release.send(());
            assert_eq!(result.unwrap(), Some(stopped));
        });
        assert!(!dest.exists());
        assert_eq!(tmp.path().read_dir().unwrap().count(), before);
        if action == "push" {
            assert_eq!(host.head(), vault.head().to_string());
            let retry = host.remote();
            assert_eq!(vault.push(&retry), Ok(vault.head()));
            retry.cancel();
            let second = Vault::download(
                &host.remote(),
                &other.path().join("other"),
                schema(),
                Options::plain(),
            )
            .unwrap();
            put(&second, "other");
            pending = Some(second.save().unwrap());
            second.push(&host.remote()).unwrap();
            let incoming = vault.fetch(&host.remote(), &[]).unwrap().unwrap();
            vault.merge(&incoming, vec![]).unwrap();
            put(&second, "third");
            second.save().unwrap();
            second.push(&host.remote()).unwrap();
            put(&vault, "edit");
        }
    }
    assert_eq!(get(&vault), "edit");
    vault.save().unwrap();
    assert_eq!(
        git(&path, &["rev-parse", "main^"]).as_slice(),
        format!("{}\n", pending.unwrap()).as_bytes()
    );
}
