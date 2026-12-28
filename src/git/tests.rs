use super::*;
use std::io::Write;
use std::process::{Command, Stdio};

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
        vec![blob(".git")],
        vec![blob(".GiT")],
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
            parse_tree(&repo, &bytes, oid.kind()),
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
    let first = publish(&repo, None, &files, &Author::default()).unwrap();
    let tree = snapshot(&repo, first).unwrap();
    assert_eq!(tree.file(&repo, "header", 1).unwrap(), [1]);
    assert_eq!(tree.files(&repo, "header", &[], 2), Err(Damaged));
    let names = ["payload".to_string()];
    assert_eq!(tree.files(&repo, "header", &names, 1), Err(Limits));
    assert_eq!(
        tree.files(&repo, "header", &names, 2).unwrap()["payload"],
        [2, 3]
    );
    let missing = Files::from([("missing".into(), Content::Unchanged)]);
    assert_eq!(
        publish(&repo, Some(&tree), &missing, &Author::default()),
        Err(Damaged)
    );
    let changes = Files::from([
        ("header".into(), Content::Bytes(vec![4])),
        ("payload".into(), Content::Unchanged),
    ]);
    let second = publish(&repo, Some(&tree), &changes, &Author::default()).unwrap();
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
        if i == 2048 {
            assert_eq!(parse_tree(&repo, &bytes, id.kind()).unwrap().len(), 2049);
        }
    }
    assert!(bytes.len() < TREE);
    assert!(matches!(parse_tree(&repo, &bytes, id.kind()), Err(Limits)));
    for len in [70, 71] {
        let mut bytes = format!("100644 {}\0", "a".repeat(len)).into_bytes();
        bytes.extend_from_slice(id.as_bytes());
        let result = parse_tree(&repo, &bytes, id.kind());
        if len == 70 {
            assert!(result.is_ok());
        } else {
            assert!(matches!(result, Err(Limits)));
        }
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
