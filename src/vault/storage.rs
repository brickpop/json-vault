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
        let id = snapshot(&repo, h).unwrap().id("a.jsonl").unwrap();
        put("b");
        READS.with_borrow_mut(Vec::clear);
        let next = v.save().unwrap();
        let reads = READS.take();
        assert!(!reads.contains(&id));
        assert!(reads.contains(&next.0));
        let (repo, _) = super::open_repo(&path).unwrap();
        assert_eq!(snapshot(&repo, next).unwrap().id("a.jsonl").unwrap(), id);
        Vault::open(&path, schema(), opts()).unwrap();
    }
}

#[test]
fn upgrade_waits_for_the_last_row() {
    use super::*;
    use crate::codec::tests::{catalog, damaged_images};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let calls = Arc::new(AtomicUsize::new(0));
    let schema = || {
        let calls = calls.clone();
        DbSchema::from(&catalog())
            .version(2)
            .change_rows("authors", move |_| {
                calls.fetch_add(1, Ordering::Relaxed);
                Ok(())
            })
            .build()
            .unwrap()
    };
    // Publish each damaged image as a real Git tree with valid object IDs.
    damaged_images(|files, options, expected| {
        let dir = tempfile::tempdir().unwrap();
        let repo = git::init(dir.path(), ObjectFormat::Sha256, MAX_OBJECT).unwrap();
        let head = git::publish(&repo, None, &files, &options.author).unwrap();
        drop(repo);
        assert_eq!(
            Vault::open(dir.path(), schema(), options).err(),
            Some(expected)
        );
        assert_eq!(open_repo(dir.path()).unwrap().1, head);
    });
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}
