use super::*;
use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn corrupt_tree_and_commit_reach_snapshot_parser() {
    use crate::corrupt_mutate::{Rng, guarded, mutations, rounds, seed, size};
    use gix::objs::Write;

    let dir = tempfile::tempdir().unwrap();
    let repo = init(dir.path(), ObjectFormat::Sha256, TREE).unwrap();
    let files = Files::from([("header".into(), Content::Bytes(vec![1]))]);
    let original = publish(&repo, None, &files).unwrap();
    let commit_bytes = read(&repo, original.0, Kind::Commit, META).unwrap();
    let tree_id = CommitRef::from_bytes(&commit_bytes, original.0.kind())
        .unwrap()
        .tree();
    let tree_bytes = read(&repo, tree_id, Kind::Tree, TREE).unwrap();
    let (rounds, long) = rounds();
    for round in 0..rounds {
        for (name, kind, bytes) in [
            ("tree", Kind::Tree, &tree_bytes),
            ("commit", Kind::Commit, &commit_bytes),
        ] {
            let mut rng = Rng::new(seed(round, name));
            for (damage, changed) in mutations(bytes, &mut rng, size(long, false)) {
                let Some(changed) = changed else { continue };
                let id = repo.write_buf(kind, &changed).unwrap();
                let head = if kind == Kind::Tree {
                    let signature = gix::actor::Signature {
                        name: "Test".into(),
                        email: "test@localhost".into(),
                        time: gix::date::Time::now_utc(),
                    };
                    CommitId(
                        repo.write_object(gix::objs::Commit {
                            tree: id,
                            parents: Default::default(),
                            author: signature.clone(),
                            committer: signature,
                            encoding: None,
                            extra_headers: vec![],
                            message: "Test".into(),
                        })
                        .unwrap()
                        .detach(),
                    )
                } else {
                    CommitId(id)
                };
                let path = dir.path().to_owned();
                let case = format!("{name}: {damage}, round {round}");
                guarded(&case, move || {
                    let repo = options(TREE).open(path).unwrap();
                    let _ = snapshot(&repo, head);
                });
            }
        }
    }
}

#[test]
fn loose_and_packed_boundaries() {
    for packed in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path();
        let repo = init(path, ObjectFormat::Sha256, 1024).unwrap();
        let id = repo.write_blob(b"abcde").unwrap().detach();
        let file = loose(&repo, id);
        drop(repo);
        let pack = if packed {
            let mut child = Command::new("git")
                .current_dir(path)
                .args(["pack-objects", "objects/pack/pack"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            writeln!(child.stdin.take().unwrap(), "{id}").unwrap();
            let output = child.wait_with_output().unwrap();
            assert!(output.status.success());
            let name = String::from_utf8(output.stdout).unwrap();
            fs::remove_file(&file).unwrap();
            Some(path.join(format!("objects/pack/pack-{}.pack", name.trim())))
        } else {
            None
        };
        let repo = options(1024).open(path).unwrap();
        assert_eq!(read(&repo, id, Kind::Blob, 5).unwrap(), b"abcde");
        assert_eq!(read(&repo, id, Kind::Blob, 4), Err(Limits));
        drop(repo);
        if let Some(pack) = pack {
            // One blob, single-byte size header after the pack header. Keep the data intact.
            let mut data = fs::read(&pack).unwrap();
            assert_eq!(data[12], 0x35);
            data[12] = 0x34;
            fs::remove_file(&pack).unwrap();
            fs::write(pack, data).unwrap();
        } else {
            // zlib-compressed "blob 4\0abcde" from Python zlib.compress.
            fs::remove_file(&file).unwrap();
            fs::write(
                file,
                [
                    120, 156, 75, 202, 201, 79, 82, 48, 97, 72, 76, 74, 78, 73, 5, 0, 25, 63, 3,
                    227,
                ],
            )
            .unwrap();
        }
        let repo = options(1024).open(path).unwrap();
        assert_eq!(repo.find_header(id).unwrap().size(), 4);
        assert_eq!(read(&repo, id, Kind::Blob, 4), Err(Damaged));
    }
}
#[test]
fn flat_files_only() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init(dir.path(), ObjectFormat::Sha256, 1024).unwrap();
    let oid = repo.write_blob(b"opaque").unwrap().detach();
    let entry = |name: &str, mode: EntryKind| Entry {
        filename: name.into(),
        mode: mode.into(),
        oid,
    };
    let blob = |name| entry(name, EntryKind::Blob);
    for entries in [
        vec![blob("../x")],
        vec![entry("link", EntryKind::Link)],
        vec![entry("file", EntryKind::BlobExecutable)],
        vec![entry("folder", EntryKind::Tree)],
        vec![entry("module", EntryKind::Commit)],
        vec![blob("b"), blob("a")],
        vec![blob("a"), blob("a")],
    ] {
        let mut bytes = Vec::new();
        for e in entries {
            bytes.extend_from_slice(e.mode.as_bytes(&mut [0; 6]));
            bytes.push(b' ');
            bytes.extend_from_slice(&e.filename);
            bytes.push(0);
            bytes.extend_from_slice(oid.as_bytes());
        }
        assert!(matches!(
            parse_tree(&bytes, oid.kind(), false),
            Err(Damaged)
        ));
    }
}

#[test]
fn named_files_and_budget() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init(dir.path(), ObjectFormat::Sha256, 1024).unwrap();
    let files = Files::from([
        ("header".into(), Content::Bytes(vec![1])),
        ("payload".into(), Content::Bytes(vec![2, 3])),
    ]);
    let first = publish(&repo, None, &files).unwrap();
    let tree = snapshot(&repo, first).unwrap();
    assert_eq!(tree.file(&repo, "header", 1).unwrap(), [1]);
    assert_eq!(tree.files(&repo, "header", 1), Err(Limits));
    assert_eq!(tree.files(&repo, "header", 2).unwrap()["payload"], [2, 3]);
    let missing = Files::from([("missing".into(), Content::Unchanged)]);
    assert_eq!(publish(&repo, Some(&tree), &missing), Err(Damaged));
    let changes = Files::from([
        ("header".into(), Content::Bytes(vec![4])),
        ("payload".into(), Content::Unchanged),
    ]);
    let second = publish(&repo, Some(&tree), &changes).unwrap();
    let next = snapshot(&repo, second).unwrap();
    assert_eq!(next.parent, Some(first));
    assert_eq!(next.file(&repo, "payload", 2).unwrap(), [2, 3]);
}

#[test]
fn tree_bounds_before_blob_reads() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init(dir.path(), ObjectFormat::Sha256, 1024).unwrap();
    let id = repo.write_blob(b"unused").unwrap().detach();
    let mut bytes = Vec::new();
    READS.with_borrow_mut(Vec::clear);
    for i in 0..8000 {
        write!(bytes, "100644 {i:04}\0").unwrap();
        bytes.extend_from_slice(id.as_bytes());
        if i == 2049 {
            assert!(matches!(parse_tree(&bytes, id.kind(), true), Err(Limits)));
        }
        if i == 2048 {
            assert_eq!(parse_tree(&bytes, id.kind(), true).unwrap().len(), 2049);
        }
    }
    assert!(bytes.len() < TREE);
    assert!(matches!(parse_tree(&bytes, id.kind(), true), Err(Limits)));
    for len in [70, 71] {
        let mut bytes = format!("100644 {}\0", "a".repeat(len)).into_bytes();
        bytes.extend_from_slice(id.as_bytes());
        assert!(parse_tree(&bytes, id.kind(), true).is_ok());
    }
    assert!(READS.take().is_empty());
}

#[test]
fn tree_byte_limit_precedes_entry_checks() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init(dir.path(), ObjectFormat::Sha256, 1024 * 1024).unwrap();
    let oid = repo.write_blob(b"unused").unwrap().detach();
    // 8192 entries of 64 bytes. An executable first entry distinguishes
    // parsing the tree from refusing it at the object header.
    let mut tree = Tree {
        entries: (0..8192)
            .map(|i| Entry {
                filename: format!("{i:024}").into(),
                mode: EntryKind::Blob.into(),
                oid,
            })
            .collect(),
    };
    tree.entries[0].mode = EntryKind::BlobExecutable.into();
    for extra in [0, 1] {
        let id = repo.write_object(&tree).unwrap().detach();
        assert_eq!(repo.find_header(id).unwrap().size(), 512 * 1024 + extra);
        let sig = gix::actor::Signature {
            name: "Test".into(),
            email: "test@localhost".into(),
            time: gix::date::Time::now_utc(),
        };
        let head = repo
            .write_object(gix::objs::Commit {
                tree: id,
                parents: Default::default(),
                author: sig.clone(),
                committer: sig,
                encoding: None,
                extra_headers: vec![],
                message: "Test".into(),
            })
            .unwrap()
            .detach();
        READS.with_borrow_mut(Vec::clear);
        assert_eq!(
            snapshot(&repo, CommitId(head)).err(),
            Some(if extra == 0 { Damaged } else { Limits })
        );
        assert_eq!(READS.take(), [head, id]);
        tree.entries.last_mut().unwrap().filename.push(b'x');
    }
}

#[test]
fn folder_limits_before_parts() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init(dir.path(), ObjectFormat::Sha256, TREE).unwrap();
    let part = repo.write_blob(b"unused").unwrap().detach();
    let mut folder = Tree {
        entries: (0..256)
            .map(|i| Entry {
                filename: format!("{i:02x}.jsonl").into(),
                mode: EntryKind::Blob.into(),
                oid: part,
            })
            .collect(),
    };
    for extra in [0, 1] {
        let id = repo.write_object(&folder).unwrap().detach();
        assert_eq!(repo.find_header(id).unwrap().size(), 12288 + extra);
        for (count, limit) in [(2048, 1_000), (1, 255), (1, 256)] {
            let mut tree = SnapshotTree {
                head: CommitId(id),
                parent: None,
                entries: (0..count).map(|n| (format!("folder{n}/"), id)).collect(),
            };
            READS.take();
            let result = tree.list(&repo, limit, |_| true);
            assert_eq!(
                result,
                if extra == 0 && limit == 256 {
                    Ok(())
                } else {
                    Err(Limits)
                }
            );
            let reads = READS.take();
            assert_eq!(
                reads,
                vec![
                    id;
                    if extra == 1 {
                        1
                    } else {
                        count.min(limit / 256 + 1)
                    }
                ]
            );
        }
        folder.entries.last_mut().unwrap().filename.push(b'x');
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn root_protection_never_follows_a_link() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("vault");
    let moved = tmp.path().join("moved");
    let other = tmp.path().join("other");
    for dir in [&path, &other] {
        fs::create_dir(dir).unwrap();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let root = Root::owned(&path).unwrap();
    fs::rename(&path, &moved).unwrap();
    symlink(&other, &path).unwrap();
    assert!(Root::owned(&path).is_err());
    root.protect().unwrap();
    let mode = |p: &std::path::Path| p.metadata().unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode(&moved), 0o700);
    assert_eq!(mode(&other), 0o755);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn exclusive_rename_preserves_empty_destination() {
    let dir = tempfile::tempdir().unwrap();
    let from = dir.path().join("stage");
    let to = dir.path().join("vault");
    fs::create_dir(&from).unwrap();
    fs::create_dir(&to).unwrap();
    fs::write(from.join("data"), b"staged").unwrap();
    assert_eq!(rename_exclusive(&from, &to), Err(rustix::io::Errno::EXIST));
    assert_eq!(fs::read(from.join("data")).unwrap(), b"staged");
    assert_eq!(to.read_dir().unwrap().count(), 0);
}

#[test]
fn fallback_rechecks_destination() {
    let dir = tempfile::tempdir().unwrap();
    let from = dir.path().join("stage");
    let to = dir.path().join("vault");
    fs::create_dir(&from).unwrap();
    fs::create_dir(&to).unwrap();
    assert_eq!(install_checked(&from, &to), Err(Exists));
    assert!(from.is_dir() && to.is_dir());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
thread_local! {
    static FLUSHES: std::cell::RefCell<Vec<(std::path::PathBuf,bool)>> = const { std::cell::RefCell::new(Vec::new()) };
}
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn record(path: &Path, full: bool) {
    FLUSHES.with_borrow_mut(|calls| calls.push((path.to_owned(), full)));
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn flush_each_object_then_each_folder_once() {
    let dir = tempfile::tempdir().unwrap();
    let repo = init(dir.path(), ObjectFormat::Sha256, 64 * 1024).unwrap();
    // More distinct blobs than fan-out folders, plus one duplicate.
    let files = (0..258)
        .map(|i| {
            (
                format!("f{i:03}"),
                Content::Bytes((i % 257).to_string().into_bytes()),
            )
        })
        .collect();
    FLUSHES.take();
    publish(&repo, None, &files).unwrap();
    let calls = FLUSHES.take();
    let root = repo.git_dir().join("objects");
    let mut blobs = Vec::new();
    let mut folders = Vec::new();
    for entry in root.read_dir().unwrap() {
        let path = entry.unwrap().path();
        if path.file_name().unwrap().len() == 2 {
            blobs.extend(path.read_dir().unwrap().map(|file| file.unwrap().path()));
            folders.push(path);
        }
    }
    assert_eq!(blobs.len(), 257 + 2); // root tree and commit
    blobs.sort();
    folders.sort();
    let mut expected: Vec<_> = blobs
        .into_iter()
        .chain(folders)
        .map(|p| (p, false))
        .collect();
    expected.push((root, true));
    assert_eq!(calls, expected);
}

#[test]
fn save_lock_releases_while_a_child_holds_a_duplicate() {
    let dir = tempfile::tempdir().unwrap();
    init(dir.path(), ObjectFormat::Sha256, TREE).unwrap();
    let guard = lock(dir.path()).unwrap();
    // Like a child between fork and exec, this shares the open file description.
    let inherited = guard.0.try_clone().unwrap();
    assert!(matches!(lock(dir.path()), Err(Busy)));
    drop(guard);
    let next = lock(dir.path()).unwrap();
    drop(inherited);
    assert!(matches!(lock(dir.path()), Err(Busy)));
    drop(next);
}
