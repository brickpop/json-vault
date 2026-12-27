//! Exercise the real switch, lock and barriers on disposable synthetic repositories.
use super::*;
use crate::{Edit, View};
use serde_json::json;
use std::{cell::Cell, os::unix::fs::MetadataExt};

const NAME: &str = "library.git";
fn db(id: &str) -> Database {
    Database::memory(schema(), vec![("items", json!({"id":id}))]).unwrap()
}
fn create(git: &LocalGit) -> Head {
    git.prepare_plain_create(NAME, &db("a").view())
        .unwrap()
        .publish()
        .unwrap()
}
fn plan<'a>(git: &'a LocalGit, base: Option<&Head>, view: &View) -> Plan<'a> {
    match base {
        None => git.prepare_plain_create(NAME, view),
        Some(head) => git.prepare_plain_save(head, view),
    }
    .unwrap()
}
fn resolve(git: &LocalGit, r: &Receipt) -> Resolution {
    let before = hooks::publications();
    let result = git
        .resolve_plain(NAME, schema(), Limits::default(), r, Publisher::Stopped)
        .unwrap();
    assert_eq!(hooks::publications(), before);
    result
}

#[test]
fn receipt_is_bounded_canonical_and_redacted() {
    let _scope = hooks::scope();
    let s = Scratch::new();
    let git = LocalGit::qualify(&s.0).unwrap();
    let source = db("synthetic-secret");
    let p = plan(&git, None, &source.view());
    let r = p.receipt();
    let bytes = r.to_bytes();
    assert!(bytes.len() <= 1024);
    assert_eq!(format!("{r:?}"), "Receipt(..)");
    assert_eq!(format!("{:?}", r.target()), "Head(..)");
    assert!(!String::from_utf8_lossy(&bytes).contains("synthetic-secret"));
    assert_eq!(Receipt::from_bytes(&bytes), Ok(r.clone()));
    for n in 0..bytes.len() {
        assert_eq!(Receipt::from_bytes(&bytes[..n]), Err(InvalidInput));
    }
    for bad in [
        vec![0; 1025],
        [bytes.as_slice(), b"\0"].concat(),
        [b"X", &bytes[1..]].concat(),
    ] {
        assert_eq!(Receipt::from_bytes(&bad), Err(InvalidInput));
    }
    assert_eq!(fs::read_dir(&s.0).unwrap().count(), 0);
    let head = p.publish().unwrap();
    let other = DbSchema::new(2)
        .add_model(Model::closed("items").primary_key("id", Type::Text))
        .build()
        .unwrap();
    let view = Database::memory(other, vec![]).unwrap().view();
    assert!(matches!(git.prepare_plain_save(&head, &view), Err(Binding)));
    requests();
    assert_eq!(
        git.resolve_plain(
            NAME,
            schema(),
            Limits::default().max_rows(0),
            &r,
            Publisher::Stopped
        ),
        Err(InvalidInput)
    );
    assert!(requests().is_empty());
    let mut wrong = r.clone();
    wrong.attempt = if r.attempt.starts_with('0') {
        "1".repeat(32)
    } else {
        "0".repeat(32)
    };
    assert_eq!(resolve(&git, &wrong), Resolution::Unresolved);
    wrong = r.clone();
    wrong.parent = Some(ObjectId::Sha256([1; 32]));
    assert_eq!(resolve(&git, &wrong), Resolution::Unresolved);
    assert_eq!(resolve(&git, &r), Resolution::Confirmed(head));
}

use hooks::{file_syncs, inject, syncs};
#[test]
fn every_publication_barrier_preserves_a_complete_snapshot() {
    let _scope = hooks::scope();
    use PublishError::*;
    // One blob, manifest, tree and commit. Create syncs the parent after
    // switching. Save syncs the ref, both rename directories and their parents.
    for (save, before, after) in [(false, 26, 1), (true, 24, 7)] {
        for fault in 1..=before + after {
            let s = Scratch::new();
            let git = LocalGit::qualify(&s.0).unwrap();
            let base = save.then(|| create(&git));
            let source = db("b");
            let prior = source.view();
            source
                .apply(
                    prior.revision(),
                    vec![Edit::put("items", json!({"id":"c"}))],
                )
                .unwrap();
            let view = source.view();
            let p = plan(&git, base.as_ref(), &view);
            let r = p.receipt();
            inject(fault);
            let result = p.publish();
            assert_eq!(syncs().len(), fault);
            inject(0);
            let expected = if fault <= before {
                assert_eq!(result, Err(Rejected(Io)));
                assert_eq!(resolve(&git, &r), Resolution::Unchanged);
                base
            } else {
                assert_eq!(result, Err(Unknown));
                assert_eq!(resolve(&git, &r), Resolution::Confirmed(r.target()));
                Some(r.target())
            };
            assert_eq!(source.view().revision(), view.revision());
            assert_eq!(source.view().dirty_keys().len(), 1);
            assert!(
                prior
                    .collection("items")
                    .unwrap()
                    .get("c")
                    .unwrap()
                    .is_none()
            );
            if let Some(head) = expected {
                let (opened, current) = open(&git).unwrap();
                assert_eq!(current, head);
                let items = opened.collection("items").unwrap();
                for id in ["a", "b", "c"] {
                    assert_eq!(
                        items.get(id).unwrap().is_some(),
                        (id == "a") == (fault <= before)
                    );
                }
            } else {
                assert!(!s.0.join(NAME).exists());
            }
        }
    }
}

#[test]
fn recovery_never_confirms_a_failed_barrier() {
    let _scope = hooks::scope();
    for save in [false, true] {
        let s = Scratch::new();
        let git = LocalGit::qualify(&s.0).unwrap();
        let base = save.then(|| create(&git));
        let p = plan(&git, base.as_ref(), &db("b").view());
        let r = p.receipt();
        inject(1);
        assert_eq!(p.publish(), Err(PublishError::Rejected(Io)));
        for n in 1..=if save { 20 } else { 1 } {
            inject(n);
            assert_eq!(resolve(&git, &r), Resolution::Unresolved);
            assert_eq!(syncs().len(), n);
        }
        inject(0);
        assert_eq!(resolve(&git, &r), Resolution::Unchanged);
        let retry = plan(&git, base.as_ref(), &db("b").view());
        let next = retry.receipt();
        assert_ne!(r.target(), next.target());
        retry.publish().unwrap();
        let r = next;
        for n in 1..=20 {
            inject(n);
            assert_eq!(resolve(&git, &r), Resolution::Unresolved);
            assert_eq!(syncs().len(), n);
        }
        inject(0);
        assert_eq!(resolve(&git, &r), Resolution::Confirmed(r.target()));
    }
}

#[test]
fn linux_names_round_trip() {
    let s = Scratch::new();
    let git = LocalGit::qualify(&s.0).unwrap();
    for name in ["NUL.git", "library."] {
        let plan = git.prepare_plain_create(name, &db("a").view()).unwrap();
        let receipt = plan.receipt();
        assert_eq!(Receipt::from_bytes(&receipt.to_bytes()).unwrap(), receipt);
        let head = plan.publish().unwrap();
        let fresh = LocalGit::qualify(&s.0).unwrap();
        assert_eq!(
            fresh
                .open_plain(name, schema(), Limits::default())
                .unwrap()
                .1,
            head
        );
    }
}

#[test]
fn depth_does_not_change_open_or_save_work() {
    let _scope = hooks::scope();
    let s = Scratch::new();
    let git = LocalGit::qualify(&s.0).unwrap();
    let mut head = create(&git);
    let root = s.0.join(NAME);
    let genesis = path(&root, &head.commit.to_string());
    let inode = |p: PathBuf| fs::metadata(p).unwrap().ino();
    let mut baseline = None;
    let mut save_entries = None;
    for depth in 1..=64 {
        if depth == 2 {
            let current = path(&root, &head.commit.to_string());
            let bucket = current.parent().unwrap();
            for n in 0..64 {
                fs::write(bucket.join(format!("{n:062x}")), b"unrelated").unwrap();
                fs::create_dir(s.0.join(format!(".vault-stage-{n:032x}"))).unwrap();
                fs::write(root.join("jv-tmp").join(format!("{n:032x}")), b"old").unwrap();
            }
        }
        hooks::entries();
        if depth == 64 {
            fs::remove_file(&genesis).unwrap();
        }
        requests();
        inject(0);
        let (db, current) = open(&git).unwrap();
        assert_eq!(current, head);
        assert_eq!(hooks::entries(), 8);
        let reads = requests();
        assert_eq!(reads.len(), 4);
        assert_eq!(reads[0], head.commit);
        assert!(syncs().is_empty());
        let p = git.prepare_plain_save(&current, &db.view()).unwrap();
        let old_ref = inode(root.join("refs/heads/vault"));
        let next = p.publish().unwrap();
        let entries = hooks::entries();
        assert_eq!(entries, *save_entries.get_or_insert(entries));
        let work = requests();
        assert_eq!(&work[..4], reads);
        assert_eq!(&work[4..7], [reads[3], reads[2], reads[1]]);
        assert_eq!(work[7], next.commit);
        assert_eq!(work.len(), 8);
        let syncs = syncs();
        // The temporary commit and ref keep their inodes across rename.
        // Look up live identities after publication, even after deleting genesis.
        let objects = work[4..]
            .iter()
            .map(|id| inode(path(&root, &id.to_string())))
            .collect::<Vec<_>>();
        let new_ref = inode(root.join("refs/heads/vault"));
        let mut expected = vec![objects[3]];
        expected.extend(objects);
        expected.extend([
            inode(root.join("config")),
            inode(root.join("HEAD")),
            old_ref,
            new_ref,
            new_ref,
        ]);
        assert_eq!(file_syncs(), expected, "depth {depth}");
        assert_eq!(syncs.len(), *baseline.get_or_insert(syncs.len()));
        head = next;
    }
}

#[test]
fn reader_finishes_from_the_pinned_ref() {
    let _scope = hooks::scope();
    let s = Scratch::new();
    let git = std::rc::Rc::new(LocalGit::qualify(&s.0).unwrap());
    let first = create(&git);
    let writer = git.clone();
    let base = first.clone();
    hooks::on_pin(move || {
        writer
            .prepare_plain_save(&base, &db("b").view())
            .unwrap()
            .publish()
            .unwrap();
    });
    let (a, head) = open(&git).unwrap();
    assert_eq!(head, first);
    assert!(a.collection("items").unwrap().get("a").unwrap().is_some());
    assert_ne!(open(&git).unwrap().1, first);
}

const ROLE: &str = "JV_EXIT_POINT";
#[test]
#[ignore = "explicit supervised publisher"]
fn publisher_child() {
    let _scope = hooks::scope();
    use std::io::Read;
    let role = std::env::var(ROLE).unwrap();
    let dir = supervised_dir();
    let git = LocalGit::qualify(&dir).unwrap();
    let base = role.starts_with("save").then(|| open(&git).unwrap().1);
    let view = db(if base.is_some() { "b" } else { "a" }).view();
    let p = plan(&git, base.as_ref(), &view);
    let r = p.receipt();
    put(dir.join("pending"), &r.to_bytes());
    fs::hard_link(dir.join("pending"), dir.join("ready")).unwrap();
    let wait = || {
        let mut ack = [0];
        std::io::stdin().read_exact(&mut ack).unwrap();
        assert_eq!(ack, [1]);
    };
    wait();
    hooks::on_switch(|after| {
        let role = std::env::var(ROLE).unwrap();
        if role.ends_with("before") && !after {
            std::process::exit(41);
        }
        if role.ends_with("after") && after {
            std::process::exit(42);
        }
    });
    p.publish().unwrap();
    panic!("expected publisher exit");
}

fn interrupted(git: &LocalGit, s: &Scratch, save: bool, after: bool) -> Receipt {
    use std::{
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    let role = format!(
        "{}-{}",
        if save { "save" } else { "create" },
        if after { "after" } else { "before" }
    );
    let mut child = start_child(
        s,
        Command::new(std::env::current_exe().unwrap())
            .env_clear()
            .env(ROLE, role)
            .args([
                "--ignored",
                "--exact",
                "persistence::local_git::tests::publication::publisher_child",
            ])
            .stdout(Stdio::null()),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut retained = None;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert_eq!(status.code(), Some(if after { 42 } else { 41 }));
            return retained.unwrap();
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("publisher timeout");
        }
        if retained.is_none() && s.0.join("ready").exists() {
            let bytes = fs::read(s.0.join("ready")).unwrap();
            let receipt = Receipt::from_bytes(&bytes).unwrap();
            let before = hooks::publications();
            assert_eq!(
                git.resolve_plain(
                    NAME,
                    schema(),
                    Limits::default(),
                    &receipt,
                    Publisher::Unknown
                ),
                Ok(Resolution::Unresolved)
            );
            assert_eq!(hooks::publications(), before);
            retained = Some(receipt);
            child.stdin.take().unwrap().write_all(&[1]).unwrap();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn worker_exit_on_each_side_of_each_switch() {
    let _scope = hooks::scope();
    for save in [false, true] {
        for after in [false, true] {
            let s = Scratch::new();
            let git = LocalGit::qualify(&s.0).unwrap();
            let base = save.then(|| {
                let before = hooks::publications();
                let a = create(&git);
                assert_eq!(hooks::publications(), before + 1);
                a
            });
            let receipt = interrupted(&git, &s, save, after);
            let fresh = LocalGit::qualify(&s.0).unwrap();
            let expected = if after {
                Some(receipt.target())
            } else {
                base.clone()
            };
            if let Some(head) = expected {
                let (snapshot, actual) = open(&fresh).unwrap();
                assert_eq!(actual, head);
                let items = snapshot.collection("items").unwrap();
                assert_eq!(items.get("a").unwrap().is_some(), !save || !after);
                assert_eq!(items.get("b").unwrap().is_some(), save && after);
            } else {
                assert!(!s.0.join(NAME).exists());
            }
            if after {
                assert_eq!(
                    resolve(&git, &receipt),
                    Resolution::Confirmed(receipt.target())
                );
            } else {
                assert_eq!(resolve(&git, &receipt), Resolution::Unchanged);
                plan(&git, base.as_ref(), &db("c").view())
                    .publish()
                    .unwrap();
                if save {
                    assert!(
                        fs::read_dir(s.0.join(NAME).join("jv-tmp"))
                            .unwrap()
                            .next()
                            .is_some()
                    );
                }
            }
        }
    }
}

#[test]
fn save_after_interrupted_install_requires_parent_sync() {
    let _scope = hooks::scope();
    for fail in [false, true] {
        let s = Scratch::new();
        let git = LocalGit::qualify(&s.0).unwrap();
        let a = interrupted(&git, &s, false, true);
        assert_eq!(open(&git).unwrap().1, a.target());
        let parent = fs::metadata(&s.0).unwrap().ino();
        let p = plan(&git, Some(&a.target()), &db("b").view());
        let b = p.receipt();
        inject(if fail { 31 } else { 0 });
        let result = p.publish();
        assert_eq!(syncs().last(), Some(&parent));
        assert_eq!(
            result,
            if fail {
                Err(PublishError::Unknown)
            } else {
                Ok(b.target())
            }
        );
        inject(0);
        assert_eq!(resolve(&git, &b), Resolution::Confirmed(b.target()));
        assert_eq!(syncs().last(), Some(&parent));
        assert_eq!(resolve(&git, &a), Resolution::Unresolved);
        assert_eq!(open(&git).unwrap().1, b.target());
    }
}

#[test]
fn save_uses_submitted_limits_before_validation_or_staging() {
    let _scope = hooks::scope();
    use crate::edit::WORK;
    let s = Scratch::new();
    let git = LocalGit::qualify(&s.0).unwrap();
    let create = plan(&git, None, &db("a").view());
    let receipt = create.receipt();
    let direct = create.publish().unwrap();
    let small = Limits::default().max_rows(1);
    let (a, _) = git.open_plain(NAME, schema(), small).unwrap();
    let rows = (0..1000)
        .map(|i| ("items", json!({"id":i.to_string()})))
        .collect();
    let big = Database::memory(schema(), rows).unwrap();
    let save = plan(&git, Some(&direct), &big.view());
    let r = save.receipt();
    let b = save.publish().unwrap();
    let check = |base: &Head, view: &View, error, validations| {
        let p = plan(&git, Some(base), view);
        WORK.take();
        inject(0);
        assert_eq!(p.publish(), Err(PublishError::Rejected(error)));
        assert_eq!(WORK.take().validations, validations);
        assert!(syncs().is_empty());
    };
    for base in [direct, receipt.target()] {
        check(&base, &a.view(), LimitExceeded, 0);
        check(&base, &big.view(), Conflict, 1000);
    }
    for base in [b, r.target()] {
        check(&base, &a.view(), LimitExceeded, 0);
    }
    assert_eq!(
        git.resolve_plain(NAME, schema(), small, &r, Publisher::Stopped)
            .unwrap(),
        Resolution::Unresolved
    );
    assert_eq!(resolve(&git, &r), Resolution::Confirmed(r.target()));
    let file = s.0.join(NAME).join("refs/heads/vault");
    fs::write(file, b"invalid\n").unwrap();
    check(&r.target(), &big.view(), Damaged, 0);
}

pub(super) fn contend(git: &LocalGit) {
    let (_, head) = open(git).unwrap();
    let p = plan(git, Some(&head), &db("loser").view());
    let receipt = p.receipt();
    assert_eq!(p.publish(), Err(PublishError::Rejected(Busy)));
    assert_eq!(
        git.resolve_plain(
            NAME,
            schema(),
            Limits::default(),
            &receipt,
            Publisher::Stopped
        ),
        Err(Busy)
    );
}

#[test]
fn switch_excludes_writers_and_resolution_until_release() {
    let _scope = hooks::scope();
    use std::rc::Rc;
    let s = Rc::new(Scratch::new());
    let git = Rc::new(LocalGit::qualify(&s.0).unwrap());
    let a = create(&git);
    let winner = plan(&git, Some(&a), &db("winner").view());
    let ran = Rc::new(Cell::new(false));
    let marker = ran.clone();
    let other = git.clone();
    let scratch = s.clone();
    hooks::before(move || {
        contend(&other);
        check_child_busy(&scratch);
        marker.set(true);
    });
    let b = winner.publish().unwrap();
    assert!(ran.get());
    assert_eq!(
        plan(&git, Some(&a), &db("loser").view()).publish(),
        Err(PublishError::Rejected(Conflict))
    );
    assert_eq!(open(&git).unwrap().1, b);
}

#[test]
fn abandoned_object_and_ref_have_no_authority() {
    let _scope = hooks::scope();
    let s = Scratch::new();
    let git = LocalGit::qualify(&s.0).unwrap();
    let a = create(&git);
    let tmp = s.0.join(NAME).join("jv-tmp");
    let remnants = || {
        fs::read_dir(&tmp)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect::<std::collections::BTreeSet<_>>()
    };
    for (n, expected) in [(1, 1), (24, 2)] {
        let p = plan(&git, Some(&a), &db("b").view());
        inject(n);
        assert_eq!(p.publish(), Err(PublishError::Rejected(Io)));
        inject(0);
        assert_eq!(remnants().len(), expected);
        assert_eq!(open(&git).unwrap().1, a);
    }
    let old = remnants();
    let b = plan(&git, Some(&a), &db("b").view()).publish().unwrap();
    assert_eq!(open(&git).unwrap().1, b);
    assert!(old == remnants());
}
