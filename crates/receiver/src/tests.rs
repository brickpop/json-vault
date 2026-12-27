use super::*;
use json_vault::{Database, DbSchema, Edit, Model, Type};
use json_vault_protocol::Change;
use serde_json::json;
use std::os::unix::fs::DirBuilderExt;

const GRANT: [u8; 32] = [2; 32];
const BINDING: Binding = Binding {
    service: [1; 16],
    installation: [2; 16],
    vault: [1; 16],
};
fn genesis() -> Package {
    Package {
        manifest: include_bytes!("../../../src/client/tests/genesis.json").to_vec(),
        files: vec![
            include_bytes!("../../../src/client/tests/authors.jsonl").to_vec(),
            include_bytes!("../../../src/client/tests/genesis.jsonl").to_vec(),
        ],
    }
}
fn initial() -> Snapshot {
    let package = genesis();
    Snapshot {
        head: Head {
            revision: vec![1, 2],
            parent: None,
            successor: sha(&package.manifest),
            fingerprint: package.fingerprint(),
            proof: Proof::Opaque,
        },
        package,
    }
}

fn with_git(test: impl FnOnce(Receiver)) {
    use std::os::unix::fs::MetadataExt;
    let root = std::env::temp_dir().join(format!("jvd-{}", git::random().unwrap()));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&root)
        .unwrap();
    let pin = std::fs::File::open(&root).unwrap();
    let p = git::Parent::qualify(&root).unwrap();
    let a = genesis();
    let plan = git::BytePlan::new(
        "vault",
        git::graph::Profile::Encrypted,
        "01".repeat(16),
        None,
        git::MemoryFiles {
            manifest: a.manifest,
            blobs: a.files,
        },
    )
    .unwrap();
    let id = plan.evidence().commit.as_bytes().to_vec();
    let head = Head {
        revision: id.clone(),
        parent: None,
        successor: id.try_into().unwrap(),
        fingerprint: genesis().fingerprint(),
        proof: Proof::Git {
            attempt: framing::decode(&plan.evidence().attempt).unwrap(),
        },
    };
    assert!(plan.publish(&p, |_| Ok::<_, git::GitError>(())).is_ok());
    test(Receiver::git(BINDING, GRANT, &root, "vault", head).unwrap());
    drop(p);
    let held = pin.metadata().unwrap();
    let named = std::fs::symlink_metadata(&root).unwrap();
    assert_eq!((held.dev(), held.ino()), (named.dev(), named.ino()));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn busy_keeps_edits_local() {
    with_git(|git| {
        for rx in [git, Receiver::opaque(BINDING, GRANT, initial()).unwrap()] {
            let before = rx.read(&GRANT, &BINDING).unwrap();
            let schema = DbSchema::new(1)
                .add_model(Model::closed("items").primary_key("id", Type::Text))
                .build()
                .unwrap();
            let db = Database::memory(schema, vec![]).unwrap();
            let held = rx.state.lock().unwrap();
            assert_eq!(rx.read(&GRANT, &BINDING), Err(Error::Busy));
            assert_eq!(rx.read(&[0; 32], &BINDING), Err(Error::Denied));
            assert_eq!(rx.save(&GRANT, &replacement()), Err(Error::Busy));
            let row = json!({"id":"local"});
            db.apply(db.view().revision(), vec![Edit::put("items", row.clone())])
                .unwrap();
            assert_eq!(
                db.collection("items").unwrap().get("local").unwrap(),
                Some(row)
            );
            drop(held);
            assert_eq!(rx.read(&GRANT, &BINDING).unwrap(), before);
        }
    });
}

// These synthetic edits exercise only public framing. The external caller
// independently seals and verifies the actual content.
fn replacement() -> Save {
    let a = initial();
    let mut manifest =
        framing::manifest(include_bytes!("../../../src/client/tests/child.json")).unwrap();
    manifest.parents = vec![format!("{:x}", Sha256::digest(&a.package.manifest))];
    let mut bytes = serde_json::to_vec(&manifest).unwrap();
    bytes.push(b'\n');
    let rows = include_bytes!("../../../src/client/tests/child.jsonl");
    let mut target = genesis();
    target.files[1] = rows.to_vec();
    target.manifest = bytes.clone();
    Save {
        binding: BINDING,
        expected: a.head.revision,
        attempt: [8; 16],
        parent: a.head.successor,
        manifest: bytes,
        changes: vec![Change {
            collection: 1,
            id: "b1".into(),
            line: Some(
                rows.split_inclusive(|b| *b == b'\n')
                    .next()
                    .unwrap()
                    .to_vec(),
            ),
        }],
        fingerprint: target.fingerprint(),
    }
}
#[test]
fn fences_delayed_save() {
    let rx = Receiver::opaque(BINDING, GRANT, initial()).unwrap();
    let s = replacement();
    let e = s.evidence().unwrap();
    assert_eq!(rx.resolve(&[0; 32], &e), Err(Error::Denied));
    assert_eq!(rx.resolve(&GRANT, &e), Ok(Outcome::Refused(Error::Closed)));
    assert_eq!(rx.save(&GRANT, &s), Ok(Outcome::Refused(Error::Closed)));
    assert_eq!(rx.read(&GRANT, &BINDING).unwrap(), initial());
}
#[test]
fn wrong_candidate_never_switches() {
    for i in 0..4 {
        let mut s = replacement();
        match i {
            0 => s.parent[0] ^= 1,
            1 => s.fingerprint[0] ^= 1,
            2 => s.changes[0].collection = 2,
            _ => s.changes[0].id = "b2".into(),
        }
        reject(s);
    }
}
fn reject(s: Save) {
    let rx = Receiver::opaque(BINDING, GRANT, initial()).unwrap();
    let refusal = Ok(Outcome::Refused(Error::Invalid));
    assert_eq!(rx.save(&GRANT, &s), refusal);
    assert_eq!(rx.resolve(&GRANT, &s.evidence().unwrap()), refusal);
    assert_eq!(rx.read(&GRANT, &BINDING).unwrap(), initial());
}
#[test]
fn fences_survive_quota() {
    let rx = Receiver::opaque(BINDING, GRANT, initial()).unwrap();
    let s = replacement();
    let e = s.evidence().unwrap();
    let accepted = rx.save(&GRANT, &s).unwrap();
    assert!(matches!(accepted, Outcome::Accepted(_)));
    let mut stale = s.clone();
    stale.attempt = [9; 16];
    let refused = stale.evidence().unwrap();
    let _lost = rx.save(&GRANT, &stale).unwrap();
    for i in 2u128..1024 {
        let mut entry = e.clone();
        entry.attempt = i.to_be_bytes();
        assert_eq!(
            rx.resolve(&GRANT, &entry),
            Ok(Outcome::Refused(Error::Closed))
        );
    }
    let current = rx.read(&GRANT, &BINDING).unwrap();
    assert_eq!(rx.resolve(&GRANT, &e).unwrap(), accepted);
    assert_eq!(rx.save(&GRANT, &s).unwrap(), accepted);
    assert_eq!(
        rx.resolve(&GRANT, &refused),
        Ok(Outcome::Refused(Error::Conflict))
    );
    assert_eq!(
        rx.save(&GRANT, &stale),
        Ok(Outcome::Refused(Error::Conflict))
    );
    stale.attempt = [10; 16];
    assert_eq!(rx.save(&GRANT, &stale), Err(Error::Limit));
    assert_eq!(
        rx.resolve(&GRANT, &stale.evidence().unwrap()),
        Err(Error::Limit)
    );
    assert_eq!(rx.read(&GRANT, &BINDING).unwrap(), current);
}

fn encode<T: serde::Serialize>(value: &T) -> Vec<u8> {
    let mut bytes = serde_json::to_vec(value).unwrap();
    bytes.push(b'\n');
    bytes
}
fn target(s: &mut Save, mut manifest: framing::Manifest) {
    let mut files = genesis().files;
    let tail = files[1].split_inclusive(|b| *b == b'\n').nth(1).unwrap();
    files[1] = [s.changes[0].line.as_deref().unwrap(), tail].concat();
    manifest.files[1].1 = format!("{:x}", Sha256::digest(&files[1]));
    s.manifest = encode(&manifest);
    s.fingerprint = Package {
        manifest: s.manifest.clone(),
        files,
    }
    .fingerprint();
}
#[test]
fn canonical_before_publish() {
    for case in [
        "manifest space",
        "manifest LF",
        "line space",
        "line LF",
        "slot",
        "order",
    ] {
        let mut s = replacement();
        let mut m = framing::manifest(&s.manifest).unwrap();
        let line = s.changes[0].line.as_mut().unwrap();
        match case {
            "manifest space" | "manifest LF" => {
                if case == "manifest space" {
                    s.manifest.insert(1, b' ')
                } else {
                    s.manifest.pop();
                }
                let mut package = genesis();
                package.manifest = s.manifest.clone();
                package.files[1] = include_bytes!("../../../src/client/tests/child.jsonl").to_vec();
                s.fingerprint = package.fingerprint();
                reject(s);
                continue;
            }
            "line space" => line.insert(1, b' '),
            "line LF" => {
                line.pop();
            }
            "slot" => {
                let mut envelope = framing::envelope(line, &m.slots[0].0).unwrap();
                envelope.2 = "ab".repeat(16);
                *line = encode(&envelope);
            }
            "order" => {
                m.files.swap(0, 1);
                m.files[0].1 = m.files[1].1.clone();
            }
            _ => unreachable!(),
        }
        target(&mut s, m);
        reject(s);
    }
}
#[cfg(feature = "private-controls")]
#[test]
fn interrupt_last_slot() {
    use git::hooks::{self, Step};
    for switched in [false, true] {
        with_git(|rx| {
            let before = rx.read(&GRANT, &BINDING).unwrap();
            let head = &before.head;
            let mut s = replacement();
            s.expected = head.revision.clone();
            s.parent = head.successor;
            let mut m = framing::manifest(&s.manifest).unwrap();
            m.parents =
                vec![json_vault_git_engine::ObjectId::from_bytes_or_panic(&s.parent).to_string()];
            target(&mut s, m);
            let e = s.evidence().unwrap();
            let mut x = s.clone();
            x.attempt = [7; 16];
            let closed = Ok(Outcome::Refused(Error::Closed));
            let prior = x.evidence().unwrap();
            assert_eq!(rx.resolve(&GRANT, &prior), closed);
            for i in 2u128..1024 {
                let mut entry = e.clone();
                entry.attempt = i.to_be_bytes();
                assert_eq!(
                    rx.resolve(&GRANT, &entry),
                    Ok(Outcome::Refused(Error::Closed))
                );
            }
            let _scope = hooks::scope();
            hooks::checkpoints(move |step| {
                !matches!(
                    (step, switched),
                    (Step::Before, false) | (Step::After, true)
                )
            });
            assert_eq!(hooks::publications(), 0);
            assert_eq!(rx.save(&GRANT, &s), Err(Error::Unknown));
            assert_eq!(hooks::publications(), 1);
            assert_eq!(rx.read(&GRANT, &BINDING), Err(Error::Unknown));
            let mut wrong = e.clone();
            wrong.digest[0] ^= 1;
            assert_eq!(rx.resolve(&GRANT, &wrong), Err(Error::Mismatch));
            hooks::inject(1);
            assert_eq!(rx.resolve(&GRANT, &e), Err(Error::Unknown));
            assert_eq!(hooks::syncs().len(), 1);
            if !switched {
                let state = rx.state.lock().unwrap();
                let guard = state.backend.lock().unwrap();
                assert_eq!(state.current(&BINDING, guard.as_ref()).unwrap(), before);
            }
            hooks::inject(1);
            hooks::requests();
            assert_eq!(rx.save(&GRANT, &x), closed);
            assert_eq!(rx.resolve(&GRANT, &prior), closed);
            x.fingerprint[0] ^= 1;
            assert_eq!(rx.save(&GRANT, &x), Err(Error::Mismatch));
            assert_eq!(
                rx.resolve(&GRANT, &x.evidence().unwrap()),
                Err(Error::Mismatch)
            );
            assert!(hooks::requests().is_empty());
            assert!(hooks::syncs().is_empty());
            assert_eq!(rx.read(&GRANT, &BINDING), Err(Error::Unknown));
            hooks::inject(0);
            let lost = rx.resolve(&GRANT, &e).unwrap();
            if switched {
                assert!(matches!(lost, Outcome::Accepted(_)));
            } else {
                assert_eq!(Ok(lost), closed);
            }
            assert_eq!(hooks::publications(), 1);
            let result = rx.resolve(&GRANT, &e);
            assert_eq!(rx.save(&GRANT, &s), result);
            assert_eq!(hooks::publications(), 1);
            let actual = rx.read(&GRANT, &BINDING).unwrap();
            if switched {
                assert_eq!(actual.head.fingerprint, s.fingerprint);
                assert_eq!(result, Ok(Outcome::Accepted(actual.head)));
            } else {
                assert_eq!(actual, before);
                assert_eq!(result, closed);
            }
        });
    }
}

#[test]
fn unchanged_rows_count_toward_limit() {
    let mut s = replacement();
    let mut base = genesis();
    let mut old = framing::manifest(&base.manifest).unwrap();
    let mut new = framing::manifest(&s.manifest).unwrap();
    let mut row = framing::envelope(&base.files[0], &old.slots[0].0).unwrap();
    let mut authors = Vec::new();
    for i in 0..99_998 {
        row.0 = format!("{i:05}");
        authors.extend(encode(&row));
    }
    old.files[0].1 = format!("{:x}", Sha256::digest(&authors));
    new.files[0] = old.files[0].clone();
    base.files[0] = authors;
    base.manifest = encode(&old);
    s.parent = sha(&base.manifest);
    new.parents = vec![format!("{:x}", Sha256::digest(&base.manifest))];
    let mut books = include_bytes!("../../../src/client/tests/child.jsonl").to_vec();
    row.0 = "b3".into();
    let line = encode(&row);
    books.extend(&line);
    new.files[1].1 = format!("{:x}", Sha256::digest(&books));
    s.manifest = encode(&new);
    s.changes.push(Change {
        collection: 1,
        id: row.0,
        line: Some(line),
    });
    s.fingerprint = Package {
        manifest: s.manifest.clone(),
        files: vec![base.files[0].clone(), books],
    }
    .fingerprint();
    assert_eq!(package::apply(&base, &s), Err(Error::Limit));
}

// Keep every envelope canonical while varying the total by one byte.
// Unpadded base64 accepts lengths 2 and 3 modulo 4.
fn sized_line(id: &str, size: usize) -> Vec<u8> {
    let mut row = (id, 1, "02".repeat(16), "0a".repeat(24), String::new());
    row.4 = "A".repeat(size - encode(&row).len());
    assert_ne!(row.4.len() % 4, 1);
    let bytes = encode(&row);
    assert_eq!(bytes.len(), size);
    bytes
}

#[test]
fn unchanged_bytes_count_toward_limit() {
    const MIB: usize = 1 << 20;
    let mut a = initial();
    let mut m = framing::manifest(&a.package.manifest).unwrap();
    let mut authors = Vec::with_capacity(64 * MIB);
    for i in 0..63 {
        authors.extend(sized_line(&format!("a{i:03}"), MIB));
    }
    let overhead = encode(&("b1", 1, "02".repeat(16), "0a".repeat(24), "")).len();
    let changed = MIB / 2 + overhead + 2;
    authors.extend(sized_line("last", MIB - changed));
    a.package.files = vec![authors, sized_line("b1", 256)];
    for ((_, hash), file) in m.files.iter_mut().zip(&a.package.files) {
        *hash = format!("{:x}", Sha256::digest(file));
    }
    a.package.manifest = encode(&m);
    a.head.successor = sha(&a.package.manifest);
    a.head.fingerprint = a.package.fingerprint();
    let prior = a.head.clone();
    m.parents = vec![format!("{:x}", Sha256::digest(&a.package.manifest))];
    let rx = Receiver::opaque(BINDING, GRANT, a).unwrap();
    let mut s = replacement();
    s.parent = prior.successor;
    for extra in [1, 0] {
        let line = sized_line("b1", changed + extra);
        framing::envelope(&line, &m.slots[0].0).unwrap();
        m.files[1].1 = format!("{:x}", Sha256::digest(&line));
        s.manifest = encode(&m);
        let mut candidate = rx.read(&GRANT, &BINDING).unwrap().package;
        candidate.files[1] = line.clone();
        candidate.manifest = s.manifest.clone();
        assert_eq!(
            candidate.files.iter().map(Vec::len).sum::<usize>(),
            64 * MIB + extra
        );
        s.fingerprint = candidate.fingerprint();
        drop(candidate);
        s.changes[0].line = Some(line);
        s.attempt[0] = extra as u8;
        let result = rx.save(&GRANT, &s);
        let actual = rx.read(&GRANT, &BINDING).unwrap();
        if extra == 1 {
            assert_eq!(result, Err(Error::Limit));
            assert_eq!(actual.head, prior);
        } else {
            assert_eq!(result, Ok(Outcome::Accepted(actual.head)));
            assert_eq!(actual.package.fingerprint(), s.fingerprint);
        }
    }
}
