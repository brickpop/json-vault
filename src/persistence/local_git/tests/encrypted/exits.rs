//! Stop the actual publisher on either side of the switch. The external
//! caller tests exercise the supervisor's protocol failures independently.
use super::*;
use std::{
    io::Read,
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream,
    },
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
const WAIT: Duration = Duration::from_secs(30);
const CHILD: &str = "persistence::local_git::tests::encrypted::exits::publisher_child";

// read_exact and write_all can make several calls for a single frame.
// Each call spends the remaining time from the original deadline.
struct Channel {
    socket: UnixStream,
    deadline: Instant,
}
impl Channel {
    fn new(socket: UnixStream) -> Self {
        Self {
            socket,
            deadline: Instant::now() + WAIT,
        }
    }
    fn remaining(&self) -> std::io::Result<Duration> {
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or(std::io::ErrorKind::TimedOut.into())
    }
}
impl Read for Channel {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.socket.set_read_timeout(Some(self.remaining()?))?;
        let n = self.socket.read(buf)?;
        self.remaining()?;
        Ok(n)
    }
}
impl Write for Channel {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.socket.set_write_timeout(Some(self.remaining()?))?;
        let n = self.socket.write(bytes)?;
        self.remaining()?;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.socket.flush()
    }
}

fn read<const N: usize>(socket: &mut Channel) -> [u8; N] {
    let mut b = [0; N];
    socket.read_exact(&mut b).unwrap();
    b
}
fn receipt(socket: &mut Channel) -> EncryptedReceipt {
    let n = u16::from_be_bytes(read(socket)) as usize;
    assert!(n <= 1024);
    let mut b = vec![0; n];
    socket.read_exact(&mut b).unwrap();
    EncryptedReceipt::from_bytes(&b).unwrap()
}
fn send(socket: &mut Channel, r: &EncryptedReceipt) {
    let b = r.to_bytes();
    assert!(b.len() <= 1024);
    socket.write_all(&(b.len() as u16).to_be_bytes()).unwrap();
    socket.write_all(&b).unwrap();
}
fn frame(tag: u8, op: [u8; 16], r: &EncryptedReceipt) -> Vec<u8> {
    [&[tag][..], &op, &r.to_bytes()].concat()
}
fn expect(socket: &mut Channel, bytes: &[u8]) {
    let mut data = vec![0; bytes.len()];
    socket.read_exact(&mut data).unwrap();
    assert!(bytes == data);
}

#[test]
#[ignore = "explicit supervised encrypted publisher"]
fn publisher_child() {
    let _scope = hooks::scope();
    assert!(
        std::env::args_os()
            .skip(1)
            .eq(["--ignored", "--exact", CHILD])
    );
    let mut socket = Channel::new(UnixStream::from(
        std::io::stdin().as_fd().try_clone_to_owned().unwrap(),
    ));
    let dir = std::env::current_dir().unwrap();
    let id = u64::from_le_bytes(read(&mut socket));
    assert!(dir.ends_with(format!("jv-{id}")));
    let op = read::<16>(&mut socket);
    let [save, after] = read(&mut socket);
    let g = LocalGit::qualify(&dir).unwrap();
    let base;
    let plan = match save {
        0 => create(&g),
        1 => {
            let v = read(&mut socket);
            let prior = receipt(&mut socket);
            let (db, opened) = open(&g, v, &prior.target());
            base = opened;
            base.prepare_save(add(&db, "b"), approve).unwrap().unwrap()
        }
        _ => panic!("invalid role"),
    };
    let r = plan.receipt();
    socket.write_all(&plan.vault_id()).unwrap();
    socket.write_all(&[1]).unwrap();
    socket.write_all(&op).unwrap();
    send(&mut socket, &r);
    expect(&mut socket, &frame(2, op, &r));
    socket.write_all(&frame(3, op, &r)).unwrap();
    expect(&mut socket, &frame(4, op, &r));
    hooks::on_switch(match after {
        0 => |switched| {
            if !switched {
                std::process::exit(41)
            }
        },
        1 => |switched| {
            if switched {
                std::process::exit(42)
            }
        },
        _ => panic!("invalid switch point"),
    });
    plan.publish().unwrap();
    panic!("expected publisher exit");
}

struct Reap(Child);
impl Drop for Reap {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn exit_immediately_before_and_after_each_switch() {
    let _scope = hooks::scope();
    for save in [false, true] {
        for after in [false, true] {
            let s = Scratch::new();
            let g = LocalGit::qualify(&s.0).unwrap();
            let prior = save.then(|| {
                let p = create(&g);
                let pair = (p.vault_id(), p.receipt());
                let before = hooks::publications();
                assert_eq!(p.publish().unwrap(), pair.1.target());
                assert_eq!(hooks::publications(), before + 1);
                pair
            });
            let mut op = [0; 16];
            getrandom::fill(&mut op).unwrap();
            let (socket, other) = UnixStream::pair().unwrap();
            let mut socket = Channel::new(socket);
            let mut worker = Reap(
                Command::new(std::env::current_exe().unwrap())
                    .args(["--ignored", "--exact", CHILD])
                    .env_clear()
                    .current_dir(&s.0)
                    .stdin(Stdio::from(OwnedFd::from(other)))
                    .stdout(Stdio::null())
                    .spawn()
                    .unwrap(),
            );
            let id: u64 =
                s.0.file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .strip_prefix("jv-")
                    .unwrap()
                    .parse()
                    .unwrap();
            socket.write_all(&id.to_le_bytes()).unwrap();
            socket.write_all(&op).unwrap();
            socket.write_all(&[save as u8, after as u8]).unwrap();
            if let Some((v, r)) = &prior {
                socket.write_all(v).unwrap();
                send(&mut socket, r);
            }
            let v = read(&mut socket);
            if let Some((trusted, _)) = &prior {
                assert!(v == *trusted);
            }
            expect(&mut socket, &[1]);
            expect(&mut socket, &op);
            let r = receipt(&mut socket);
            r.check_origin(
                NAME,
                v,
                &schema(),
                prior.as_ref().map(|(_, r)| r.target()).as_ref(),
            )
            .unwrap();
            socket.write_all(&frame(2, op, &r)).unwrap();
            expect(&mut socket, &frame(3, op, &r));
            let before = hooks::publications();
            assert_eq!(
                g.resolve_encrypted(
                    NAME,
                    v,
                    password(),
                    schema(),
                    Limits::default(),
                    &r,
                    Publisher::Unknown
                ),
                Ok(R::Unresolved)
            );
            assert_eq!(hooks::publications(), before);
            socket.remaining().expect("authorization deadline");
            let pending = (op, r);
            socket.write_all(&frame(4, pending.0, &pending.1)).unwrap();
            loop {
                let status = worker.0.try_wait().unwrap();
                let left = socket.remaining().expect("publisher deadline");
                if let Some(status) = status {
                    assert_eq!(status.code(), Some(if after { 42 } else { 41 }));
                    break;
                }
                std::thread::sleep(left.min(Duration::from_millis(5)));
            }
            if save || after {
                let fresh = LocalGit::qualify(&s.0).unwrap();
                let head = if after {
                    pending.1.target()
                } else {
                    prior.as_ref().unwrap().1.target()
                };
                let (saved, _) = open(&fresh, v, &head);
                let items = saved.collection("items").unwrap();
                assert_eq!(items.get("a").unwrap(), Some(serde_json::json!({"id":"a"})));
                assert_eq!(
                    items.get("b").unwrap(),
                    (save && after).then(|| serde_json::json!({"id":"b"}))
                );
                assert!(saved.view().dirty_keys().is_empty());
            } else {
                assert!(!s.0.join(NAME).try_exists().unwrap());
            }
            let expected = if after {
                R::Confirmed(pending.1.target())
            } else {
                R::Unchanged
            };
            assert_eq!(resolve(&g, v, &pending.1), Ok(expected));
        }
    }
}

#[test]
fn expired_channel_neither_accepts_ready_bytes_nor_sends_authorization() {
    let _scope = hooks::scope();
    use std::io::ErrorKind;
    let (a, mut b) = UnixStream::pair().unwrap();
    let mut channel = Channel::new(a);
    b.write_all(&[3]).unwrap();
    channel.deadline = Instant::now();
    assert_eq!(
        channel.read_exact(&mut [0]).unwrap_err().kind(),
        ErrorKind::TimedOut
    );
    assert_eq!(
        channel.write_all(&[4]).unwrap_err().kind(),
        ErrorKind::TimedOut
    );
    b.set_nonblocking(true).unwrap();
    assert_eq!(b.read(&mut [0]).unwrap_err().kind(), ErrorKind::WouldBlock);
}
