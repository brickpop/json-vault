use crate::{
    DbSchema, Edit, Model, ObjectFormat, Options, Type, Vault,
    VaultError::*,
    git::{READS, loose, snapshot},
};
use std::fs;

#[test]
fn corrupt_existing_object() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("v");
    let schema = || {
        DbSchema::new(1)
            .add_model(Model::closed("items").primary_key("id", Type::Text))
            .build()
            .unwrap()
    };
    let vault = Vault::create(&path, schema(), Options::plain(), ObjectFormat::Sha256).unwrap();
    let (repo, head) = super::open_repo(&path).unwrap();
    let id = repo.write_blob(b"{\"id\":\"a\"}\n").unwrap().detach();
    let path_to_blob = loose(&repo, id);
    fs::remove_file(&path_to_blob).unwrap();
    fs::write(&path_to_blob, b"damaged").unwrap();
    let db = vault.db();
    db.apply(
        db.view().revision(),
        vec![Edit::put("items", serde_json::json!({"id":"a"}))],
    )
    .unwrap();
    assert_eq!(vault.save(), Err(Damaged));
    assert_eq!(head, super::open_repo(&path).unwrap().1);
    fs::remove_file(path_to_blob).unwrap();
    vault.save().unwrap();
    let fresh = Vault::open(&path, schema(), Options::plain()).unwrap();
    assert!(
        fresh
            .db()
            .view()
            .collection("items")
            .unwrap()
            .get("a")
            .unwrap()
            .is_some()
    );
}

#[test]
fn older_head_is_a_conflict_even_for_a_clean_save() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("v");
    let schema = || {
        DbSchema::new(1)
            .add_model(Model::closed("items").primary_key("id", Type::Text))
            .build()
            .unwrap()
    };
    let a = Vault::create(&path, schema(), Options::plain(), ObjectFormat::Sha256).unwrap();
    let b = Vault::open(&path, schema(), Options::plain()).unwrap();
    let c = Vault::open(&path, schema(), Options::plain()).unwrap();
    for handle in [&a, &b] {
        let db = handle.db();
        db.apply(
            db.view().revision(),
            vec![Edit::put("items", serde_json::json!({"id":"same"}))],
        )
        .unwrap();
    }
    let committed = a.save().unwrap();
    assert_eq!(b.save(), Err(Conflict));
    assert_eq!(c.save(), Err(Conflict));
    let (repo, head) = super::open_repo(&path).unwrap();
    assert_eq!(head, committed);
    assert_eq!(snapshot(&repo, head).unwrap().parent, Some(c.head()));
}

#[test]
fn unchanged_object_is_not_read() {
    let schema = || {
        DbSchema::new(1)
            .add_model(Model::closed("a").primary_key("id", Type::Text))
            .add_model(Model::closed("b").primary_key("id", Type::Text))
            .build()
            .unwrap()
    };
    for encrypted in [true, false] {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("v");
        let opts = || {
            if encrypted {
                Options::password("test".into())
            } else {
                Options::plain()
            }
        };
        let v = Vault::create(&path, schema(), opts(), ObjectFormat::Sha256).unwrap();
        let put = |c| {
            v.db()
                .apply(
                    v.db().view().revision(),
                    vec![Edit::put(c, serde_json::json!({"id":c}))],
                )
                .unwrap()
        };
        put("a");
        let h = v.save().unwrap();
        let (repo, _) = super::open_repo(&path).unwrap();
        let part = |repo: &crate::git::Repository, h| {
            let mut tree = snapshot(repo, h).unwrap();
            tree.list(repo, 100, |_| true).unwrap();
            tree.id("a/ca.jsonl").unwrap()
        };
        let id = part(&repo, h);
        put("b");
        READS.with_borrow_mut(Vec::clear);
        let next = v.save().unwrap();
        let reads = READS.take();
        assert!(!reads.contains(&id));
        assert!(reads.contains(&next.0));
        let (repo, _) = super::open_repo(&path).unwrap();
        assert_eq!(part(&repo, next), id);
        Vault::open(&path, schema(), opts()).unwrap();
    }
}

#[test]
fn encrypted_part_reuse_and_upgrades() {
    use crate::Edit;
    use serde_json::json;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("v");
    let opts = || Options::password("test".into());
    let schema = DbSchema::new(1)
        .add_model(
            Model::closed("manifest")
                .primary_key("key", Type::Text)
                .required("v", Type::Text),
        )
        .build()
        .unwrap();
    let v = Vault::create(&path, schema.clone(), opts(), ObjectFormat::Sha256).unwrap();
    let put = |id: &str, value: &str| Edit::put("manifest", json!({"key":id,"v":value}));
    let save = |v: &Vault, edits| {
        v.db().apply(v.db().view().revision(), edits).unwrap();
        v.save().unwrap()
    };
    let part = |head, name: &str| {
        let (repo, _) = super::open_repo(&path).unwrap();
        let mut tree = snapshot(&repo, head).unwrap();
        tree.list(&repo, 3, |_| true).unwrap();
        tree.file(&repo, name, 4096).unwrap()
    };
    let ca = "manifest/ca.jsonl";
    let other = "manifest/3e.jsonl";
    let first = save(&v, vec![put("a", "A"), put("451", "same"), put("b", "B")]);
    let second = save(&v, vec![put("a", "edit")]);
    assert_eq!(part(first, other), part(second, other));
    let lines = |head| {
        String::from_utf8(part(head, ca))
            .unwrap()
            .lines()
            .map(String::from)
            .collect::<Vec<_>>()
    };
    assert_eq!(lines(first)[0], lines(second)[0]);
    assert_ne!(lines(first)[1], lines(second)[1]);
    let diff = std::process::Command::new("git")
        .current_dir(&path)
        .args(["rev-list", "--objects", "main", "^main^"])
        .output()
        .unwrap();
    assert!(diff.status.success());
    assert_eq!(String::from_utf8(diff.stdout).unwrap().lines().count(), 5);
    drop(v);
    let indexed = DbSchema::from(&schema)
        .version(2)
        .change_model("manifest", |m| m.index("v"))
        .build()
        .unwrap();
    let renamed = DbSchema::from(&indexed)
        .version(3)
        .rename_field("manifest", "key", "uid")
        .build()
        .unwrap();
    let mut head = second;
    for (schema, key) in [(indexed, "key"), (renamed.clone(), "uid")] {
        let v = Vault::open(&path, schema.clone(), opts()).unwrap();
        let next = v.save().unwrap();
        assert_ne!(part(head, other), part(next, other));
        for (old, new) in lines(head).iter().zip(lines(next)) {
            assert_ne!(*old, new);
            assert!(new.starts_with("{\"id\":"));
        }
        drop(v);
        let v = Vault::open(&path, schema, opts()).unwrap();
        for (id, value) in [("451", "same"), ("a", "edit"), ("b", "B")] {
            assert_eq!(
                v.db()
                    .view()
                    .collection("manifest")
                    .unwrap()
                    .get(id)
                    .unwrap()
                    .unwrap(),
                json!({(key):id,"v":value})
            );
        }
        head = next;
    }
    let delete = |id| Edit::delete("manifest", id);
    let v = Vault::open(&path, renamed.clone(), opts()).unwrap();
    save(&v, vec![delete("b")]);
    let paths = || {
        let (repo, head) = super::open_repo(&path).unwrap();
        let mut t = snapshot(&repo, head).unwrap();
        t.list(&repo, 3, |_| true).unwrap();
        t.paths().cloned().collect::<Vec<_>>()
    };
    assert_eq!(paths(), ["manifest.json", ca]);
    drop(v);
    let v = Vault::open(&path, renamed.clone(), opts()).unwrap();
    save(&v, vec![delete("a"), delete("451")]);
    assert_eq!(paths(), ["manifest.json"]);
    Vault::open(&path, renamed, opts()).unwrap();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn unreadable_object_is_io() {
    use std::{io::ErrorKind, os::unix::fs::PermissionsExt};
    if rustix::process::geteuid().is_root() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("v");
    let schema = super::tests::schema;
    let vault = Vault::create(&path, schema(), Options::plain(), ObjectFormat::Sha256).unwrap();
    let (repo, head) = super::open_repo(&path).unwrap();
    let object = loose(&repo, head.0);
    let open = || Vault::open(&path, schema(), Options::plain()).err();
    fs::set_permissions(&object, fs::Permissions::from_mode(0o000)).unwrap();
    assert_eq!(open(), Some(Io(ErrorKind::PermissionDenied)));
    fs::remove_file(object).unwrap();
    assert_eq!(open(), Some(Damaged));
    drop(vault);
}

#[test]
fn nested_branches_and_walk_limit() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("v");
    let schema = super::tests::schema;
    let v = Vault::create(&path, schema(), Options::plain(), ObjectFormat::Sha256).unwrap();
    let branch = path.join("refs/heads/wt/networth/sys/test");
    fs::create_dir_all(branch.parent().unwrap()).unwrap();
    fs::write(branch, format!("{}\n", v.head())).unwrap();
    let deep = path.join("d/".repeat(16));
    fs::create_dir_all(&deep).unwrap();
    let open = || Vault::open(&path, schema(), Options::plain());
    assert_eq!(open().unwrap().head(), v.head());
    fs::write(deep.join("extra"), b"x").unwrap();
    assert_eq!(open().err(), Some(Unsupported));
}

#[test]
fn repository_cache_settings_preserve_object_limit() {
    use std::io::Write;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("v");
    let schema = super::tests::schema;
    let v = Vault::create(&path, schema(), Options::plain(), ObjectFormat::Sha256).unwrap();
    let mut config = fs::OpenOptions::new()
        .append(true)
        .open(path.join("config"))
        .unwrap();
    writeln!(
        config,
        r#"[core]
    deltaBaseCacheLimit = 1g
    packedGitLimit = 1g
[gitoxide "objects"]
    cacheLimit = 1g
    allocLimit = 1g
[gitoxide "core"]
    defaultPackCacheMemoryLimit = 1g"#
    )
    .unwrap();
    drop(config);
    assert_eq!(
        Vault::open(&path, schema(), Options::plain())
            .unwrap()
            .head(),
        v.head()
    );
    let (repo, _) = super::open_repo(&path).unwrap();
    assert_eq!(
        repo.config_snapshot()
            .integer("gitoxide.objects.allocLimit"),
        Some(super::MAX_OBJECT as i64)
    );
}
