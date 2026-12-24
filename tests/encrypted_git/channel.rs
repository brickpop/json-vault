use super::*;
use std::{
    io::{self, Read, Write},
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixStream,
    },
    process::{Child, Command, Stdio},
    time::Instant,
};

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Tag {
    Launch,
    Relay,
    Pause,
    Create,
    Preview,
    Continue,
    Reopen,
    Restart,
    EditBook,
    UndoWhileSaving,
    ReapplyUndo,
    DeleteBook,
    Read,
    Prior,
    Vault,
    Offer,
    EchoRequest,
    EchoReply,
    Authorize,
    Confirmed,
    Busy,
    Refused,
    Done,
    Cancel,
}

pub fn random() -> [u8; 16] {
    let mut op = [0; 16];
    getrandom::fill(&mut op).unwrap();
    op
}

pub struct Channel {
    socket: UnixStream,
    pub op: [u8; 16],
    pub lose_reply: bool,
    pub deadline: Instant,
    pub delay: bool,
}

impl Channel {
    pub fn socket_id(&self) -> i32 {
        use std::os::fd::AsRawFd;
        self.socket.as_raw_fd()
    }
    fn new(socket: UnixStream, op: [u8; 16], lose_reply: bool) -> Self {
        Self {
            socket,
            op,
            lose_reply,
            deadline: Instant::now() + TIMEOUT,
            delay: false,
        }
    }
    pub fn child() -> (Self, Tag, Vec<u8>) {
        let socket = UnixStream::from(std::io::stdin().as_fd().try_clone_to_owned().unwrap());
        socket.peer_addr().expect("private worker socket");
        let mut ch = Self::new(socket, [0; 16], false);
        let (tag, op, body) = ch.receive();
        assert!(tag == Launch as u8 && body.len() == 17 && body[0] <= 2);
        let id = u128::from_le_bytes(body[1..].try_into().unwrap());
        assert!(
            env::current_dir()
                .unwrap()
                .ends_with(format!("encrypted-{id:032x}"))
        );
        ch.op = op;
        ch.lose_reply = body[0] == 1;
        ch.delay = body[0] == 2;
        let (tag, id, body) = ch.receive();
        assert!(id == op);
        let role = [
            Create,
            Preview,
            Continue,
            Reopen,
            Restart,
            EditBook,
            UndoWhileSaving,
            ReapplyUndo,
            DeleteBook,
            Read,
            Relay,
        ]
        .into_iter()
        .find(|r| *r as u8 == tag)
        .expect("worker role");
        (ch, role, body)
    }
    fn remaining(&self) -> io::Result<Duration> {
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|t| !t.is_zero())
            .ok_or(io::ErrorKind::TimedOut.into())
    }
    pub fn send(&mut self, tag: Tag, body: &[u8]) {
        self.transmit(tag, self.op, body, false).unwrap();
    }
    pub fn transmit(
        &mut self,
        tag: Tag,
        op: [u8; 16],
        body: &[u8],
        report_failure: bool,
    ) -> io::Result<()> {
        assert!(body.len() <= 1024);
        inspect::clean(body);
        let mut frame = vec![tag as u8];
        frame.extend(op);
        frame.extend((body.len() as u16).to_be_bytes());
        frame.extend(body);
        let mut bytes = frame.as_slice();
        while !bytes.is_empty() {
            self.socket.set_write_timeout(Some(self.remaining()?))?;
            let n = self.socket.write(bytes)?;
            if n == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            bytes = &bytes[n..];
        }
        if report_failure {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        self.remaining().map(|_| ())
    }
    fn read_all(&mut self, mut bytes: &mut [u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            self.socket.set_read_timeout(Some(self.remaining()?))?;
            let n = self.socket.read(bytes)?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            bytes = &mut bytes[n..];
        }
        self.remaining().map(|_| ())
    }
    pub fn reply(&mut self) -> io::Result<(u8, [u8; 16], Vec<u8>)> {
        let mut header = [0; 19];
        self.read_all(&mut header)?;
        let len = u16::from_be_bytes([header[17], header[18]]) as usize;
        if len > 1024 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut body = vec![0; len];
        self.read_all(&mut body)?;
        inspect::clean(&body);
        Ok((header[0], header[1..17].try_into().unwrap(), body))
    }
    fn receive(&mut self) -> (u8, [u8; 16], Vec<u8>) {
        self.reply().expect("worker frame")
    }
    pub fn matches(&mut self, tag: Tag, bytes: &[u8]) -> bool {
        let (actual, id, body) = self.receive();
        actual == tag as u8 && id == self.op && body == bytes
    }
    pub fn expect(&mut self, tag: Tag) -> Vec<u8> {
        let (actual, id, bytes) = self.receive();
        assert!(actual == tag as u8 && id == self.op);
        bytes
    }
}

pub struct Worker {
    pub ch: Channel,
    child: Child,
}
impl Worker {
    pub fn start(root: &Path, op: [u8; 16], mode: u8) -> Self {
        let deadline = Instant::now() + TIMEOUT;
        let (parent, worker) = UnixStream::pair().unwrap();
        let child = Command::new(env::current_exe().unwrap())
            .args(["--exact", "encrypted_worker", "--ignored", "--nocapture"])
            .env_clear()
            .current_dir(root)
            .stdin(Stdio::from(OwnedFd::from(worker)))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut w = Self {
            ch: Channel::new(parent, op, false),
            child,
        };
        w.ch.deadline = deadline;
        let mut launch = vec![mode];
        let name = root.file_name().unwrap().to_str().unwrap();
        let id = u128::from_str_radix(name.strip_prefix("encrypted-").unwrap(), 16).unwrap();
        launch.extend_from_slice(&id.to_le_bytes());
        w.ch.send(Launch, &launch);
        w
    }
    pub fn terminate(mut self) {
        self.child.kill().unwrap();
        let status = self.child.wait().unwrap();
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(status.signal(), Some(9));
        self.scan();
    }
    pub fn reap(mut self, code: i32) {
        let status = loop {
            self.ch.remaining().expect("worker deadline");
            if let Some(s) = self.child.try_wait().unwrap() {
                break s;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        self.scan();
        self.ch.remaining().expect("late worker result");
        assert_eq!(status.code(), Some(code));
        self.ch.socket.set_nonblocking(true).unwrap();
        assert_eq!(
            self.ch.socket.read(&mut [0]).unwrap(),
            0,
            "unexpected extra frame"
        );
    }
    fn scan(&mut self) {
        let mut log = vec![];
        self.child
            .stdout
            .take()
            .unwrap()
            .read_to_end(&mut log)
            .unwrap();
        self.child
            .stderr
            .take()
            .unwrap()
            .read_to_end(&mut log)
            .unwrap();
        inspect::clean(&log);
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
