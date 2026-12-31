use super::tests::{put, schema};
use super::*;
use std::{
    io::{BufRead, Write},
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
};
type Hook = Box<dyn FnOnce() -> Result<(), VaultError>>;
thread_local! {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) static EUID: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
    static HOOK: std::cell::RefCell<Option<Hook>> = const { std::cell::RefCell::new(None) };
    static FAIL_SYNC:std::cell::RefCell<Option<PathBuf>>=const{std::cell::RefCell::new(None)};
    static POINT: std::cell::Cell<&'static str> = const { std::cell::Cell::new("") };
}
pub(crate) fn before_sync(path: &Path) -> Result<(), VaultError> {
    hit("object-sync")?;
    if FAIL_SYNC.with_borrow(|p| p.as_deref() == Some(path)) {
        FAIL_SYNC.take();
        return Err(Io(io::ErrorKind::StorageFull));
    }
    Ok(())
}
fn at(point: &'static str, action: impl FnOnce() -> Result<(), VaultError> + 'static) {
    POINT.set(point);
    HOOK.with_borrow_mut(|hook| *hook = Some(Box::new(action)));
}
#[cfg(feature = "remote")]
pub(crate) fn receiving() -> bool {
    POINT.get() == "receive"
}
pub(crate) fn hit(point: &str) -> Result<(), VaultError> {
    if POINT.get() == point
        && let Some(f) = HOOK.take()
    {
        f()?;
    }
    Ok(())
}
fn create(path: &Path) -> Vault {
    Vault::create(path, schema(), Options::plain(), ObjectFormat::Sha256).unwrap()
}
fn open(path: &Path) -> Vault {
    Vault::open(path, schema(), Options::plain()).unwrap()
}
fn edit(v: &Vault, s: &str) {
    v.db()
        .apply(v.db().view().revision(), vec![put("a", s)])
        .unwrap();
}
fn check(v: &Vault, s: &str) {
    assert_eq!(
        v.db()
            .view()
            .collection("items")
            .unwrap()
            .get("a")
            .unwrap()
            .unwrap()["v"],
        s
    );
}

#[test]
fn save_boundaries() {
    for encrypted in [false, true] {
        let opts = || {
            if encrypted {
                Options::password("test".into())
            } else {
                Options::plain()
            }
        };
        let open = |p: &Path| Vault::open(p, schema(), opts()).unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let p = scratch.path().join("v");
        let v = Arc::new(Vault::create(&p, schema(), opts(), ObjectFormat::Sha256).unwrap());
        edit(&v, "A");
        v.save().unwrap();
        edit(&v, "B");
        let other = v.clone();
        at("prepared", move || {
            assert_eq!(other.save(), Err(Busy));
            assert_eq!(other.discard(), Err(Busy));
            edit(&other, "A");
            Ok(())
        });
        v.save().unwrap();
        check(&open(&p), "B");
        assert_eq!(v.changes().len(), 1);
        let old = v.head();
        at("prepared", || Err(Io(io::ErrorKind::StorageFull)));
        assert_eq!(v.save(), Err(Io(io::ErrorKind::StorageFull)));
        assert_eq!(v.head(), old);
        assert_eq!(v.changes().len(), 1);
        check(&open(&p), "B");
        at("flush", || Err(Io(io::ErrorKind::Other)));
        assert_eq!(v.save(), Err(Io(io::ErrorKind::Other)));
        assert_ne!(v.head(), old);
        let accepted = v.head();
        at("flush", || Err(Io(io::ErrorKind::StorageFull)));
        assert_eq!(v.save(), Err(Io(io::ErrorKind::StorageFull)));
        assert_eq!(v.save(), Ok(accepted));
        assert!(v.changes().is_empty());
        check(&open(&p), "A");
        edit(&v, "C");
        v.save().unwrap();
        check(&open(&p), "C");
    }
}
#[test]
fn callback_can_save() {
    let scratch = tempfile::tempdir().unwrap();
    let p = scratch.path().join("v");
    let v = create(&p);
    edit(&v, "A");
    v.db()
        .update_many(
            v.db()
                .view()
                .collection("items")
                .unwrap()
                .find()
                .where_eq("v", "A"),
            |row| {
                assert_eq!(v.discard(), Err(Busy));
                v.save().unwrap();
                row["v"] = "B".into();
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(v.changes().len(), 1);
    check(&open(&p), "A");
    v.save().unwrap();
    check(&open(&p), "B");
}
#[test]
fn concurrent_callback() {
    let scratch = tempfile::tempdir().unwrap();
    let p = scratch.path().join("v");
    let v = create(&p);
    v.db()
        .apply(
            v.db().view().revision(),
            vec![put("a", "A"), put("451", "keep")],
        )
        .unwrap();
    std::thread::scope(|scope| {
        let (start, wait) = mpsc::channel();
        let (done, resume) = mpsc::channel();
        let vault = &v;
        scope.spawn(move || {
            vault
                .db()
                .update_many(
                    vault
                        .db()
                        .view()
                        .collection("items")
                        .unwrap()
                        .find()
                        .where_eq("v", "A"),
                    |row| {
                        start.send(()).unwrap();
                        resume.recv_timeout(Duration::from_secs(10)).unwrap();
                        row["v"] = "B".into();
                        Ok(())
                    },
                )
                .unwrap()
        });
        wait.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(v.discard(), Err(Busy));
        v.save().unwrap();
        done.send(()).unwrap();
    });
    assert_eq!(
        v.changes(),
        vec![Edit::put("items", serde_json::json!({"id":"a","v":"B"}))]
    );
    check(&open(&p), "A");
    check(&v, "B");
}
#[test]
fn appeared() {
    let scratch = tempfile::tempdir().unwrap();
    let p = scratch.path().join("v");
    let path = p.clone();
    at("rename", move || {
        std::fs::create_dir(&path)?;
        std::fs::write(path.join("keep"), "keep")?;
        Ok(())
    });
    assert!(matches!(
        Vault::create(&p, schema(), Options::plain(), ObjectFormat::Sha256),
        Err(Exists)
    ));
    assert_eq!(std::fs::read(p.join("keep")).unwrap(), b"keep");
}
#[test]
#[ignore = "started by interrupted"]
fn worker() {
    assert!(std::env::args().skip(1).eq([
        "--exact",
        "vault::faults::worker",
        "--ignored",
        "--nocapture"
    ]));
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).unwrap();
    let (token, stop) = line.trim().split_once(' ').unwrap();
    assert_eq!(std::fs::read_to_string("launch").unwrap(), token);
    let (mode, stop) = stop.split_once(' ').unwrap();
    let point = match stop {
        "object-sync" => "object-sync",
        "published" => "published",
        "rename" => "rename",
        "receive" => "receive",
        "verify" => "verify",
        "copy" => "copy",
        "merged" => "merged",
        "installed" => "installed",
        "objects" => "objects",
        "prepared" => "prepared",
        "flush" => "flush",
        _ => panic!(),
    };
    at(point, || {
        // The serial test harness prints the test name without a newline.
        println!("\npaused");
        io::stdout().flush().unwrap();
        let mut line = String::new();
        io::stdin().read_line(&mut line).unwrap();
        panic!("lost supervisor")
    });
    let path = Path::new("v");
    #[cfg(feature = "remote")]
    if let Some((action, port)) = mode.split_once(':') {
        let port: u16 = port.parse().unwrap();
        let remote = Remote::new(&format!("http://127.0.0.1:{port}/v.git"), "fixture").unwrap();
        if action == "download" {
            Vault::download(&remote, path, schema(), Options::plain()).unwrap();
        } else {
            let v = open(path);
            let incoming = v.fetch(&remote, &[]).unwrap().unwrap();
            v.merge(&incoming, vec![]).unwrap();
            hit("merged").unwrap();
            v.save().unwrap();
        }
        panic!("missed stop");
    }
    if mode == "rotate" {
        let v = Vault::open(path, schema(), Options::password("old".into())).unwrap();
        edit(&v, "B");
        v.change_password("new".into()).unwrap();
    } else if point == "rename" {
        create(path);
    } else {
        let v = open(path);
        edit(&v, "B");
        v.save().unwrap();
    }
    panic!("missed stop");
}
#[test]
fn interrupted() {
    for point in ["rename", "objects", "prepared", "flush"] {
        interrupt("save", point);
    }
}

#[test]
fn interrupted_rotation() {
    for point in ["objects", "object-sync", "prepared", "published", "flush"] {
        interrupt("rotate", point);
    }
}

fn stop<T>(scratch: &Path, mode: &str, point: &str, inspect: impl FnOnce() -> T) -> T {
    let token = crate::serialization::hex(getrandom::u64().unwrap().to_be_bytes());
    std::fs::write(scratch.join("launch"), &token).unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "vault::faults::worker",
            "--ignored",
            "--nocapture",
        ])
        .current_dir(scratch)
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "core.bare")
        .env("GIT_CONFIG_VALUE_0", "false")
        .env("GIT_DIR", "absent")
        .env("GIT_OBJECT_DIRECTORY", "other-objects")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut pipe = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in io::BufReader::new(stdout).lines().map_while(Result::ok) {
            if line == "paused" {
                let _ = tx.send(());
            }
        }
    });
    writeln!(pipe, "{token} {mode} {point}").unwrap();
    let paused = rx.recv_timeout(Duration::from_secs(15));
    let result = paused
        .as_ref()
        .ok()
        .map(|_| std::panic::catch_unwind(std::panic::AssertUnwindSafe(inspect)));
    let killed = child.kill();
    let status = child.wait().unwrap();
    reader.join().unwrap();
    assert!(!status.success());
    paused.unwrap();
    killed.unwrap();
    result.unwrap().unwrap()
}

fn interrupt(mode: &str, point: &str) {
    let rotate = mode == "rotate";
    let scratch = tempfile::tempdir().unwrap();
    let p = scratch.path().join("v");
    if point != "rename" {
        let v = if rotate { encrypted(&p) } else { create(&p) };
        edit(&v, "A");
        v.save().unwrap();
    }
    let concurrent = stop(scratch.path(), mode, point, || {
        if rotate || point == "rename" {
            return None;
        }
        let v = open(&p);
        edit(&v, "local");
        Some((v.save(), v.discard(), v.changes().is_empty()))
    });
    if rotate {
        let switched = matches!(point, "published" | "flush");
        check(&reopen(&p, switched), if switched { "B" } else { "A" });
        return;
    }
    if point == "rename" {
        assert!(!p.exists());
        create(&p);
    } else {
        assert_eq!(concurrent, Some((Err(Busy), Ok(()), true)));
        assert_eq!(p.join("refs/heads/main.lock").exists(), point == "prepared");
        check(&open(&p), if point == "flush" { "B" } else { "A" });
    }
    let v = open(&p);
    edit(&v, "C");
    v.save().unwrap();
    check(&open(&p), "C");
}

#[test]
fn abandoned_lock_survives_without_publication() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("v");
    let main = create(&p);
    let stale = open(&p);
    edit(&main, "saved");
    main.save().unwrap();
    let lock = p.join("refs/heads/main.lock");
    std::fs::write(&lock, b"abandoned").unwrap();
    assert_eq!(stale.save(), Err(Conflict));
    assert_eq!(std::fs::read(&lock).unwrap(), b"abandoned");
    main.discard().unwrap();
    assert_eq!(std::fs::read(&lock).unwrap(), b"abandoned");
    main.save().unwrap();
    assert_eq!(std::fs::read(&lock).unwrap(), b"abandoned");
    edit(&main, "next");
    main.save().unwrap();
    assert!(!lock.exists());
    check(&open(&p), "next");
}

// Exercise a linked temporary directory, as on macOS.
fn sync_test_path(parent: &Path) -> PathBuf {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(".", parent.join("alias")).unwrap();
        parent.join("alias/v")
    }
    #[cfg(not(unix))]
    parent.join("v")
}

#[test]
fn abandoned_loose_object_must_be_flushed() {
    let tmp = tempfile::tempdir().unwrap();
    let p = sync_test_path(tmp.path());
    let v = create(&p);
    edit(&v, "next");
    let (repo, head) = open_repo(&v.path).unwrap();
    let id = repo
        .write_blob(b"{\"id\":\"a\",\"v\":\"next\"}\n")
        .unwrap()
        .detach();
    FAIL_SYNC.set(Some(git::loose(&repo, id)));
    drop(repo);
    assert_eq!(v.save(), Err(Io(io::ErrorKind::StorageFull)));
    assert!(FAIL_SYNC.take().is_none());
    assert_eq!(open_repo(&p).unwrap().1, head);
    assert_eq!(v.changes().len(), 1);
    drop(v);
    let v = open(&p);
    edit(&v, "next");
    v.save().unwrap();
    check(&open(&p), "next");
}

#[test]
fn untouched_part_needs_no_flush_after_reopen() {
    let tmp = tempfile::tempdir().unwrap();
    let p = sync_test_path(tmp.path());
    let v = create(&p);
    v.db()
        .apply(v.db().view().revision(), vec![put("b", "keep")])
        .unwrap();
    let head = v.save().unwrap();
    drop(v);
    let v = open(&p);
    let (repo, _) = open_repo(&v.path).unwrap();
    let mut tree = git::snapshot(&repo, head).unwrap();
    tree.list(&repo, 1, |_| true).unwrap();
    let loose = git::loose(&repo, tree.id("items/3e.jsonl").unwrap());
    assert!(loose.is_file());
    FAIL_SYNC.set(Some(loose.clone()));
    edit(&v, "next");
    v.save().unwrap();
    assert_eq!(FAIL_SYNC.take(), Some(loose.clone()));
    check(&open(&p), "next");
    let head = v.head();
    edit(&v, "later");
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if !rustix::process::geteuid().is_root() {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o000)).unwrap();
        assert_eq!(v.save(), Err(Io(io::ErrorKind::PermissionDenied)));
        assert_eq!(open_repo(&p).unwrap().1, head);
    }
    std::fs::remove_file(loose).unwrap();
    assert_eq!(v.save(), Err(Damaged));
    assert_eq!(open_repo(&p).unwrap().1, head);
}

#[test]
fn mismatched_old_encrypted_digest() {
    for format in [ObjectFormat::Sha1, ObjectFormat::Sha256] {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("v");
        let opts = || Options::password("test".into());
        let v = Vault::create(&p, schema(), opts(), format).unwrap();
        v.db()
            .apply(
                v.db().view().revision(),
                vec![put("a", "old"), put("451", "keep")],
            )
            .unwrap();
        let h = v.save().unwrap();
        drop(v);
        let v = Vault::open(&p, schema(), opts()).unwrap();
        edit(&v, "new");
        // Change only the expected digest in memory. Keep the Git bytes intact.
        let original = v.session.saved.read().unwrap().digests.clone();
        v.session
            .saved
            .write()
            .unwrap()
            .digests
            .get_mut("items")
            .unwrap()
            .get_mut(&0xca)
            .unwrap()[0] ^= 1;
        assert_eq!(v.save(), Err(Damaged));
        assert_eq!(v.head(), h);
        assert_eq!(v.changes().len(), 1);
        check(&v, "new");
        let old = Vault::open(&p, schema(), opts()).unwrap();
        assert_eq!(old.head(), h);
        check(&old, "old");
        v.session.saved.write().unwrap().digests = original;
        v.save().unwrap();
        check(&Vault::open(&p, schema(), opts()).unwrap(), "new");
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn root_chmod_failure_stops_open_and_create() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("v");
    let deny = || Err(Io(io::ErrorKind::PermissionDenied));
    let parent = tmp.path().to_owned();
    at("staging", move || {
        let staging = parent.read_dir()?.next().unwrap()?.path();
        std::fs::set_permissions(staging, std::fs::Permissions::from_mode(0o755))?;
        at("chmod", || Err(Io(io::ErrorKind::PermissionDenied)));
        Ok(())
    });
    assert_eq!(
        Vault::create(&p, schema(), Options::plain(), ObjectFormat::Sha256).err(),
        Some(Io(io::ErrorKind::PermissionDenied))
    );
    assert!(!p.exists());
    drop(create(&p));
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    at("chmod", deny);
    assert_eq!(
        Vault::open(&p, schema(), Options::plain()).err(),
        Some(Io(io::ErrorKind::PermissionDenied))
    );
    assert_eq!(p.metadata().unwrap().permissions().mode() & 0o777, 0o755);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn foreign_owner_precedes_rows_and_upgrades() {
    use std::{
        os::unix::fs::MetadataExt,
        sync::atomic::{AtomicUsize, Ordering},
    };
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("v");
    let v = create(&path);
    edit(&v, "A");
    v.save().unwrap();
    drop(v);
    let meta = path.metadata().unwrap();
    assert_eq!(meta.mode() & 0o7777, 0o700);
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let next = DbSchema::from(&schema())
        .version(2)
        .change_rows("items", move |_| {
            count.fetch_add(1, Ordering::Relaxed);
            Ok(())
        })
        .build()
        .unwrap();
    at("rows", || Ok(()));
    EUID.set(Some(meta.uid() ^ 1));
    let result = Vault::open(&path, next.clone(), Options::plain());
    EUID.set(None);
    assert_eq!(result.err(), Some(Io(io::ErrorKind::PermissionDenied)));
    assert_eq!(path.metadata().unwrap().mode() & 0o7777, 0o700);
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    assert!(HOOK.with_borrow(Option::is_some));
    Vault::open(&path, next, Options::plain()).unwrap();
    assert!(HOOK.with_borrow(Option::is_none));
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn failed_objects_flush_keeps_prior_head() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("v");
    let v = create(&p);
    edit(&v, "A");
    v.save().unwrap();
    let prior = v.head();
    edit(&v, "B");
    FAIL_SYNC.set(Some(v.path.join("objects")));
    assert_eq!(v.save(), Err(Io(io::ErrorKind::StorageFull)));
    assert!(FAIL_SYNC.take().is_none());
    assert_eq!(v.head(), prior);
    assert_eq!(v.changes().len(), 1);
    let prior_vault = open(&p);
    assert_eq!(prior_vault.head(), prior);
    check(&prior_vault, "A");
    v.save().unwrap();
    check(&open(&p), "B");
}

#[cfg(windows)]
#[test]
fn reused_readonly_object_keeps_its_attributes() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("v");
    let v = create(&p);
    edit(&v, "first");
    let first = v.save().unwrap();
    let (repo, _) = open_repo(&p).unwrap();
    let mut tree = git::snapshot(&repo, first).unwrap();
    tree.list(&repo, 1, |_| true).unwrap();
    let path = git::loose(&repo, tree.id("items/ca.jsonl").unwrap());
    drop(repo);

    let mut permissions = path.metadata().unwrap().permissions();
    assert!(!permissions.readonly());
    permissions.set_readonly(true);
    std::fs::set_permissions(&path, permissions).unwrap();
    edit(&v, "second");
    v.save().unwrap();
    edit(&v, "first");
    FAIL_SYNC.set(Some(path.clone()));
    v.save().unwrap();
    assert_eq!(FAIL_SYNC.take().as_ref(), Some(&path));
    assert!(path.metadata().unwrap().permissions().readonly());
    check(&open(&p), "first");
}

fn encrypted(path: &Path) -> Vault {
    Vault::create(
        path,
        schema(),
        Options::password("old".into()),
        ObjectFormat::Sha256,
    )
    .unwrap()
}

fn reopen(path: &Path, rotated: bool) -> Vault {
    let (right, wrong) = if rotated {
        ("new", "old")
    } else {
        ("old", "new")
    };
    let attempt = |s: &str| Vault::open(path, schema(), Options::password(s.into()));
    assert!(matches!(attempt(wrong), Err(Password)));
    attempt(right).unwrap()
}

#[test]
fn rotation_failures_before_switch() {
    for point in ["objects", "object-sync", "prepared"] {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("v");
        let v = encrypted(&p);
        edit(&v, "A");
        let prior = v.save().unwrap();
        edit(&v, "B");
        at(point, || Err(Io(io::ErrorKind::StorageFull)));
        assert_eq!(
            v.change_password("new".into()),
            Err(Io(io::ErrorKind::StorageFull))
        );
        assert_eq!(v.head(), prior);
        assert_eq!(v.changes(), vec![put("a", "B")]);
        let disk = reopen(&p, false);
        assert_eq!(disk.head(), prior);
        check(&disk, "A");
        drop(disk);
        let retry = point == "prepared";
        if retry {
            v.change_password("new".into()).unwrap();
        } else {
            v.save().unwrap();
        }
        check(&reopen(&p, retry), "B");
    }
}

#[test]
fn rotation_after_switch_before_acknowledgement() {
    for last in ["B", "C", "A"] {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("v");
        let v = Arc::new(encrypted(&p));
        edit(&v, "A");
        let prior = v.save().unwrap();
        edit(&v, "B");
        let live = v.clone();
        at("published", move || {
            if last != "B" {
                edit(&live, last);
            }
            Err(Io(io::ErrorKind::Other))
        });
        assert_eq!(
            v.change_password("new".into()),
            Err(Io(io::ErrorKind::Other))
        );
        assert_eq!(v.head(), prior);
        let expected = if last == "A" {
            vec![]
        } else {
            vec![put("a", last)]
        };
        assert_eq!(v.changes(), expected);
        let landed = open_repo(&p).unwrap().1;
        assert_eq!(v.save(), Err(Conflict));
        let disk = reopen(&p, true);
        assert_eq!(disk.head(), landed);
        assert_ne!(disk.head(), prior);
        check(&disk, "B");
        check(&v, last);
        if last == "B" {
            continue;
        }
        // Recover the user's live row even when changes() is empty.
        let row = |v: &Vault| {
            v.db()
                .view()
                .collection("items")
                .unwrap()
                .get("a")
                .unwrap()
                .unwrap()
        };
        assert_ne!(row(&v), row(&disk));
        disk.db()
            .apply(
                disk.db().view().revision(),
                vec![Edit::put("items", row(&v))],
            )
            .unwrap();
        disk.save().unwrap();
        check(&reopen(&p, true), last);
    }
}

#[test]
fn rotation_final_flush() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("v");
    let v = encrypted(&p);
    edit(&v, "A");
    let prior = v.head();
    at("flush", || Err(Io(io::ErrorKind::StorageFull)));
    assert_eq!(
        v.change_password("new".into()),
        Err(Io(io::ErrorKind::StorageFull))
    );
    let head = v.head();
    assert_ne!(head, prior);
    assert!(v.changes().is_empty());
    assert_eq!(v.save(), Ok(head));
    check(&reopen(&p, true), "A");
    edit(&v, "B");
    v.discard().unwrap();
    check(&v, "A");
    edit(&v, "C");
    v.save().unwrap();
    check(&reopen(&p, true), "C");
}

#[test]
fn rotation_keeps_later_edits() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("v");
    let v = Arc::new(encrypted(&p));
    edit(&v, "A");
    let other = v.clone();
    at("prepared", move || {
        assert_eq!(other.change_password("next".into()), Err(Busy));
        edit(&other, "B");
        Ok(())
    });
    v.change_password("new".into()).unwrap();
    check(&reopen(&p, true), "A");
    assert_eq!(v.changes(), vec![put("a", "B")]);
    v.save().unwrap();
    check(&reopen(&p, true), "B");
}

#[test]
fn compact_recovers_only_fetch_copies() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v");
    drop(create(&path));
    Vault::compact(&path).unwrap();
    let pack = path.join("objects/pack");
    let copy = pack.join("tmp_pack_fetch_0123456789abcdef");
    let unrelated = pack.join("tmp_pack_fetch_short");
    std::fs::write(&copy, "partial").unwrap();
    std::fs::write(&unrelated, "keep").unwrap();
    let guard = git::lock(&path).unwrap();
    assert_eq!(Vault::compact(&path), Err(Busy));
    assert!(copy.exists());
    drop(guard);
    Vault::compact(&path).unwrap();
    assert!(!copy.exists());
    assert!(unrelated.exists());
}

#[test]
fn compact_exclusion_and_failed_staging() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("v");
    let v = create(&p);
    edit(&v, "old");
    let path = p.clone();
    at("prepared", move || {
        assert_eq!(Vault::compact(&path), Err(Busy));
        Ok(())
    });
    v.save().unwrap();
    assert!(HOOK.take().is_none());
    edit(&v, "new");
    let path = p.clone();
    at("header", move || {
        assert_eq!(open(&path).save(), Err(Busy));
        assert_eq!(Vault::compact(&path), Err(Busy));
        Err(Io(io::ErrorKind::StorageFull))
    });
    assert_eq!(Vault::compact(&p), Err(Io(io::ErrorKind::StorageFull)));
    let dir = p.join("objects/pack");
    assert_eq!(dir.read_dir().unwrap().count(), 0);
    let file = dir.join("tmp_pack_compact");
    at("written", move || {
        let mut bytes = std::fs::read(&file)?;
        *bytes.last_mut().unwrap() ^= 1;
        std::fs::write(file, bytes)?;
        Ok(())
    });
    assert!(Vault::compact(&p).is_err());
    assert_eq!(dir.read_dir().unwrap().count(), 0);
    check(&open(&p), "old");
    Vault::compact(&p).unwrap();
    v.save().unwrap();
    check(&open(&p), "new");
}

#[cfg(feature = "remote")]
use crate::Remote;
#[cfg(feature = "remote")]
#[allow(dead_code)]
#[path = "../../tests/vault/remote/server.rs"]
mod server;

#[cfg(feature = "remote")]
fn git(path: &Path, args: &[&str]) -> Vec<u8> {
    let out = Command::new("git")
        .current_dir(path)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{:?}: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

#[cfg(feature = "remote")]
#[test]
fn interrupted_transfers() {
    for (action, points) in [
        ("download", ["receive", "verify", "rename", "installed"]),
        ("fetch", ["receive", "verify", "merged", "copy"]),
    ] {
        for point in points {
            let scratch = tempfile::tempdir().unwrap();
            let dir = scratch.path();
            let path = dir.join("v");
            let host = server::Host::new("sha256");
            let remote = host.remote();
            let source = create(&dir.join("source"));
            edit(&source, "A");
            source.save().unwrap();
            source.push(&remote).unwrap();
            if action == "fetch" {
                Vault::download(&remote, &path, schema(), Options::plain()).unwrap();
            }
            edit(&source, "B");
            source.save().unwrap();
            source.push(&remote).unwrap();
            let mode = format!("{action}:{}", host.port());
            let wrapper = stop(dir, &mode, point, || {
                let wrapper = dir
                    .read_dir()
                    .unwrap()
                    .flatten()
                    .find(|e| e.file_name().to_string_lossy().starts_with(".vault-"))
                    .unwrap()
                    .path();
                git::staging::cleanup(&path);
                let pack = wrapper.join("repo/objects/pack");
                if point == "receive" {
                    assert_eq!(std::fs::read(pack.join("incoming")).unwrap(), b"PACK");
                }
                if point == "verify" {
                    assert!(pack.join("incoming.idx").is_file());
                }
                assert!(wrapper.join("lock").is_file());
                assert_eq!(wrapper.join("repo").is_dir(), point != "installed");
                wrapper
            });
            if action == "fetch" {
                let pack = path.join("objects/pack");
                let copied = || {
                    pack.read_dir().unwrap().flatten().any(|e| {
                        e.file_name()
                            .to_string_lossy()
                            .starts_with("tmp_pack_fetch_")
                    })
                };
                assert_eq!(copied(), point == "copy");
                check(&open(&path), "A");
                assert!(wrapper.exists());
                Vault::compact(&path).unwrap();
                assert!(!copied());
                check(&open(&path), "A");
            } else {
                let retry = Vault::download(&remote, &path, schema(), Options::plain());
                if point == "installed" {
                    assert!(matches!(retry, Err(Exists)));
                } else {
                    retry.unwrap();
                }
                check(&open(&path), "B");
            }
            assert!(!wrapper.exists());
        }
    }
}

#[cfg(feature = "remote")]
#[test]
fn cancel_at_install() {
    use std::time::Instant;
    let host = server::Host::new("sha256");
    let scratch = tempfile::tempdir().unwrap();
    let source = create(&scratch.path().join("source"));
    source.push(&host.remote()).unwrap();
    for point in ["receive", "verify", "rename", "installed"] {
        let path = scratch.path().join(point);
        let remote = Arc::new(host.remote());
        let cancel = remote.clone();
        at(point, move || {
            cancel.cancel();
            Ok(())
        });
        let start = Instant::now();
        let result = Vault::download(&remote, &path, schema(), Options::plain());
        assert!(start.elapsed() < Duration::from_secs(5));
        assert!(HOOK.take().is_none());
        if point == "installed" {
            assert_eq!(result.unwrap().head(), source.head());
            assert_eq!(open(&path).head(), source.head());
        } else {
            assert_eq!(result.err(), Some(Io(io::ErrorKind::Interrupted)));
            assert!(!path.exists());
        }
        assert!(
            scratch
                .path()
                .read_dir()
                .unwrap()
                .flatten()
                .all(|e| !e.file_name().to_string_lossy().starts_with(".vault-"))
        );
    }
}
