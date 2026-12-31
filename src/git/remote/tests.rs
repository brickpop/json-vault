use super::*;
use std::net::{TcpListener, TcpStream};
use std::thread;

fn request(socket: &mut TcpStream) {
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    socket
        .set_write_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut auth = 0;
    for line in io::BufReader::new(socket).lines() {
        let line = line.unwrap();
        if line.is_empty() {
            break;
        }
        if line.to_ascii_lowercase().starts_with("authorization:") {
            assert!(line.starts_with("Authorization: Basic "));
            auth += 1;
        }
    }
    assert_eq!(auth, 1);
}

#[test]
fn stops_reading_endless_refs() {
    let (tx, rx) = std::sync::mpsc::channel();
    WATCH.set(Some(tx));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let remote = Remote::new(
        &format!("http://{}/v", listener.local_addr().unwrap()),
        "test",
    )
    .unwrap();
    let server = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        request(&mut socket);
        write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: application/x-git-upload-pack-advertisement\r\nConnection: close\r\n\r\n001e# service=git-upload-pack\n0000").unwrap();
        let start = std::time::Instant::now();
        for n in 0.. {
            assert!(
                start.elapsed() < Duration::from_secs(8),
                "client still connected"
            );
            let capabilities = if n == 0 { "\0object-format=sha1" } else { "" };
            let line = format!("{:040x} refs/heads/r{n}{capabilities}\n", n + 1);
            if let Err(e) = write!(socket, "{:04x}{line}", line.len() + 4) {
                assert!(!matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ));
                break;
            }
        }
    });
    let tmp = tempfile::tempdir().unwrap();
    assert_eq!(remote.download(tmp.path(), 1024), Err(Limits));
    server.join().unwrap();
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(2)),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
    );
}

#[test]
fn redirect_does_not_contact_receiver() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let target = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = target.local_addr().unwrap();
    let remote = Remote::new(
        &format!("http://{}/v", listener.local_addr().unwrap()),
        "test",
    )
    .unwrap();
    let server = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        request(&mut socket);
        write!(socket,"HTTP/1.1 302 Found\r\nLocation: http://{addr}/v/info/refs?service=git-upload-pack\r\nContent-Length: 0\r\n\r\n").unwrap();
    });
    assert!(matches!(remote.connect(Service::UploadPack), Err(Io(_))));
    server.join().unwrap();
    target.set_nonblocking(true).unwrap();
    assert_eq!(
        target.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
}

#[test]
fn pack_limits() {
    use gix_pack::data::{self, entry::Header};
    let hash = gix::hash::Kind::Sha1;
    let check = |bytes: &[u8], left| {
        let mut f = tempfile::tempfile().unwrap();
        f.write_all(bytes).unwrap();
        io::Seek::rewind(&mut f).unwrap();
        pack::count(&mut io::BufReader::new(f), hash, 1024, left, &false.into())
    };
    let header = |n| data::header::encode(data::Version::V2, n);
    assert_eq!(check(&header(2_000_001), 1024), Err(Limits));
    let mut pack = header(1).to_vec();
    Header::Blob.write_to(1025, &mut pack).unwrap();
    assert_eq!(check(&pack, 2048), Err(Limits));
    let mut pack = header(2).to_vec();
    let mut append = |kind: Header, data: &[u8]| {
        kind.write_to(data.len() as u64, &mut pack).unwrap();
        let mut z =
            gix::zlib::stream::deflate::Write::new(&mut pack, gix::zlib::Compression::DEFAULT);
        z.write_all(data).unwrap();
        z.flush().unwrap();
    };
    append(Header::Blob, &[0; 256]);
    append(
        Header::RefDelta {
            base_id: hash.null(),
        },
        &[128, 2, 128, 2, 0xa0, 1],
    );
    pack.extend([0; 20]);
    assert_eq!(check(&pack, 512), Ok(()));
    assert_eq!(check(&pack, 511), Err(Limits));
}

// A sender owned only by the HTTP worker disconnects when that thread exits.
thread_local! {
    pub(super) static WATCH:Cell<Option<std::sync::mpsc::Sender<()>>>=const{Cell::new(None)};
    pub(super) static WORKER:Cell<Option<std::sync::mpsc::Sender<()>>>=const{Cell::new(None)};
}

thread_local! {
    pub(super) static READ_TIMEOUT: Cell<Option<Duration>> = const { Cell::new(None) };
}

struct RestoreTimeout(Option<Duration>);
impl Drop for RestoreTimeout {
    fn drop(&mut self) {
        READ_TIMEOUT.set(self.0);
    }
}

fn short_timeout() -> RestoreTimeout {
    RestoreTimeout(READ_TIMEOUT.replace(Some(Duration::from_millis(500))))
}

#[test]
fn silent_download_times_out_but_slow_push_can_finish() {
    let _timeout = short_timeout();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let remote = Remote::new(
        &format!("http://{}/v", listener.local_addr().unwrap()),
        "test",
    )
    .unwrap();
    let (silence, release) = std::sync::mpsc::channel();
    let server = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        request(&mut socket);
        release.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    let start = std::time::Instant::now();
    assert!(matches!(remote.connect(Service::UploadPack), Err(Io(_))));
    assert!(start.elapsed() < Duration::from_secs(4));
    silence.send(()).unwrap();
    server.join().unwrap();
    push_with_delay(Duration::ZERO, Duration::from_millis(800));
}

#[test]
fn push_waits_for_slow_advertisement() {
    push_with_delay(Duration::from_secs(1), Duration::ZERO);
}

fn push_with_delay(advertisement: Duration, upload: Duration) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init(tmp.path(), ObjectFormat::Sha1, 1024).unwrap();
    let head = publish(
        &repo,
        None,
        &Files::from([("f".into(), Content::Bytes(vec![1]))]),
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let remote = Remote::new(
        &format!("http://{}/v", listener.local_addr().unwrap()),
        "test",
    )
    .unwrap();
    let server = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        request(&mut socket);
        thread::sleep(advertisement);
        let ad = format!(
            "{:040} capabilities^{{}}\0report-status object-format=sha1\n",
            0
        );
        write!(socket,"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/x-git-receive-pack-advertisement\r\n\r\n001f# service=git-receive-pack\n0000{:04x}{ad}0000",ad.len()+4).unwrap();
        drop(socket);
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut lines = io::BufReader::new(&socket);
        let mut line = String::new();
        loop {
            line.clear();
            assert_ne!(lines.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
        }
        thread::sleep(upload);
        loop {
            line.clear();
            lines.read_line(&mut line).unwrap();
            let bytes = usize::from_str_radix(line.trim(), 16).unwrap();
            io::Read::read_exact(&mut lines, &mut vec![0; bytes + 2]).unwrap();
            if bytes == 0 {
                break;
            }
        }
        write!(socket,"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/x-git-receive-pack-result\r\n\r\n000eunpack ok\n0017ok refs/heads/main\n0000").unwrap();
    });
    remote.push(&repo, head, 1024).unwrap();
    server.join().unwrap();
}

#[test]
fn download_timeout_resets_on_progress_and_stops_a_stalled_pack() {
    let _timeout = short_timeout();
    let (tx, rx) = std::sync::mpsc::channel();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let remote = Remote::new(
        &format!("http://{}/v", listener.local_addr().unwrap()),
        "test",
    )
    .unwrap();
    let (finish, wait) = std::sync::mpsc::channel();
    let server = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        request(&mut socket);
        let ad = format!(
            "{:040x} refs/heads/main\0side-band-64k object-format=sha1\n",
            1
        );
        write!(socket,"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/x-git-upload-pack-advertisement\r\n\r\n001e# service=git-upload-pack\n0000{:04x}{ad}0000",ad.len()+4).unwrap();
        drop(socket);
        let (mut socket, _) = listener.accept().unwrap();
        request(&mut socket);
        write!(socket,"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/x-git-upload-pack-result\r\n\r\n0008NAK\n").unwrap();
        for byte in b"PACK" {
            thread::sleep(Duration::from_millis(180));
            write!(socket, "0006\x01{}", char::from(*byte)).unwrap();
        }
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    let mut file = tempfile::tempfile().unwrap();
    let mut conn = remote.connect(Service::UploadPack).unwrap();
    WATCH.set(Some(tx));
    let start = std::time::Instant::now();
    assert!(matches!(
        conn.receive(conn.head.unwrap(), &mut file, &[]),
        Err(Io(_))
    ));
    assert_eq!(file.metadata().unwrap().len(), 4);
    assert!(start.elapsed() < Duration::from_secs(4));
    drop(conn);
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(2)),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
    );
    finish.send(()).unwrap();
    server.join().unwrap();
}

#[test]
fn unrelated_fetch_skips_derivation() {
    use crate::{DbSchema, Model, Options, Type, Vault, codec::DERIVATIONS};
    let dir = tempfile::tempdir().unwrap();
    let create = |name: &str| {
        let schema = DbSchema::new(1)
            .add_model(Model::closed("items").primary_key("id", Type::Text))
            .build()
            .unwrap();
        Vault::create(
            &dir.path().join(name),
            schema,
            Options::password(name.into()),
            ObjectFormat::Sha1,
        )
        .unwrap()
    };
    let local = create("local");
    DERIVATIONS.set(0);
    let head = create("foreign").head();
    assert_eq!(DERIVATIONS.get(), 1);
    let (repo, _) = open(&dir.path().join("foreign"), 1 << 20).unwrap();
    let mut bytes = Vec::new();
    history::History::walk(&repo, head.0, None, 1 << 20, &false.into())
        .unwrap()
        .write(&repo, &mut bytes, 1 << 20)
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let remote = Remote::new(
        &format!("http://{}/v", listener.local_addr().unwrap()),
        "test",
    )
    .unwrap();
    let server = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        request(&mut socket);
        let ad = format!("{head} refs/heads/main\0side-band-64k object-format=sha1\n");
        write!(socket,"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/x-git-upload-pack-advertisement\r\n\r\n001e# service=git-upload-pack\n0000{:04x}{ad}0000",ad.len()+4).unwrap();
        drop(socket);
        let (mut socket, _) = listener.accept().unwrap();
        request(&mut socket);
        write!(socket,"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/x-git-upload-pack-result\r\n\r\n0008NAK\n{:04x}\x01",bytes.len()+5).unwrap();
        socket.write_all(&bytes).unwrap();
        socket.write_all(b"0000").unwrap();
    });
    DERIVATIONS.set(0);
    assert!(matches!(local.fetch(&remote, &["foreign"]), Err(Unrelated)));
    assert_eq!(DERIVATIONS.get(), 0);
    server.join().unwrap();
}

// Hold the peer after the first HTTP chunk. An incomplete pack must never
// turn into a complete request, even when the sender disappears without cancel.
#[test]
fn abandoned_upload() {
    use http::{Http, PostBodyDataKind};
    use std::{io::Read, sync::mpsc};
    for cancel in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v", listener.local_addr().unwrap());
        let remote = Remote::new(&url, "test").unwrap();
        let (ready, paused) = mpsc::channel();
        let (release, hold) = mpsc::channel();
        let (done, result) = mpsc::channel();
        thread::scope(|scope| {
            let client = &remote;
            scope.spawn(move || {
                let mut http = transport::Client::new(client, Arc::default()).unwrap();
                let mut reply = http
                    .post(
                        &url,
                        &url,
                        ["Content-Type: application/x-git-receive-pack-request"],
                        PostBodyDataKind::Unbounded,
                    )
                    .unwrap();
                reply.post_body.write_all(b"PACK").unwrap();
                hold.recv_timeout(Duration::from_secs(5)).unwrap();
                reply.post_body.flush().unwrap();
                reply.post_body.write_all(b"more").unwrap();
                if cancel {
                    let bytes = [42; 65536];
                    for i in 0..1024 {
                        if i == 1 {
                            ready.send(()).unwrap();
                        }
                        if reply.post_body.write_all(&bytes).is_err() {
                            break;
                        }
                        assert!(i < 1023, "peer should stall the upload");
                    }
                }
                drop(reply.post_body);
                assert!(reply.headers.fill_buf().is_err());
                drop(http);
                done.send(()).unwrap();
            });
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = io::BufReader::new(socket);
            let mut line = String::new();
            loop {
                line.clear();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
            }
            line.clear();
            reader.read_line(&mut line).unwrap();
            assert_eq!(line.trim(), "4");
            let mut part = [0; 6];
            reader.read_exact(&mut part).unwrap();
            assert_eq!(&part, b"PACK\r\n");
            release.send(()).unwrap();
            if cancel {
                paused.recv_timeout(Duration::from_secs(2)).unwrap();
                assert_eq!(
                    result.recv_timeout(Duration::from_millis(100)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                );
                remote.cancel();
            }
            result.recv_timeout(Duration::from_secs(2)).unwrap();
            let mut tail = Vec::new();
            if let Err(e) = reader.read_to_end(&mut tail) {
                assert!(matches!(
                    e.kind(),
                    io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
                ));
            }
            assert!(!tail.ends_with(b"\r\n0\r\n\r\n") && tail != b"0\r\n\r\n");
        });
    }
}

#[test]
fn refused_during_pack_write() {
    use crate::{DbSchema, Edit, Model, Options, Type, Vault};
    let temp = tempfile::tempdir().unwrap();
    let schema = DbSchema::new(1)
        .add_model(
            Model::closed("items")
                .primary_key("id", Type::Text)
                .required("v", Type::Text),
        )
        .build()
        .unwrap();
    let vault = Vault::create(
        &temp.path().join("v"),
        schema,
        Options::plain(),
        ObjectFormat::Sha1,
    )
    .unwrap();
    // Incompressible rows exceed the queue and the socket buffers.
    use base64::Engine;
    let mut block = [0; 8192];
    let edits = (0..640)
        .map(|i| {
            getrandom::fill(&mut block).unwrap();
            let data = base64::engine::general_purpose::STANDARD.encode(block);
            Edit::put("items", serde_json::json!({"id":i.to_string(), "v":data}))
        })
        .collect();
    vault
        .db()
        .apply(vault.db().view().revision(), edits)
        .unwrap();
    vault.save().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let remote = Remote::new(
        &format!("http://{}/v", listener.local_addr().unwrap()),
        "test",
    )
    .unwrap();
    let (done, wait) = std::sync::mpsc::channel();
    let server = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        request(&mut socket);
        let ad = format!(
            "{:040} capabilities^{{}}\0report-status object-format=sha1\n",
            0
        );
        write!(socket,"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/x-git-receive-pack-advertisement\r\n\r\n001f# service=git-receive-pack\n0000{:04x}{ad}0000",ad.len()+4).unwrap();
        drop(socket);
        let (mut socket, _) = listener.accept().unwrap();
        request(&mut socket);
        socket
            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .unwrap();
        wait.recv_timeout(Duration::from_secs(3)).unwrap();
    });
    let result = vault.push(&remote);
    done.send(()).unwrap();
    server.join().unwrap();
    assert_eq!(result, Err(Denied));
}
