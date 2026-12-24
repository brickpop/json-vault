//! Synthetic plaintext only. A supervisor retains receipts while separate processes
//! create, edit and reopen a disposable bare repository. No power-loss claim.
#![cfg(all(target_os = "linux", feature = "local-git"))]

#[path = "common/git.rs"]
mod git;
use json_vault::{
    Database, DbSchema, Document, Edit, Error, Limits, Model, Type,
    local_git::{GitError, LocalGit, Plan, PublishError, Publisher, Receipt, Resolution},
};
use rustix::fs::{CWD, RenameFlags, renameat_with};
use serde_json::json;
use std::{
    env, fs,
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const REPO: &str = "library.git";
const TIMEOUT: Duration = Duration::from_secs(30);

#[test]
fn create_save_reopen() {
    let root = Root::new();
    let create = root.spawn("create", None).publish();
    let save = root.spawn("edit", Some(&create)).publish();
    assert_ne!(create.target(), save.target());
    root.spawn("read", Some(&save)).finish();
    verify_git(&root.0);
}

// Independent snapshot goldens, including the final LF on each JSONL file.
const AUTHORS: &[u8] = b"{\"id\":\"a1\",\"name\":\"Ada\"}\n";
const BOOKS: &[u8] = b"{\"authorId\":\"a1\",\"id\":\"b1\",\"title\":\"Tides\"}\n";
const MANIFEST: &str = concat!(
    r#"{"binding":"ab33af7b87f926ce5c74db45ec23158057e6c7770da894dd5427b45b688ac0a0","files":["#,
    r#"{"bytes":25,"collection":"authors","rows":1,"sha256":"#,
    r#""02c9a3e3c7a2ebd0eec722884eb758e2aeed6ee0708406d24e66c947de33e337"},"#,
    r#"{"bytes":44,"collection":"books","rows":1,"sha256":"#,
    r#""579d8572d8dad2097616a32e4b1f7080ced4195d726ff97561ea040939cd6956"}],"#,
    r#""format":1,"mode":"plain","schema":1}"#,
);

fn catalog() -> DbSchema {
    catalog_indexed_by("authorId")
}

fn catalog_indexed_by(field: &str) -> DbSchema {
    let authors = Model::closed("authors")
        .primary_key("id", Type::Text)
        .required("name", Type::Text);
    let books = Model::closed("books")
        .primary_key("id", Type::Text)
        .required_reference("authorId", "authors")
        .index(field)
        .required("title", Type::Text);
    DbSchema::new(1)
        .add_model(authors)
        .add_model(books)
        .build()
        .unwrap()
}

fn book(title: &str) -> Document {
    json!({"id":"b1","authorId":"a1","title":title})
}

fn initial() -> Database {
    Database::memory(
        catalog(),
        vec![
            ("books", book("Draft")),
            ("authors", json!({"id":"a1","name":"Ada"})),
        ],
    )
    .unwrap()
}

fn check(db: &Database, title: &str) {
    let view = db.view();
    let books = view.collection("books").unwrap();
    assert!(
        view.collection("authors").unwrap().get("a1").unwrap()
            == Some(json!({"id":"a1","name":"Ada"}))
    );
    assert!(books.get("b1").unwrap() == Some(book(title)));
    assert!(books.find().where_eq("authorId", "a1").collect().unwrap() == [book(title)]);
}

fn edit(db: &Database, title: &str) {
    let changed = db
        .apply(
            db.view().revision(),
            vec![Edit::replace("books", "b1", book(title))],
        )
        .unwrap();
    assert_eq!(changed.changed, 1);
    assert_eq!(db.view().revision(), changed.revision);
}

fn dispatch(plan: Plan<'_>, role: &str) {
    let receipt = plan.receipt();
    write_private(Path::new("pending"), &receipt.to_bytes());
    renameat_with(CWD, "pending", CWD, "offer", RenameFlags::NOREPLACE).unwrap();
    let mut response = [0];
    std::io::stdin().read_exact(&mut response).unwrap();
    if response == [0] {
        return;
    }
    assert_eq!(response, [1]);
    let result = plan.publish();
    if role == "loser" {
        assert!(matches!(
            result,
            Err(PublishError::Rejected(GitError::Conflict))
        ));
    } else {
        assert_eq!(result.unwrap(), receipt.target());
    }
}

#[test]
fn missing_receipt_is_rejected() {
    assert!(Receipt::from_bytes(&[]).is_err());
}

#[test]
#[ignore = "only the supervisor launches this child in its private directory"]
fn worker() {
    let role = env::var("JV_WORKER").expect("missing worker role");
    let mut launch = [0; 16];
    std::io::stdin().read_exact(&mut launch).unwrap();
    let dir = env::current_dir().unwrap();
    assert!(dir.ends_with(format!("{role}-{:032x}", u128::from_le_bytes(launch))));
    let git = LocalGit::qualify(dir.parent().unwrap()).unwrap();
    if role == "create" {
        let plan = git.prepare_plain_create(REPO, &initial().view()).unwrap();
        dispatch(plan, &role);
    } else {
        let expected = read_receipt(Path::new("expected"));
        let (db, base) = git.open_plain(REPO, catalog(), Limits::default()).unwrap();
        assert_eq!(base, expected.target());
        let clean = db.view();
        assert!(clean.dirty_keys().is_empty());
        match role.as_str() {
            "edit" | "loser" => {
                check(&db, "Draft");
                let title = if role == "edit" { "Tides" } else { "Waves" };
                edit(&db, title);
                let pinned = db.view();
                dispatch(git.prepare_plain_save(&base, &pinned).unwrap(), &role);
                assert_eq!(db.view().revision(), pinned.revision());
                assert!(db.view().dirty_keys() == [("books".into(), "b1".into())]);
                check(&db, title);
            }
            "read" => {
                check(&db, "Tides");
                assert_eq!(
                    db.apply(clean.revision(), vec![Edit::delete("authors", "a1")])
                        .unwrap_err(),
                    Error::Reference
                );
                edit(&db, "Waves");
                assert_eq!(
                    db.apply(clean.revision(), vec![Edit::delete("books", "b1")])
                        .unwrap_err(),
                    Error::Stale
                );
                check(&db, "Waves");
            }
            _ => panic!("unknown worker"),
        }
    }
    write_private(Path::new("done"), role.as_bytes());
}

fn directory(path: &Path) {
    fs::DirBuilder::new().mode(0o700).create(path).unwrap();
}

fn write_private(path: &Path, bytes: &[u8]) {
    fs::OpenOptions::new()
        .mode(0o600)
        .write(true)
        .create_new(true)
        .open(path)
        .unwrap()
        .write_all(bytes)
        .unwrap();
}

fn read_receipt(path: &Path) -> Receipt {
    let mut bytes = vec![];
    fs::File::open(path)
        .unwrap()
        .take(1025)
        .read_to_end(&mut bytes)
        .unwrap();
    assert!((1..=1024).contains(&bytes.len()));
    let receipt = Receipt::from_bytes(&bytes).unwrap();
    assert!(receipt.to_bytes() == bytes);
    receipt
}

fn random_id() -> u128 {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).unwrap();
    u128::from_le_bytes(bytes)
}

struct Root(PathBuf, LocalGit);

impl Root {
    fn new() -> Self {
        let path = env::temp_dir().join(format!("vault-{:032x}", random_id()));
        directory(&path);
        let git = LocalGit::qualify(&path).unwrap_or_else(|error| {
            fs::remove_dir_all(&path).unwrap();
            panic!("qualification failed: {error:?}");
        });
        Self(path, git)
    }

    fn spawn(&self, role: &'static str, expected: Option<&Receipt>) -> Worker {
        let id = random_id();
        let dir = self.0.join(format!("{role}-{id:032x}"));
        directory(&dir);
        if let Some(expected) = expected {
            write_private(&dir.join("expected"), &expected.to_bytes());
        }
        let child = Command::new(env::current_exe().unwrap())
            .args(["--exact", "worker", "--ignored"])
            .env_clear()
            .env("JV_WORKER", role)
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let mut run = Run::new(child);
        run.child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(&id.to_le_bytes())
            .unwrap();
        Worker { run, dir, role }
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

struct Run {
    child: Child,
    deadline: Instant,
}

impl Run {
    fn new(child: Child) -> Self {
        Self {
            child,
            deadline: Instant::now() + TIMEOUT,
        }
    }
    fn running(&mut self) -> bool {
        if let Some(status) = self.child.try_wait().unwrap() {
            assert!(status.success(), "unexpected exit {status}");
            return false;
        }
        assert!(Instant::now() < self.deadline, "process timeout");
        thread::sleep(Duration::from_millis(5));
        true
    }
    fn wait(&mut self) {
        while self.running() {}
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Worker {
    run: Run,
    dir: PathBuf,
    role: &'static str,
}

impl Worker {
    fn offer(&mut self) -> Receipt {
        let path = self.dir.join("offer");
        while !path.try_exists().unwrap() {
            assert!(self.run.running(), "missing receipt");
        }
        read_receipt(&path)
    }
    fn resume(mut self, publish: bool) {
        self.run
            .child
            .stdin
            .take()
            .unwrap()
            .write_all(&[u8::from(publish)])
            .unwrap();
        self.finish();
    }
    fn publish(mut self) -> Receipt {
        let receipt = self.offer();
        self.resume(true);
        receipt
    }
    fn finish(mut self) {
        self.run.wait();
        assert!(fs::read(self.dir.join("done")).unwrap() == self.role.as_bytes());
    }
}

// Only the clean, generated two-commit fixture goes through Git.
fn verify_git(root: &Path) {
    let home = root.join("empty");
    directory(&home);
    let executable = git::executable();
    let git = |args: &[&str]| {
        let child = Command::new(&executable)
            .current_dir(root.join(REPO))
            .env_clear()
            .env("HOME", &home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ALLOW_PROTOCOL", "")
            .args([
                "--no-pager",
                "--no-replace-objects",
                "--git-dir=.",
                "-c",
                "protocol.allow=never",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "credential.helper=",
            ])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut run = Run::new(child);
        run.wait();
        let mut bytes = vec![];
        run.child
            .stdout
            .take()
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        bytes
    };
    assert!(git(&["rev-parse", "--is-bare-repository"]) == b"true\n");
    assert!(git(&["rev-parse", "--show-object-format"]) == b"sha256\n");
    assert!(git(&["rev-list", "--count", "HEAD"]) == b"2\n");
    assert!(
        git(&[
            "ls-tree",
            "--format=%(objectmode) %(objecttype) %(path)",
            "HEAD"
        ]) == b"100644 blob 000\n100644 blob 001\n100644 blob manifest\n"
    );
    assert!(git(&["cat-file", "blob", "HEAD:manifest"]) == MANIFEST.as_bytes());
    assert!(git(&["cat-file", "blob", "HEAD:000"]) == AUTHORS);
    assert!(git(&["cat-file", "blob", "HEAD:001"]) == BOOKS);
}

impl Root {
    fn resolve(&self, receipt: &Receipt, publisher: Publisher) -> Resolution {
        self.1
            .resolve_plain(REPO, catalog(), Limits::default(), receipt, publisher)
            .unwrap()
    }
    fn reopen(&self, receipt: &Receipt, title: &str) -> Database {
        let (db, head) = self
            .1
            .open_plain(REPO, catalog(), Limits::default())
            .unwrap();
        assert_eq!(head, receipt.target());
        assert!(db.view().dirty_keys().is_empty());
        check(&db, title);
        db
    }
}

#[test]
fn competing_editor_keeps_its_draft() {
    let root = Root::new();
    let first = root.spawn("create", None).publish();
    let mut loser = root.spawn("loser", Some(&first));
    let attempt = loser.offer();
    let winner = root.spawn("edit", Some(&first)).publish();
    loser.resume(true);
    assert_ne!(winner.target(), attempt.target());
    root.reopen(&winner, "Tides");
    assert!(matches!(
        root.resolve(&first, Publisher::Stopped),
        Resolution::Unresolved
    ));
}

#[test]
fn only_a_reaped_publisher_can_be_declared_stopped() {
    let root = Root::new();
    let mut previous = None;
    for (role, title) in [("create", "Draft"), ("edit", "Tides")] {
        let mut cancelled = root.spawn(role, previous.as_ref());
        let abandoned = cancelled.offer();
        cancelled.resume(false);
        assert!(matches!(
            root.resolve(&abandoned, Publisher::Stopped),
            Resolution::Unchanged
        ));

        let mut live = root.spawn(role, previous.as_ref());
        let retained = live.offer();
        assert_ne!(abandoned.target(), retained.target());
        assert!(matches!(
            root.resolve(&retained, Publisher::Unknown),
            Resolution::Unresolved
        ));
        live.resume(true);
        assert!(
            matches!(root.resolve(&retained,Publisher::Stopped),Resolution::Confirmed(head) if head==retained.target())
        );
        root.reopen(&retained, title);
        previous = Some(retained);
    }
}

#[test]
fn existing_destination_refuses_replacement() {
    let root = Root::new();
    let first = root.spawn("create", None).publish();
    let candidate = initial();
    edit(&candidate, "Other");
    let view = candidate.view();
    match root.1.prepare_plain_create(REPO, &view) {
        Err(GitError::Exists) => (),
        Ok(plan) => {
            let _retained = plan.receipt();
            assert!(matches!(
                plan.publish(),
                Err(PublishError::Rejected(GitError::Exists))
            ));
        }
        Err(_) => panic!("unexpected create refusal"),
    }
    check(&candidate, "Other");
    assert_eq!(candidate.view().revision(), view.revision());
    assert_eq!(candidate.view().dirty_keys().len(), 1);
    root.reopen(&first, "Draft");
}

#[test]
fn confirmation_covers_only_the_submitted_revision() {
    for recover in [false, true] {
        for later in ["Draft", "Waves"] {
            let root = Root::new();
            let first = root.spawn("create", None).publish();
            let db = root.reopen(&first, "Draft");
            edit(&db, "Tides");
            let submitted = db.view();
            let save = root
                .1
                .prepare_plain_save(&first.target(), &submitted)
                .unwrap();
            let receipt = save.receipt();
            edit(&db, later);
            let live = db.view();
            assert_eq!(live.dirty_keys().is_empty(), later == "Draft");
            assert_ne!(submitted.revision(), live.revision());
            let reply = save.publish().unwrap();
            let confirmed = if recover {
                let Resolution::Confirmed(head) = root.resolve(&receipt, Publisher::Stopped) else {
                    panic!("missing confirmation");
                };
                head
            } else {
                reply
            };
            assert_eq!(confirmed, receipt.target());
            root.reopen(&receipt, "Tides");
            check(&db, later);
            assert_eq!(db.view().revision(), live.revision());
            let next = root.1.prepare_plain_save(&confirmed, &live).unwrap();
            let retained = next.receipt();
            assert_eq!(next.publish().unwrap(), retained.target());
            assert_ne!(retained.target(), confirmed);
            assert_ne!(retained.target(), first.target());
            root.reopen(&retained, later);
        }
    }
}

#[test]
fn confirmation_requires_the_original_destination_and_schema() {
    let root = Root::new();
    let receipt = root.spawn("create", None).publish();
    for (name, schema) in [
        ("other.git", catalog()),
        (REPO, catalog_indexed_by("title")),
    ] {
        assert!(matches!(
            root.1.resolve_plain(
                name,
                schema,
                Limits::default(),
                &receipt,
                Publisher::Stopped
            ),
            Ok(Resolution::Unresolved)
        ));
    }
    assert!(matches!(root.resolve(&receipt, Publisher::Stopped),
        Resolution::Confirmed(head) if head == receipt.target()));
    root.reopen(&receipt, "Draft");
}
