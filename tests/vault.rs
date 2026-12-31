#![cfg(not(target_arch = "wasm32"))]
use lsondb::{DbSchema, Edit, Model, ObjectFormat, Options, Type, Vault, VaultError};
use serde_json::json;
use std::{path::Path, process::Command};
fn schema() -> DbSchema {
    DbSchema::new(1)
        .add_model(
            Model::closed("books")
                .primary_key("id", Type::Text)
                .required("v", Type::Text)
                .index("v"),
        )
        .add_model(Model::closed("empty").primary_key("id", Type::Text))
        .build()
        .unwrap()
}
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
fn put(v: &Vault, s: &str) {
    v.db()
        .apply(
            v.db().view().revision(),
            vec![Edit::put("books", json!({"id":"1","v":s}))],
        )
        .unwrap();
}
fn get(v: &Vault) -> String {
    v.db()
        .view()
        .collection("books")
        .unwrap()
        .get("1")
        .unwrap()
        .unwrap()["v"]
        .as_str()
        .unwrap()
        .into()
}

#[test]
fn round_trip() {
    for format in [ObjectFormat::Sha256, ObjectFormat::Sha1] {
        for encrypted in [true, false] {
            let opt = || {
                if encrypted {
                    Options::password("test".into())
                } else {
                    Options::plain()
                }
            };
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("vault");
            let v = Vault::create(&path, schema(), opt(), format).unwrap();
            let old = v.head();
            assert_eq!(v.save(), Ok(old));
            let other = Vault::open(&path, schema(), opt()).unwrap();
            assert!(!v.has_changes());
            put(&v, "A");
            assert!(v.has_changes());
            put(&other, "A");
            let id = v.save().unwrap();
            assert_ne!(old, id);
            assert_eq!(other.save(), Err(VaultError::Conflict));
            assert_eq!(other.head(), old);
            assert_eq!(v.head(), id);
            assert!(v.changes().is_empty());
            assert!(!v.has_changes());
            assert!(other.has_changes());
            put(&v, "B");
            put(&v, "A");
            assert!(!v.has_changes());
            put(&v, "B");
            v.discard().unwrap();
            assert!(!v.has_changes());
            assert_eq!(get(&v), "A");
            assert!(git(&path, &["ls-tree", "main", "empty"]).is_empty());
            git(&path, &["fsck", "--strict", "--full"]);
            git(&path, &["gc"]);
            let fresh = Vault::open(&path, schema(), opt()).unwrap();
            assert_eq!(get(&fresh), "A");
            fresh
                .db()
                .apply(
                    fresh.db().view().revision(),
                    vec![Edit::delete("books", "1")],
                )
                .unwrap();
            fresh.save().unwrap();
            assert!(git(&path, &["ls-tree", "main", "books"]).is_empty());
            let empty = Vault::open(&path, schema(), opt()).unwrap();
            assert!(
                empty
                    .db()
                    .view()
                    .collection("books")
                    .unwrap()
                    .get("1")
                    .unwrap()
                    .is_none()
            );
            git(&path, &["fsck", "--full", "--strict"]);
        }
    }
}

#[test]
fn conflict_reapply_and_missing_delete() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("v");
    let v = Vault::create(&p, schema(), Options::plain(), ObjectFormat::Sha256).unwrap();
    let count = 50_001;
    let edits = |prefix: &'static str| {
        (0..count).map(move |i| Edit::put("books", json!({"id":format!("{prefix}{i}"),"v":"x"})))
    };
    let apply = |v: &Vault, edits| {
        v.db()
            .apply(v.db().view().revision(), edits)
            .unwrap()
            .changed
    };
    apply(&v, edits("a").collect());
    v.save().unwrap();
    let other = Vault::open(&p, schema(), Options::plain()).unwrap();
    apply(&other, vec![Edit::delete("books", "a0")]);
    other.save().unwrap();
    let deletes = (0..count).map(|i| Edit::delete("books", &format!("a{i}")));
    apply(&v, deletes.chain(edits("b")).collect());
    assert_eq!(v.save(), Err(VaultError::Conflict));
    let fresh = Vault::open(&p, schema(), Options::plain()).unwrap();
    let changes = v.changes();
    assert_eq!(changes.len(), 2 * count);
    assert_eq!(apply(&fresh, changes), 2 * count - 1);
    fresh.save().unwrap();
    let db = Vault::open(&p, schema(), Options::plain()).unwrap();
    let books = db.db().view().collection("books").unwrap();
    for i in 0..count {
        assert!(books.get(&format!("a{i}")).unwrap().is_none());
        assert!(books.get(&format!("b{i}")).unwrap().is_some());
    }
}

#[test]
fn history_and_fast_forward() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("v");
    let mut v = Vault::create(&p, schema(), Options::plain(), ObjectFormat::Sha256).unwrap();
    let mut history = vec![];
    for i in 0..5 {
        if i == 2 {
            drop(v);
            git(&p, &["gc"]);
            v = Vault::open(&p, schema(), Options::plain()).unwrap();
        }
        put(&v, &format!("v{i}"));
        history.push(v.save().unwrap());
    }
    drop(v);
    git(tmp.path(), &["clone", "--bare", "v", "copy"]);
    let copy = tmp.path().join("copy");
    let v = Vault::open(&copy, schema(), Options::plain()).unwrap();
    put(&v, "v5");
    history.push(v.save().unwrap());
    drop(v);
    git(&p, &["fetch", "../copy", "main:main"]);
    assert_eq!(
        get(&Vault::open(&p, schema(), Options::plain()).unwrap()),
        "v5"
    );
    for (i, id) in history.iter().enumerate() {
        let id = id.to_string();
        assert_eq!(
            git(&p, &["show", &format!("{id}:books/6b.jsonl")]),
            format!("{{\"id\":\"1\",\"v\":\"v{i}\"}}\n").as_bytes()
        );
        git(&copy, &["update-ref", "refs/heads/main", &id]);
        assert_eq!(
            get(&Vault::open(&copy, schema(), Options::plain()).unwrap()),
            format!("v{i}")
        );
    }
}

#[test]
fn wrong_access_and_password() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("v");
    let v = Vault::create(
        &p,
        schema(),
        Options::password("correct".into()),
        ObjectFormat::Sha256,
    )
    .unwrap();
    assert!(matches!(
        Vault::open(&p, schema(), Options::plain()),
        Err(VaultError::AccessMismatch)
    ));
    assert!(matches!(
        Vault::open(&p, schema(), Options::password("incorrect".into())),
        Err(VaultError::Password)
    ));
    assert_eq!(v.head(), v.save().unwrap());
    let q = tmp.path().join("plain");
    Vault::create(&q, schema(), Options::plain(), ObjectFormat::Sha256).unwrap();
    assert!(matches!(
        Vault::open(&q, schema(), Options::password("x".into())),
        Err(VaultError::AccessMismatch)
    ));
}

#[test]
fn maximum_collections() {
    let schema = || {
        let mut b = DbSchema::new(1);
        for i in 0..2048 {
            b = b.add_model(
                Model::closed(&format!("c{i:04}{}", "x".repeat(59)))
                    .primary_key(&"\u{1}".repeat(256), Type::Text),
            );
        }
        b.build().unwrap()
    };
    for encrypted in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("v");
        let opts = || {
            if encrypted {
                Options::password("test".into())
            } else {
                Options::plain()
            }
        };
        let v = Vault::create(&p, schema(), opts(), ObjectFormat::Sha256).unwrap();
        let collection = format!("c2047{}", "x".repeat(59));
        v.db()
            .apply(
                v.db().view().revision(),
                vec![Edit::put(&collection, json!({("\u{1}".repeat(256)):"1"}))],
            )
            .unwrap();
        v.save().unwrap();
        assert!(
            Vault::open(&p, schema(), opts())
                .unwrap()
                .db()
                .view()
                .collection(&collection)
                .unwrap()
                .get("1")
                .unwrap()
                .is_some()
        );
    }
}

#[test]
fn config_and_alternates() {
    use std::fs;
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("v");
    let v = Vault::create(&p, schema(), Options::plain(), ObjectFormat::Sha256).unwrap();
    put(&v, "A");
    let config = fs::read_to_string(p.join("config")).unwrap();
    let refuse = || {
        assert!(matches!(
            Vault::open(&p, schema(), Options::plain()),
            Err(VaultError::Unsupported)
        ));
        assert_eq!(v.save(), Err(VaultError::Unsupported));
    };
    for suffix in [
        "[include]\n path = ../external\n",
        "[includeIf \"gitdir:*\" ]\n path = ../external\n",
    ] {
        fs::write(p.join("config"), format!("{config}\n{suffix}")).unwrap();
        refuse();
    }
    fs::write(p.join("config"), config).unwrap();
    fs::create_dir_all(p.join("objects/info")).unwrap();
    for file in ["commondir", "objects/info/alternates"] {
        fs::write(p.join(file), "../external\n").unwrap();
        refuse();
        fs::remove_file(p.join(file)).unwrap();
    }
    v.save().unwrap();
}
#[test]
fn encrypted_tree_matches_manifest_and_parent() {
    for format in [ObjectFormat::Sha256, ObjectFormat::Sha1] {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("v");
        let options = || Options::password("test".into());
        let v = Vault::create(&p, schema(), options(), format).unwrap();
        let genesis = v.head();
        put(&v, "A");
        let first = v.save().unwrap();
        put(&v, "B");
        let second = v.save().unwrap();
        drop(v);
        let repo = gix::open_opts(&p, gix::open::Options::isolated()).unwrap();
        let lookup = |id: lsondb::CommitId| {
            repo.find_commit(gix::ObjectId::from_hex(id.to_string().as_bytes()).unwrap())
                .unwrap()
        };
        let tree = |id| lookup(id).tree().unwrap().decode().unwrap().to_owned();
        let original = tree(second);
        let author = gix::actor::Signature {
            name: "Test".into(),
            email: "test@localhost".into(),
            time: gix::date::Time::now_utc(),
        };
        for case in 0..6 {
            let mut files = original.clone();
            let mut parent = Some(lookup(first).id);
            match case {
                0 => parent = Some(lookup(genesis).id),
                5 => parent = None,
                1 => {
                    files.entries.remove(0);
                }
                2 => {
                    let (a, b) = files.entries.split_at_mut(1);
                    std::mem::swap(&mut a[0].oid, &mut b[0].oid);
                }
                3 => files.entries[0].oid = tree(first).entries[0].oid,
                _ => {
                    let mut extra = files.entries[0].clone();
                    extra.filename = "unexpected.jsonl".into();
                    files.entries.push(extra);
                }
            }
            let id = repo.write_object(files).unwrap();
            let commit = repo
                .write_object(gix::objs::Commit {
                    tree: id.detach(),
                    parents: parent.into_iter().collect(),
                    author: author.clone(),
                    committer: author.clone(),
                    message: "Save\n".into(),
                    encoding: None,
                    extra_headers: vec![],
                })
                .unwrap();
            git(&p, &["update-ref", "refs/heads/main", &commit.to_string()]);
            assert!(
                matches!(
                    Vault::open(&p, schema(), options()),
                    Err(VaultError::Damaged)
                ),
                "{case}"
            );
        }
    }
}

#[test]
fn repository_is_exact_and_isolated() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("v");
    let open = |path: &Path| Vault::open(path, schema(), Options::plain());
    assert!(matches!(open(&p), Err(VaultError::NotFound)));
    let v = Vault::create(&p, schema(), Options::plain(), ObjectFormat::Sha256).unwrap();
    assert!(matches!(
        Vault::create(&p, schema(), Options::plain(), ObjectFormat::Sha256),
        Err(VaultError::Exists)
    ));
    assert!(matches!(
        open(&p.join("objects")),
        Err(VaultError::NotFound)
    ));
    let old = v.head();
    put(&v, "A");
    let saved = v.save().unwrap();
    git(&p, &["replace", &saved.to_string(), &old.to_string()]);
    let fresh = open(&p).unwrap();
    assert_eq!(get(&fresh), "A");
    let main = p.join("refs/heads/main");
    std::fs::write(&main, b"ref: refs/heads/another\n").unwrap();
    assert!(matches!(open(&p), Err(VaultError::Unsupported)));
    assert_eq!(v.save(), Err(VaultError::Unsupported));
    std::fs::write(&main, vec![b'a'; 65537]).unwrap();
    assert!(matches!(open(&p), Err(VaultError::Unsupported)));
    assert_eq!(v.save(), Err(VaultError::Unsupported));
}

#[cfg(unix)]
#[test]
fn linked_parent() {
    use std::{fs, os::unix::fs::symlink};
    for reopen in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let original = tmp.path().join("original");
        let backup = tmp.path().join("backup");
        let alias = tmp.path().join("alias");
        fs::create_dir(&original).unwrap();
        fs::create_dir(&backup).unwrap();
        symlink(&original, &alias).unwrap();
        let p = alias.join("v");
        let v = Vault::create(&p, schema(), Options::plain(), ObjectFormat::Sha256).unwrap();
        let h = v.head();
        git(
            tmp.path(),
            &[
                "clone",
                "--bare",
                "--no-hardlinks",
                "original/v",
                "backup/v",
            ],
        );
        let open = |p: &Path| Vault::open(p, schema(), Options::plain()).unwrap();
        let v = if reopen {
            drop(v);
            open(&p)
        } else {
            v
        };
        fs::remove_file(&alias).unwrap();
        symlink(&backup, &alias).unwrap();
        assert_eq!(open(&p).head(), h);
        put(&v, "A");
        let next = v.save().unwrap();
        assert_ne!(next, h);
        assert_eq!(open(&original.join("v")).head(), next);
        assert_eq!(open(&backup.join("v")).head(), h);
    }
}
#[cfg(unix)]
#[test]
fn linked_vault_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let real = tmp.path().join("real");
    let alias = tmp.path().join("alias");
    Vault::create(&alias, schema(), Options::plain(), ObjectFormat::Sha256).unwrap();
    std::fs::rename(&alias, &real).unwrap();
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    assert!(matches!(
        Vault::open(&alias, schema(), Options::plain()),
        Err(VaultError::Unsupported)
    ));
    assert!(matches!(
        Vault::create(&alias, schema(), Options::plain(), ObjectFormat::Sha256),
        Err(VaultError::Exists)
    ));
}

#[test]
fn fixed_identity_for_genesis_and_save() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("v");
    let v = Vault::create(&p, schema(), Options::plain(), ObjectFormat::Sha256).unwrap();
    put(&v, "A");
    v.save().unwrap();
    let log = git(&p, &["log", "--format=%an <%ae>%n%cn <%ce>"]);
    assert_eq!(log, b"LSON DB <vault@lsondb.invalid>\n".repeat(4));
}

#[test]
fn error_source_preserves_app_label() {
    use std::error::Error;
    let e = VaultError::Schema(lsondb::Error::Callback("unknown currency"));
    assert_eq!(e.source().unwrap().to_string(), "unknown currency");
    assert!(VaultError::Damaged.source().is_none());
    assert!(
        VaultError::Io(std::io::ErrorKind::InvalidInput)
            .to_string()
            .contains("Invalid input")
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "vault/permissions.rs"]
mod permissions;

#[test]
fn conflict_edits_can_be_inspected_and_selected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault");
    let vault = Vault::create(&path, schema(), Options::plain(), ObjectFormat::Sha256).unwrap();
    vault
        .db()
        .apply(
            vault.db().view().revision(),
            vec![
                Edit::put("books", json!({"id":"1","v":"A"})),
                Edit::put("books", json!({"id":"2","v":"B"})),
            ],
        )
        .unwrap();
    vault.save().unwrap();
    let latest = Vault::open(&path, schema(), Options::plain()).unwrap();
    put(&latest, "other writer");
    latest.save().unwrap();
    let update = Edit::update("books", "1", json!({"v":"new"}));
    assert!(matches!(&update, Edit::Update { collection, id, fields }
        if collection == "books" && id == "1" && fields == &json!({"v":"new"})));
    vault
        .db()
        .apply(
            vault.db().view().revision(),
            vec![update, Edit::delete("books", "2")],
        )
        .unwrap();
    assert_eq!(vault.save(), Err(VaultError::Conflict));
    let changes = vault.changes();
    assert!(changes.iter().any(|edit| matches!(edit, Edit::Put { collection, document } if collection == "books" && document == &json!({"id":"1","v":"new"}))));
    assert!(changes.iter().any(
        |edit| matches!(edit, Edit::Delete { collection, id } if collection == "books" && id == "2")
    ));
    let selected = changes
        .into_iter()
        .filter(|edit| matches!(edit, Edit::Delete { .. }))
        .collect();
    let reopened = Vault::open(&path, schema(), Options::plain()).unwrap();
    reopened
        .db()
        .apply(reopened.db().view().revision(), selected)
        .unwrap();
    assert_eq!(get(&reopened), "other writer");
    reopened.save().unwrap();
    let confirmed = Vault::open(&path, schema(), Options::plain()).unwrap();
    assert_eq!(get(&confirmed), "other writer");
    assert!(
        confirmed
            .db()
            .view()
            .collection("books")
            .unwrap()
            .get("2")
            .unwrap()
            .is_none()
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "vault/scale.rs"]
mod scale;

#[cfg(feature = "remote")]
#[path = "vault/remote.rs"]
mod remote;

#[test]
fn change_password() {
    let dir = tempfile::tempdir().unwrap();
    let plain = Vault::create(
        &dir.path().join("plain"),
        schema(),
        Options::plain(),
        ObjectFormat::Sha256,
    )
    .unwrap();
    assert!(!plain.has_password("old"));
    let head = plain.head();
    assert_eq!(
        plain.change_password("new".into()),
        Err(VaultError::AccessMismatch)
    );
    assert_eq!(plain.head(), head);

    let path = dir.path().join("vault");
    let open = |pass: &str| Vault::open(&path, schema(), Options::password(pass.into()));
    let v = Vault::create(
        &path,
        schema(),
        Options::password("old".into()),
        ObjectFormat::Sha1,
    )
    .unwrap();
    let stale = open("old").unwrap();
    assert!(v.has_password("old"));
    for invalid in ["", "wrong", &"x".repeat(1025)] {
        assert!(!v.has_password(invalid));
    }
    let old = v.head();
    let first = v.change_password("x".into()).unwrap();
    assert!(v.has_password("x"));
    assert!(!v.has_password("old"));
    assert!(stale.has_password("old"));
    assert_ne!(old, first);
    assert_eq!(open("x").unwrap().head(), first);
    assert!(matches!(open("old"), Err(VaultError::Password)));
    assert_eq!(stale.save(), Err(VaultError::Conflict));
    assert_eq!(
        stale.change_password("other".into()),
        Err(VaultError::Conflict)
    );
    put(&v, "pending");
    let long = "é".repeat(512);
    for invalid in [String::new(), "x".into(), format!("{long}x")] {
        assert_eq!(v.change_password(invalid), Err(VaultError::Password));
        assert_eq!(v.head(), first);
        assert_eq!(v.changes().len(), 1);
    }
    assert_eq!(open("x").unwrap().head(), first);
    let second = v.change_password(long.clone()).unwrap();
    assert!(v.changes().is_empty());
    assert_eq!(get(&open(&long).unwrap()), "pending");
    assert!(matches!(open("x"), Err(VaultError::Password)));
    assert_eq!(
        git(&path, &["rev-list", "main"]),
        format!("{second}\n{first}\n{old}\n").as_bytes()
    );
    git(
        dir.path(),
        &["clone", "--bare", "--no-hardlinks", "vault", "previous"],
    );
    let copy = dir.path().join("previous");
    git(
        &copy,
        &["update-ref", "refs/heads/main", &first.to_string()],
    );
    assert_eq!(
        Vault::open(&copy, schema(), Options::password("x".into()))
            .unwrap()
            .head(),
        first
    );
}

#[path = "vault/compact.rs"]
mod compact;
