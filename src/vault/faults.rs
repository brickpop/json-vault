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
    static SYNCS:std::cell::Cell<usize>=const{std::cell::Cell::new(0)};
    static FAIL_SYNC:std::cell::RefCell<Option<PathBuf>>=const{std::cell::RefCell::new(None)};
    static POINT: std::cell::Cell<&'static str> = const { std::cell::Cell::new("") };
}
pub(crate) fn before_sync(path: &Path) -> Result<(), VaultError> {
    SYNCS.set(SYNCS.get() + 1);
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
    v.db.apply(v.db.view().revision(), vec![put("a", s)])
        .unwrap();
}
fn check(v: &Vault, s: &str) {
    assert_eq!(
        v.db.view()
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
    v.db.update_many(
        v.db.view()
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
    v.db.apply(
        v.db.view().revision(),
        vec![put("a", "A"), put("451", "keep")],
    )
    .unwrap();
    std::thread::scope(|scope| {
        let (start, wait) = mpsc::channel();
        let (done, resume) = mpsc::channel();
        let vault = &v;
        scope.spawn(move || {
            vault
                .db
                .update_many(
                    vault
                        .db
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
    let point = match stop {
        "rename" => "rename",
        "objects" => "objects",
        "prepared" => "prepared",
        "flush" => "flush",
        _ => panic!(),
    };
    at(point, || {
        println!("paused");
        io::stdout().flush().unwrap();
        let mut line = String::new();
        io::stdin().read_line(&mut line).unwrap();
        panic!("lost supervisor")
    });
    let path = Path::new("v");
    if point == "rename" {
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
        let scratch = tempfile::tempdir().unwrap();
        let p = scratch.path().join("v");
        if point != "rename" {
            let v = create(&p);
            edit(&v, "A");
            v.save().unwrap();
        }
        let token = crate::serialization::hex(getrandom::u64().unwrap().to_be_bytes());
        std::fs::write(scratch.path().join("launch"), &token).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "vault::faults::worker",
                "--ignored",
                "--nocapture",
            ])
            .current_dir(scratch.path())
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
        writeln!(pipe, "{token} {point}").unwrap();
        let paused = rx.recv_timeout(Duration::from_secs(15));
        let busy = if point != "rename" && paused.is_ok() {
            let v = open(&p);
            Some((v.save(), v.discard()))
        } else {
            None
        };
        let killed = child.kill();
        let status = child.wait().unwrap();
        reader.join().unwrap();
        assert!(!status.success());
        paused.unwrap();
        killed.unwrap();
        if point == "rename" {
            assert!(!p.exists());
            create(&p);
        } else {
            assert_eq!(busy, Some((Err(Busy), Err(Busy))));
            assert_eq!(p.join("refs/heads/main.lock").exists(), point == "prepared");
            check(&open(&p), if point == "flush" { "B" } else { "A" });
        }
        let v = open(&p);
        edit(&v, "C");
        v.save().unwrap();
        check(&open(&p), "C");
    }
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
    v.db.apply(v.db.view().revision(), vec![put("b", "keep")])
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
    std::fs::remove_file(loose).unwrap();
    edit(&v, "later");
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
        v.db.apply(
            v.db.view().revision(),
            vec![put("a", "old"), put("451", "keep")],
        )
        .unwrap();
        let h = v.save().unwrap();
        drop(v);
        let v = Vault::open(&p, schema(), opts()).unwrap();
        edit(&v, "new");
        // Change only the expected digest in memory. Keep the Git bytes intact.
        let original = v.saved.read().unwrap().digests.clone();
        v.saved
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
        v.saved.write().unwrap().digests = original;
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

#[test]
#[ignore = "10,000 rows and up to 2,560 part files"]
fn encrypted_save_cost() {
    use crate::{Model, Type};
    use std::time::Instant;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("v");
    let opts = || Options::password("test".into());
    let mut builder = DbSchema::new(1);
    let mut edits = vec![];
    let put = |collection: &str, i, value| {
        Edit::put(
            collection,
            serde_json::json!({"id":format!("{i:032}"),"v":value}),
        )
    };
    for c in 0..10 {
        let name = format!("c{c}");
        builder = builder.add_model(
            Model::closed(&name)
                .primary_key("id", Type::Text)
                .required("v", Type::Text),
        );
        for i in 0..1000 {
            edits.push(put(&name, i, "a".repeat(352)));
        }
    }
    let schema = builder.build().unwrap();
    let run = |label: &str, v: &Vault, edits| {
        v.db().apply(v.db().view().revision(), edits).unwrap();
        git::READS.take();
        SYNCS.set(0);
        let start = Instant::now();
        v.save().unwrap();
        let elapsed = start.elapsed();
        let reads = git::READS.take().len();
        let flushes = SYNCS.get();
        println!("{label} {elapsed:?}, {reads} object reads, {flushes} file flushes");
        (reads, flushes)
    };
    let v = Vault::create(&path, schema.clone(), opts(), ObjectFormat::Sha256).unwrap();
    let (_, full) = run("full", &v, edits);
    drop(v);
    let v = Vault::open(&path, schema.clone(), opts()).unwrap();
    let (reads, cold) = run(
        "first edit after reopen",
        &v,
        vec![put("c0", 0, "b".repeat(352))],
    );
    let (_, warm) = run("second edit", &v, vec![put("c0", 0, "c".repeat(352))]);
    assert!(full > 2000);
    assert!(cold < 20 && reads < 32);
    assert_eq!(warm, cold);
    drop(v);
    Vault::open(&path, schema, opts()).unwrap();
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
