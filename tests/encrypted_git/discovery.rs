//! A surviving supervisor owns the association. Copies contain only Git files.
//! No receipt, revision, or credential is recovered from the copy.
use super::*;
use json_vault::{View, local_git::InspectionTrust};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;

pub(crate) fn worker(mut ch: Channel, role: Tag, start: Vec<u8>, git: &LocalGit) {
    let before = inspect::inventory(&env::current_dir().unwrap());
    if role == Preview {
        assert!(start.is_empty());
        let (view, observed) = git
            .inspect_encrypted(
                REPO,
                InspectionTrust::Unidentified,
                PASSWORD.into(),
                catalog(),
                Limits::default(),
            )
            .unwrap();
        rows(&view, DRAFT);
        assert!(before == inspect::inventory(&env::current_dir().unwrap()));
        ch.send(Done, &observed.to_bytes());
        return;
    }
    let head = decode(&start);
    let (db, base) = git
        .open_encrypted(
            REPO,
            head.vault_id(),
            &head,
            PASSWORD.into(),
            catalog(),
            Limits::default(),
        )
        .unwrap();
    assert!(db.view().dirty_keys().is_empty());
    assert!(before == inspect::inventory(&env::current_dir().unwrap()));
    if role == Reopen {
        check(&db, DRAFT, true);
        ch.send(Done, &[]);
        return;
    }
    if role == Restart {
        check(&db, WAVES, true);
        ch.send(Done, &[]);
        return;
    }
    assert!(role == Continue);
    change(&db, WAVES);
    let submitted = db.view().revision();
    let plan = base
        .prepare_save(submitted.clone(), approve)
        .unwrap()
        .unwrap();
    dispatch(&mut ch, plan);
    assert_eq!(db.view().revision(), submitted);
}

fn rows(view: &View, title: &str) {
    let books = view.collection(BOOKS).unwrap();
    assert!(
        books.find().where_eq(LINK, "a1").collect().unwrap()
            == [book("b1", title), book("b2", WAVES)]
    );
    assert!(
        view.collection(AUTHORS).unwrap().get("a1").unwrap() == Some(json!({"id":"a1","name":ADA}))
    );
}
fn decode(bytes: &[u8]) -> EncryptedHead {
    assert!((1..=1024).contains(&bytes.len()));
    let head = EncryptedHead::from_bytes(bytes).unwrap();
    assert!(head.to_bytes() == bytes);
    head
}

// Snapshot the entire generated directory, including empty directories and loose objects.
struct CopyOfRepo(Vec<(PathBuf, Option<Vec<u8>>)>);
impl CopyOfRepo {
    fn capture(s: &Supervisor) -> Self {
        assert!(s.stopped);
        let repo = s.root.join(REPO);
        Self(
            inspect::inventory(&repo)
                .into_iter()
                .map(|(path, (_, _, _, data))| {
                    let relative = path.strip_prefix(&repo).unwrap().to_owned();
                    (relative, path.is_file().then_some(data))
                })
                .collect(),
        )
    }
    fn install(&self, s: &mut Supervisor) {
        assert!(s.stopped);
        drop(s.git.take());
        let repo = s.root.join(REPO);
        if repo.exists() {
            fs::remove_dir_all(&repo).unwrap();
        }
        for (path, bytes) in &self.0 {
            let path = repo.join(path);
            match bytes {
                Some(bytes) => fs::OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .mode(0o600)
                    .open(path)
                    .unwrap()
                    .write_all(bytes)
                    .unwrap(),
                None => fs::DirBuilder::new().mode(0o700).create(path).unwrap(),
            }
        }
        s.git = Some(LocalGit::qualify(&s.root).unwrap());
    }
}

#[derive(Clone, PartialEq)]
struct Reservation {
    id: [u8; 16],
    generation: u64,
    source: u64,
    prior: Option<EncryptedHead>,
}
struct Selection {
    reservation: Reservation,
    head: EncryptedHead,
    view: View,
}
struct Association {
    dest: Supervisor,
    generation: u64,
    reservation: Option<Reservation>,
    draft: Option<View>,
    archive: Vec<(EncryptedHead, Option<View>)>,
    uncertain: bool,
    identity: Option<[u8; 16]>,
}
impl Association {
    fn new(dest: Supervisor) -> Self {
        let draft = dest.baseline().map(|head| {
            let (db, _) = dest
                .git()
                .open_encrypted(
                    REPO,
                    head.vault_id(),
                    &head,
                    PASSWORD.into(),
                    catalog(),
                    Limits::default(),
                )
                .unwrap();
            change(&db, WAVES);
            db.view()
        });
        Self {
            identity: dest.confirmed.as_ref().map(|e| e.vault),
            dest,
            generation: 1,
            reservation: None,
            draft,
            archive: vec![],
            uncertain: false,
        }
    }
    fn reserve(&mut self) -> bool {
        if self.reservation.is_some() || self.dest.blocked() || !self.dest.stopped || self.uncertain
        {
            return false;
        }
        self.dest.reviewing = true;
        self.reservation = Some(Reservation {
            id: random(),
            generation: self.generation,
            source: 0,
            prior: self.dest.baseline(),
        });
        true
    }
    fn install(&mut self, copy: &CopyOfRepo) {
        assert!(self.dest.idle() && self.dest.reviewing && !self.uncertain);
        self.reservation.as_mut().unwrap().source += 1;
        copy.install(&mut self.dest);
    }
    fn diagnose(&self, git: &LocalGit, password: &str) -> Result<(View, EncryptedHead), Error> {
        let known = self
            .dest
            .baseline()
            .or_else(|| self.dest.pending.as_ref().map(Evidence::head));
        let identity = self
            .identity
            .or_else(|| self.dest.confirmed.as_ref().map(|e| e.vault))
            .or_else(|| self.dest.pending.as_ref().map(|e| e.vault));
        let trust = match (known.as_ref(), identity) {
            (Some(h), Some(v)) if h.vault_id() == v => InspectionTrust::Known(h),
            (Some(_), _) => return Err(Error::Binding),
            (None, Some(v)) => InspectionTrust::Vault(v),
            (None, None)
                if self.generation == 1 && self.draft.is_none() && self.dest.continuous =>
            {
                InspectionTrust::Unidentified
            }
            _ => return Err(Error::Binding),
        };
        let before = inspect::inventory(&self.dest.root);
        let result =
            git.inspect_encrypted(REPO, trust, password.into(), catalog(), Limits::default());
        assert!(before == inspect::inventory(&self.dest.root));
        result
    }
    fn review(&self) -> Selection {
        let reservation = self.reservation.clone().unwrap();
        let (view, head) = self.diagnose(self.dest.git(), PASSWORD).unwrap();
        Selection {
            reservation,
            view,
            head,
        }
    }
    fn ready(&self, choice: &Selection) -> bool {
        !self.uncertain
            && self.dest.idle()
            && self.dest.reviewing
            && self.reservation.as_ref() == Some(&choice.reservation)
            && self.generation == choice.reservation.generation
            && self.identity.is_none_or(|id| id == choice.head.vault_id())
            && self.dest.baseline() == choice.reservation.prior
    }
    fn accept(&mut self, choice: Selection, record: Record) -> Result<Option<Database>, Error> {
        if !self.ready(&choice) {
            return Ok(None);
        }
        let head = &choice.head;
        let (db, _base) = self.dest.git().open_encrypted(
            REPO,
            head.vault_id(),
            head,
            PASSWORD.into(),
            catalog(),
            Limits::default(),
        )?;
        if !self.ready(&choice) {
            return Ok(None);
        }
        match record {
            Record::Fail => return Ok(None),
            Record::Uncertain => {
                self.uncertain = true;
                return Ok(None);
            }
            Record::Commit => {}
        }
        let stored = decode(&head.to_bytes());
        if let Some(prior) = choice.reservation.prior {
            self.archive.push((prior, self.draft.take()));
        }
        self.identity = Some(stored.vault_id());
        self.dest.adopted = Some(stored);
        self.dest.reviewing = false;
        self.dest.confirmed = None;
        self.generation += 1;
        self.reservation = None;
        Ok(Some(db))
    }
    fn repeat_review(&mut self) {
        self.dest.run(Reopen, Fault::None);
        let prior = self.dest.adopted.clone().unwrap();
        let count = self.archive.len();
        assert!(self.reserve());
        let again = self.review();
        assert_eq!(again.head, prior);
        assert!(self.accept(again, Record::Fail).unwrap().is_none());
        assert_eq!(self.dest.baseline().unwrap(), prior);
        assert!(self.dest.confirmed.is_none() && self.archive.len() == count);
        let again = self.review();
        self.accept(again, Record::Commit).unwrap().unwrap();
        assert_eq!(self.archive.len(), count + 1);
        assert_eq!(self.archive[count].0, prior);
        assert!(self.archive[count].1.is_none());
        assert!(self.dest.confirmed.is_none());
        assert_eq!(self.dest.baseline().unwrap(), prior);
    }
    fn refuse_launch(&mut self) {
        let before = inspect::inventory(&self.dest.root);
        let known = self.dest.baseline();
        let confirmed = self.dest.confirmed.clone();
        let pending = self.dest.pending.clone();
        let generation = self.generation;
        let draft = self.draft.as_ref().map(View::revision);
        assert!(!self.dest.try_run(EditBook, Fault::None));
        assert!(!self.dest.try_run(Continue, Fault::None));
        assert!(!self.dest.try_run(Create, Fault::None));
        assert!(
            self.dest.baseline() == known
                && self.generation == generation
                && self.dest.confirmed == confirmed
                && self.dest.pending == pending
        );
        assert_eq!(self.draft.as_ref().map(View::revision), draft);
        assert!(before == inspect::inventory(&self.dest.root));
    }
    fn continue_editing(&mut self) {
        assert!(self.reservation.is_none() && !self.uncertain);
        let prior = self.dest.baseline().unwrap();
        self.dest.run(Continue, Fault::None);
        let next = self.dest.baseline().unwrap();
        assert_ne!(prior, next);
        self.dest.run(Restart, Fault::None);
    }
}
enum Record {
    Commit,
    Fail,
    Uncertain,
}

fn history() -> (Association, CopyOfRepo, CopyOfRepo) {
    let mut s = Supervisor::new();
    s.run(Create, Fault::None);
    let a = CopyOfRepo::capture(&s);
    s.run(EditBook, Fault::None);
    let b = CopyOfRepo::capture(&s);
    (Association::new(s), a, b)
}

pub(crate) fn restore_and_continue() {
    let (mut managed, a, _b) = history();
    // A genuinely new association inspects a separate copy without any baseline.
    let mut fresh = Association::new(Supervisor::new());
    assert!(fresh.reserve());
    fresh.install(&a);
    let mut w = Worker::start(&fresh.dest.root, random(), 0);
    w.ch.send(Preview, &[]);
    let observed = decode(&w.ch.expect(Done));
    w.reap(0);
    assert!(fresh.dest.baseline().is_none());
    let first = fresh.review();
    assert_eq!(first.head, observed);
    rows(&first.view, DRAFT);
    fresh.accept(first, Record::Commit).unwrap().unwrap();
    fresh.repeat_review();
    fresh.continue_editing();

    assert!(managed.reserve());
    managed.install(&a);
    let remembered = managed.dest.baseline().unwrap();
    let before = inspect::inventory(&managed.dest.root);
    assert!(matches!(
        managed.dest.git().open_encrypted(
            REPO,
            remembered.vault_id(),
            &remembered,
            PASSWORD.into(),
            catalog(),
            Limits::default()
        ),
        Err(Error::Storage(GitError::Conflict))
    ));
    assert!(before == inspect::inventory(&managed.dest.root));
    let incoming = managed.review();
    assert_eq!(incoming.head, observed);
    assert_ne!(incoming.head, remembered);
    rows(&incoming.view, DRAFT);
    assert!(!managed.reserve());
    let prior = managed.draft.as_ref().unwrap().revision();
    let editor = managed.accept(incoming, Record::Commit).unwrap().unwrap();
    let (old, draft) = managed.archive.last().unwrap();
    assert_eq!(*old, remembered);
    rows(draft.as_ref().unwrap(), WAVES);
    assert!(matches!(
        editor.apply(prior, vec![]),
        Err(json_vault::Error::Stale)
    ));
    drop(editor);
    managed.repeat_review();
    assert_eq!(managed.archive[0].0, remembered);
    managed.continue_editing();
}

#[test]
fn cancel_or_failed_record_keeps_b_reserved_until_explicit_return() {
    let (mut client, a, b) = history();
    let known = client.dest.baseline().unwrap();
    let draft = client.draft.as_ref().unwrap().revision();
    assert!(client.reserve());
    client.install(&a);
    let before = inspect::inventory(&client.dest.root);
    let choice = client.review();
    rows(&choice.view, DRAFT);
    drop(choice); // Cancel does not implicitly accept a restored copy.
    assert!(client.dest.blocked() && !client.reserve());
    let choice = client.review();
    assert!(client.accept(choice, Record::Fail).unwrap().is_none());
    assert!(client.dest.blocked() && !client.reserve());
    assert!(before == inspect::inventory(&client.dest.root));
    assert_eq!(client.dest.baseline().unwrap(), known);
    assert_eq!(client.draft.as_ref().unwrap().revision(), draft);
    let obsolete = client.review();
    client.install(&b);
    assert!(client.accept(obsolete, Record::Commit).unwrap().is_none());
    client.refuse_launch();
    let failed = client.review();
    assert!(client.accept(failed, Record::Fail).unwrap().is_none());
    client.refuse_launch();
    let returned = client.review();
    assert_eq!(returned.head, known);
    rows(&returned.view, TIDES);
    client.accept(returned, Record::Commit).unwrap().unwrap();
    assert_eq!(client.generation, 2);
    assert_eq!(
        client
            .archive
            .last()
            .unwrap()
            .1
            .as_ref()
            .unwrap()
            .revision(),
        draft
    );
    client.continue_editing();
}

#[test]
fn uncertain_retirement_keeps_both_generations_closed() {
    let (mut client, a, b) = history();
    assert!(client.reserve());
    client.install(&a);
    client.install(&b);
    client.refuse_launch();
    let before = inspect::inventory(&client.dest.root);
    let known = client.dest.baseline();
    let choice = client.review();
    assert!(client.accept(choice, Record::Uncertain).unwrap().is_none());
    assert!(client.dest.blocked() && !client.reserve());
    client.refuse_launch();
    let next = client.review();
    assert!(client.accept(next, Record::Commit).unwrap().is_none());
    assert!(client.dest.baseline() == known && client.draft.is_some());
    assert!(before == inspect::inventory(&client.dest.root));
}

#[test]
fn independent_identity_is_never_weakened() {
    let (mut client, _, b) = history();
    let id = client.identity.unwrap();
    let mut first = Association::new(Supervisor::new());
    first.identity = Some(id);
    assert!(first.reserve());
    first.install(&b);
    assert!(matches!(
        first.diagnose(first.dest.git(), "wrong"),
        Err(Error::UnlockFailed)
    ));
    let choice = first.review();
    rows(&choice.view, TIDES);
    assert_eq!(choice.head, client.dest.baseline().unwrap());
    drop(choice);
    assert!(first.dest.baseline().is_none());
    let (foreign, _, other) = history();
    assert!(foreign.identity != Some(id));
    first.install(&other);
    for password in [PASSWORD, "wrong"] {
        assert!(matches!(
            first.diagnose(first.dest.git(), password),
            Err(Error::Binding)
        ));
    }
    assert!(first.dest.baseline().is_none());
    let prior = client.dest.confirmed.clone();
    client.identity = foreign.identity;
    assert!(matches!(
        client.diagnose(client.dest.git(), PASSWORD),
        Err(Error::Binding)
    ));
    assert!(client.dest.confirmed == prior);
    client.identity = Some(id);
    client.dest.confirmed = None;
    client.dest.continuous = false;
    let (view, observed) = client.diagnose(client.dest.git(), PASSWORD).unwrap();
    rows(&view, TIDES);
    assert_eq!(observed, prior.unwrap().head());
    assert!(client.dest.blocked() && !client.reserve() && client.dest.baseline().is_none());
    rows(client.draft.as_ref().unwrap(), WAVES);
}

fn competitor(client: &Association) -> Supervisor {
    let root = &client.dest.root;
    let mut writer = Supervisor::at(root.clone(), LocalGit::qualify(root).unwrap(), false);
    writer.confirmed = client.dest.confirmed.clone();
    writer
}

#[test]
fn same_rows_under_another_head_require_fresh_approval() {
    let (mut client, _, _) = history();
    let mut writer = competitor(&client);
    let b = client.dest.baseline();
    assert!(client.reserve());
    writer.run(ReapplyUndo, Fault::None);
    let selected = client.review();
    rows(&selected.view, DRAFT);
    let c = selected.head.clone();
    writer.run(EditBook, Fault::None);
    writer.run(ReapplyUndo, Fault::None);
    let before = inspect::inventory(&client.dest.root);
    assert!(matches!(
        client.accept(selected, Record::Commit),
        Err(Error::Storage(GitError::Conflict))
    ));
    assert!(client.dest.baseline() == b && client.dest.blocked());
    rows(client.draft.as_ref().unwrap(), WAVES);
    let renewed = client.review();
    rows(&renewed.view, DRAFT);
    assert_ne!(renewed.head, c);
    assert_eq!(renewed.head, writer.baseline().unwrap());
    assert!(before == inspect::inventory(&client.dest.root));
    client.accept(renewed, Record::Commit).unwrap().unwrap();
    client.continue_editing();
}

#[test]
fn writer_after_exact_reopen_blocks_save() {
    let (mut client, _, _) = history();
    let mut writer = competitor(&client);
    let b = client.dest.baseline().unwrap();
    let (db, base) = client
        .dest
        .git()
        .open_encrypted(
            REPO,
            b.vault_id(),
            &b,
            PASSWORD.into(),
            catalog(),
            Limits::default(),
        )
        .unwrap();
    writer.run(ReapplyUndo, Fault::None);
    let before = inspect::inventory(&client.dest.root);
    assert!(matches!(
        base.prepare_save(db.view().revision(), approve),
        Err(Error::Storage(GitError::Conflict))
    ));
    check(&db, TIDES, true);
    assert_eq!(client.dest.baseline().unwrap(), b);
    assert!(before == inspect::inventory(&client.dest.root));
    drop(base);
    assert!(client.reserve());
    let c = client.review();
    assert_ne!(c.head, b);
    rows(&c.view, DRAFT);
    rows(client.draft.as_ref().unwrap(), WAVES);
    client.accept(c, Record::Commit).unwrap().unwrap();
    client.continue_editing();
}

fn pending(fault: Fault) -> (Association, CopyOfRepo) {
    let mut s = Supervisor::new();
    s.run(Create, Fault::None);
    let a = CopyOfRepo::capture(&s);
    let mut client = Association::new(s);
    client.dest.run(EditBook, fault);
    (client, a)
}

fn diagnostic_only(
    client: &mut Association,
    git: &LocalGit,
    expected: &EncryptedHead,
    title: &str,
) {
    let before = inspect::inventory(&client.dest.root);
    let pending = client.dest.pending.clone();
    let confirmed = client.dest.confirmed.clone();
    let draft = client.draft.as_ref().map(View::revision);
    let (view, head) = client.diagnose(git, PASSWORD).unwrap();
    assert_eq!(&head, expected);
    rows(&view, title);
    assert!(client.dest.blocked() && !client.reserve());
    // A diagnostic on a newly qualified handle has no authorized reservation.
    let detached = Selection {
        view,
        head,
        reservation: Reservation {
            id: random(),
            generation: client.generation,
            source: 0,
            prior: client.dest.baseline(),
        },
    };
    assert!(client.accept(detached, Record::Commit).unwrap().is_none());
    client.refuse_launch();
    let stale = client.dest.retired;
    assert!(!client.dest.try_cancel(stale));
    if let Some(live) = &pending {
        assert!(!client.dest.try_cancel(live.op));
        assert!(client.dest.authorized);
    }
    if !client.dest.continuous || client.dest.git.is_none() {
        assert!(!client.dest.reconcile());
    }
    assert!(pending == client.dest.pending && confirmed == client.dest.confirmed);
    assert_eq!(draft, client.draft.as_ref().map(View::revision));
    assert!(before == inspect::inventory(&client.dest.root));
}

#[test]
fn pending_cannot_be_settled_by_either_copy() {
    let (mut client, a) = pending(Fault::LostReply);
    let b = CopyOfRepo::capture(&client.dest);
    let prior = client.dest.baseline().unwrap();
    let target = client.dest.pending.as_ref().unwrap().head();
    client.dest.continuous = false;
    for (copy, head, title) in [(&a, &prior, DRAFT), (&b, &target, TIDES)] {
        copy.install(&mut client.dest);
        let git = LocalGit::qualify(&client.dest.root).unwrap();
        diagnostic_only(&mut client, &git, head, title);
    }
}

#[test]
fn lost_pin_and_unexplained_replacement_are_diagnostic_only() {
    let (mut client, _) = pending(Fault::LostReply);
    let target = client.dest.pending.as_ref().unwrap().head();
    drop(client.dest.git.take());
    let git = LocalGit::qualify(&client.dest.root).unwrap();
    diagnostic_only(&mut client, &git, &target, TIDES);
    let (mut idle, a, _) = history();
    idle.dest.continuous = false;
    a.install(&mut idle.dest);
    let git = LocalGit::qualify(&idle.dest.root).unwrap();
    let (_, head) = idle.diagnose(&git, PASSWORD).unwrap();
    diagnostic_only(&mut idle, &git, &head, DRAFT);
}

#[test]
fn only_resolution_can_settle_continuous_attempts() {
    let mut creation = Association::new(Supervisor::new());
    creation.dest.run(Create, Fault::LostReply);
    let target = creation.dest.pending.as_ref().unwrap().head();
    let git = LocalGit::qualify(&creation.dest.root).unwrap();
    diagnostic_only(&mut creation, &git, &target, DRAFT);
    creation.dest.recover();
    assert_eq!(creation.dest.baseline().unwrap(), target);
    let confirmed = creation.dest.confirmed.clone();
    let before = inspect::inventory(&creation.dest.root);
    assert!(creation.identity.is_none() && creation.dest.pending.is_none());
    let (view, observed) = creation.diagnose(creation.dest.git(), PASSWORD).unwrap();
    assert_eq!(observed, target);
    rows(&view, DRAFT);
    assert!(creation.reserve());
    let known = creation.review();
    assert_eq!(known.head, target);
    rows(&known.view, DRAFT);
    let mut conflicting = target.vault_id();
    conflicting[0] ^= 1;
    creation.identity = Some(conflicting);
    assert!(matches!(
        creation.diagnose(creation.dest.git(), PASSWORD),
        Err(Error::Binding)
    ));
    assert!(creation.dest.confirmed == confirmed && creation.dest.pending.is_none());
    assert!(before == inspect::inventory(&creation.dest.root));
    for fault in [Fault::LostReply, Fault::ReplayEcho] {
        let (mut client, _) = pending(fault);
        let git = LocalGit::qualify(&client.dest.root).unwrap();
        let (expected, title) = if fault == Fault::LostReply {
            (client.dest.pending.as_ref().unwrap().head(), TIDES)
        } else {
            (client.dest.baseline().unwrap(), DRAFT)
        };
        diagnostic_only(&mut client, &git, &expected, title);
        client.dest.recover();
        assert_eq!(client.dest.baseline().unwrap(), expected);
        assert!(!client.dest.blocked());
        rows(client.draft.as_ref().unwrap(), WAVES);
    }
    let (client, _) = pending(Fault::Retention);
    assert!(client.dest.stopped && !client.dest.authorized && client.dest.pending.is_none());
    let (view, head) = client.diagnose(client.dest.git(), PASSWORD).unwrap();
    assert_eq!(head, client.dest.baseline().unwrap());
    rows(&view, DRAFT);
}

#[test]
fn unacknowledged_successor_preserves_adopted_head() {
    let (mut client, a, _) = history();
    assert!(client.reserve());
    client.install(&a);
    let choice = client.review();
    let prior = choice.head.clone();
    client.accept(choice, Record::Commit).unwrap().unwrap();
    client.dest.run(Continue, Fault::LostReply);
    assert_eq!(client.dest.adopted.as_ref(), Some(&prior));
    assert!(client.dest.confirmed.is_none());
    let target = client.dest.pending.as_ref().unwrap().head();
    let git = LocalGit::qualify(&client.dest.root).unwrap();
    diagnostic_only(&mut client, &git, &target, WAVES);
    assert_eq!(client.dest.adopted.as_ref(), Some(&prior));
    client.dest.recover();
    assert_eq!(client.dest.baseline().unwrap(), target);
    client.dest.run(Restart, Fault::None);
}
