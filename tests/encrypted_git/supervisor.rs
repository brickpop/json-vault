use super::*;
use json_vault::local_git::EncryptedHead;
#[path = "discovery.rs"]
pub(super) mod discovery;
use channel::{Tag, Worker, random};
use std::os::unix::fs::DirBuilderExt;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    None,
    LostReply,
    LostAck,
    Retention,
    Echo,
    Record,
    WrongChannel,
    WrongOp,
    Delayed,
    Swap,
    PriorReplay,
    StaleAck,
    ReplayEcho,
    FailedPromotion,
    FailedRetirement,
    Contention,
}

#[derive(Clone, PartialEq)]
struct Evidence {
    op: [u8; 16],
    vault: [u8; 16],
    bytes: Vec<u8>,
}
impl Evidence {
    fn head(&self) -> json_vault::local_git::EncryptedHead {
        receipt(&self.bytes).target()
    }
}

// Test-only retained state. Only the supervisor can change the confirmed record.
pub struct Supervisor {
    pub root: PathBuf,
    git: Option<LocalGit>,
    adopted: Option<EncryptedHead>,
    owns_root: bool,
    reviewing: bool,
    confirmed: Option<Evidence>,
    pending: Option<Evidence>,
    authorized: bool,
    stopped: bool,
    pub continuous: bool,
    previous: Vec<u8>,
    retired: [u8; 16],
}
impl Supervisor {
    pub fn new() -> Self {
        let root =
            env::temp_dir().join(format!("encrypted-{:032x}", u128::from_le_bytes(random())));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let git = LocalGit::qualify(&root).unwrap_or_else(|_| {
            fs::remove_dir_all(&root).unwrap();
            panic!("storage qualification failed")
        });
        Self::at(root, git, true)
    }
    fn at(root: PathBuf, git: LocalGit, owns_root: bool) -> Self {
        Self {
            root,
            git: Some(git),
            adopted: None,
            owns_root,
            reviewing: false,
            confirmed: None,
            pending: None,
            authorized: false,
            stopped: true,
            continuous: true,
            previous: vec![],
            retired: [0; 16],
        }
    }
    pub fn git(&self) -> &LocalGit {
        self.git.as_ref().expect("qualified parent")
    }
    fn baseline(&self) -> Option<EncryptedHead> {
        self.adopted
            .clone()
            .or_else(|| self.confirmed.as_ref().map(Evidence::head))
    }
    pub fn blocked(&self) -> bool {
        self.reviewing || !self.idle()
    }
    fn idle(&self) -> bool {
        self.stopped && self.pending.is_none() && self.continuous && self.git.is_some()
    }
    pub fn current(&self) -> ([u8; 16], Receipt) {
        let e = self.confirmed.as_ref().unwrap();
        (e.vault, receipt(&e.bytes))
    }
    fn check(&self, vault: [u8; 16], bytes: &[u8]) -> Result<(), Error> {
        let prior = self.baseline();
        receipt(bytes).check_origin(REPO, vault, &catalog(), prior.as_ref())
    }
    fn cancel(&mut self, op: [u8; 16]) {
        assert!(self.try_cancel(op));
    }
    fn try_cancel(&mut self, op: [u8; 16]) -> bool {
        if self.authorized || !self.stopped || self.pending.as_ref().is_none_or(|p| p.op != op) {
            return false;
        }
        self.clear_pending();
        true
    }
    fn settle(&mut self, e: &Evidence) {
        assert!(self.stopped && self.authorized && self.continuous && self.git.is_some());
        assert!(self.pending.as_ref() == Some(e));
        self.clear_pending();
    }
    fn clear_pending(&mut self) {
        let pending = self.pending.take().unwrap();
        self.previous = pending.bytes;
        self.retired = pending.op;
        self.authorized = false;
    }
    fn promote(&mut self, e: &Evidence) {
        self.settle(e);
        self.confirmed = Some(e.clone());
        self.adopted = None;
    }
    fn resolve(&self, publisher: Publisher) -> Result<Resolution, Error> {
        let e = self.pending.as_ref().unwrap();
        assert!(self.authorized && self.continuous);
        self.check(e.vault, &e.bytes).unwrap();
        self.git().resolve_encrypted(
            REPO,
            e.vault,
            PASSWORD.into(),
            catalog(),
            Limits::default(),
            &receipt(&e.bytes),
            publisher,
        )
    }
    pub fn recover(&mut self) {
        assert!(self.reconcile());
    }
    pub fn reconcile(&mut self) -> bool {
        if self.git.is_none() || !self.continuous || !self.stopped || !self.authorized {
            return false;
        }
        let e = self.pending.clone().unwrap();
        match self.resolve(Publisher::Stopped) {
            Ok(Resolution::Confirmed(head)) if head == e.head() => self.promote(&e),
            Ok(Resolution::Unchanged) => self.settle(&e),
            _ => return false,
        }
        true
    }
    pub fn run(&mut self, role: Tag, fault: Fault) {
        assert!(self.try_run(role, fault));
    }
    fn try_run(&mut self, role: Tag, fault: Fault) -> bool {
        if self.blocked() {
            return false;
        }
        self.launch(role, fault);
        true
    }
    fn launch(&mut self, role: Tag, fault: Fault) {
        assert_eq!(role == Create, self.baseline().is_none());
        let op = random();
        let mode = match fault {
            Fault::LostReply | Fault::LostAck => 1,
            Fault::Delayed => 2,
            _ => 0,
        };
        let predecessor = self.confirmed.clone();
        let baseline = self.baseline();
        self.stopped = false;
        self.pending = Some(Evidence {
            op,
            vault: [0; 16],
            bytes: vec![],
        });
        let mut w = Worker::start(&self.root, op, mode);
        let ch = &mut w.ch;
        let vault = if role == Create {
            ch.send(Create, &[]);
            ch.expect(Vault).try_into().unwrap()
        } else if matches!(role, Continue | Reopen | Restart) {
            let prior = self.baseline().unwrap();
            ch.send(role, &prior.to_bytes());
            prior.vault_id()
        } else {
            let prior = self.confirmed.as_ref().unwrap();
            ch.send(role, &prior.vault);
            ch.send(Prior, &prior.bytes);
            prior.vault
        };
        if matches!(role, Read | Reopen | Restart) {
            assert!(ch.matches(Done, &[]));
            w.reap(0);
            self.stopped = true;
            self.pending = None;
            return;
        }
        let bytes = ch.expect(Offer);
        self.check(vault, &bytes).unwrap();
        assert!(bytes != self.previous);
        let offer = Evidence { op, vault, bytes };
        let pending = self.pending.as_mut().unwrap();
        pending.vault = vault;
        if fault != Fault::Retention {
            pending.bytes = offer.bytes.clone();
        }
        if fault == Fault::Swap {
            self.check(vault, &self.previous).unwrap();
            self.pending.as_mut().unwrap().bytes = self.previous.clone();
        }
        let retained = self.pending.as_ref().unwrap();
        if fault == Fault::PriorReplay {
            assert!(matches!(
                self.check(vault, &self.previous),
                Err(Error::Binding)
            ));
            ch.send(Cancel, &[]);
            assert!(ch.matches(Refused, &[]));
            w.reap(0);
            self.stopped = true;
            self.cancel(op);
            return;
        }
        match fault {
            Fault::Retention => ch.send(Cancel, &[]),
            Fault::WrongOp => ch
                .transmit(EchoRequest, random(), &retained.bytes, false)
                .unwrap(),
            _ => ch.send(EchoRequest, &retained.bytes),
        }
        if matches!(fault, Fault::Retention | Fault::WrongOp | Fault::Swap) {
            assert!(ch.matches(Refused, &[]));
            w.reap(0);
            self.stopped = true;
            assert!(!self.authorized);
            self.cancel(op);
            return;
        }
        let reserved = ch.socket_id();
        let mut relay = (fault == Fault::WrongChannel).then(|| {
            let mut other = Worker::start(&self.root, op, 0);
            other.ch.send(Relay, &offer.bytes);
            other
        });
        let source = relay.as_mut().map_or(&mut *ch, |other| &mut other.ch);
        let mut echo = source.expect(EchoReply);
        let associated = source.socket_id() == reserved;
        if let Some(other) = relay {
            assert!(echo == offer.bytes && !associated);
            other.reap(0);
            assert!(ch.matches(EchoReply, &offer.bytes));
        }
        if fault == Fault::Echo {
            echo[0] ^= 1;
        }
        if !associated || echo != offer.bytes || retained != &offer || fault == Fault::Record {
            assert!(matches!(
                fault,
                Fault::Echo | Fault::Record | Fault::WrongChannel
            ));
            ch.send(Cancel, &[]);
            assert!(ch.matches(Refused, &[]));
            w.reap(0);
            self.stopped = true;
            self.cancel(op);
            return;
        }

        // Record possible dispatch before attempting the single final send.
        self.authorized = true;
        let lock = if matches!(fault, Fault::Contention | Fault::FailedRetirement) {
            let lock = fs::File::open(&self.root).unwrap();
            lock.try_lock().unwrap();
            Some(lock)
        } else {
            None
        };
        let sent = match fault {
            Fault::StaleAck => ch.transmit(Authorize, self.retired, &offer.bytes, false),
            Fault::ReplayEcho => ch.transmit(EchoRequest, op, &offer.bytes, false),
            _ => ch.transmit(Authorize, op, &offer.bytes, fault == Fault::LostAck),
        };
        let outcome = sent.and_then(|()| {
            if fault == Fault::Delayed {
                assert!(ch.matches(Pause, &[]));
                ch.deadline = ch
                    .deadline
                    .min(std::time::Instant::now() + Duration::from_millis(50));
            }
            ch.reply()
        });
        let (actual, id, body) = match outcome {
            Err(e) => {
                use std::io::ErrorKind::*;
                assert!(self.blocked() && self.authorized && !self.reconcile());
                match (fault, e.kind()) {
                    (Fault::Delayed, TimedOut | WouldBlock) => w.terminate(),
                    (Fault::LostAck, BrokenPipe) | (Fault::LostReply, UnexpectedEof) => w.reap(42),
                    _ => panic!("unexpected channel failure"),
                }
                self.stopped = true;
                assert!(
                    self.pending.as_ref() == Some(&offer)
                        && self.confirmed == predecessor
                        && self.baseline() == baseline
                );
                return;
            }
            Ok(reply) => reply,
        };
        let expected = match fault {
            Fault::StaleAck | Fault::ReplayEcho => Refused,
            Fault::Contention | Fault::FailedRetirement => Busy,
            _ => Confirmed,
        };
        assert!(actual == expected as u8 && id == op);
        assert!(if expected == Refused {
            body.is_empty()
        } else {
            body == offer.bytes
        });
        w.reap(0);
        drop(lock);
        self.stopped = true;
        match fault {
            Fault::Contention => self.settle(&offer),
            Fault::None => self.promote(&offer),
            _ => assert!(self.blocked()),
        }
    }
}
impl Drop for Supervisor {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            inspect::tree(&self.root);
        }
        if self.owns_root {
            fs::remove_dir_all(&self.root).unwrap();
        }
    }
}

#[test]
fn no_authorization_on_failed_retention_or_echo() {
    let mut s = Supervisor::new();
    s.run(Create, Fault::Retention);
    assert!(!s.root.join(REPO).exists());
    s.run(Create, Fault::None);
    let initial = s.confirmed.clone();
    let before = inspect::inventory(&s.root.join(REPO));
    for fault in [
        Fault::Retention,
        Fault::WrongOp,
        Fault::WrongChannel,
        Fault::Echo,
        Fault::Record,
        Fault::Swap,
    ] {
        s.run(EditBook, fault);
        assert!(s.confirmed == initial && !s.blocked() && !s.reconcile());
        assert!(before == inspect::inventory(&s.root.join(REPO)));
    }
    s.run(EditBook, Fault::None);
    let b = s.confirmed.clone();
    s.run(DeleteBook, Fault::PriorReplay);
    assert!(s.confirmed == b);
    s.run(DeleteBook, Fault::None);
}

#[test]
fn only_authorize_allows_dispatch() {
    let mut s = Supervisor::new();
    s.run(Create, Fault::ReplayEcho);
    assert!(s.blocked() && !s.root.join(REPO).exists());
    let attempted = s.pending.clone().unwrap();
    s.recover();
    assert!(s.confirmed.is_none());
    s.run(Create, Fault::None);
    let a = s.confirmed.clone().unwrap();
    assert!(a.vault != attempted.vault && a.op != attempted.op);
    for fault in [Fault::StaleAck, Fault::ReplayEcho, Fault::FailedRetirement] {
        s.run(EditBook, fault);
        assert!(s.blocked() && s.confirmed.as_ref() == Some(&a));
        s.recover();
        assert!(s.confirmed.as_ref() == Some(&a));
    }
    s.run(EditBook, Fault::Contention);
    assert!(!s.blocked() && s.confirmed.as_ref() == Some(&a));
    s.run(EditBook, Fault::None);
}

#[test]
fn pending_blocks_restart_until_exact_confirmation() {
    let mut s = Supervisor::new();
    s.run(Create, Fault::FailedPromotion);
    assert!(s.blocked() && s.confirmed.is_none());
    s.recover();
    let a = s.confirmed.clone();
    s.run(EditBook, Fault::LostAck);
    assert!(s.blocked() && s.confirmed == a);
    let b = s.pending.clone().unwrap();
    assert!(matches!(
        s.resolve(Publisher::Unknown),
        Ok(Resolution::Unresolved)
    ));
    assert!(matches!(
        s.git().resolve_encrypted(
            REPO,
            b.vault,
            "incorrect".into(),
            catalog(),
            Limits::default(),
            &receipt(&b.bytes),
            Publisher::Stopped
        ),
        Err(Error::UnlockFailed)
    ));
    assert!(s.pending.as_ref() == Some(&b) && s.confirmed == a);
    s.recover();
    assert!(s.confirmed == Some(b) && !s.blocked());
    s.run(DeleteBook, Fault::None);
}

#[test]
fn lost_continuity_precludes_stopped_resolution() {
    let mut s = Supervisor::new();
    s.run(Create, Fault::None);
    let a = s.confirmed.clone();
    s.run(EditBook, Fault::ReplayEcho);
    s.continuous = false;
    assert!(!s.reconcile() && s.blocked() && s.confirmed == a && s.pending.is_some());
}

#[test]
fn uncertain_channel_keeps_exact_pending_record() {
    for fault in [Fault::LostReply, Fault::LostAck, Fault::Delayed] {
        let mut s = Supervisor::new();
        s.run(Create, Fault::None);
        let prior = s.confirmed.clone().unwrap();
        s.run(EditBook, fault);
        let pending = s.pending.clone().unwrap();
        assert!(!s.try_cancel(prior.op));
        assert!(s.blocked() && s.pending.as_ref() == Some(&pending) && s.confirmed == Some(prior));
        s.recover();
        assert!(s.confirmed == Some(pending) && !s.blocked());
        let (v, r) = s.current();
        let (db, _) = s
            .git()
            .open_encrypted(
                REPO,
                v,
                &r.target(),
                PASSWORD.into(),
                catalog(),
                Limits::default(),
            )
            .unwrap();
        check(&db, TIDES, true);
    }
}

#[test]
fn parent_inventory_detects_empty_sibling() {
    let s = Supervisor::new();
    let before = inspect::inventory(&s.root);
    fs::create_dir(s.root.join("sibling")).unwrap();
    assert!(before != inspect::inventory(&s.root));
}
