use super::*;
use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn loose_and_packed_boundaries() {
    for packed in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path();
        let repo = init(path, ObjectFormat::Sha256).unwrap();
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
        let repo = options().open(path).unwrap();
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
        let repo = options().open(path).unwrap();
        assert_eq!(repo.find_header(id).unwrap().size(), 4);
        assert_eq!(read(&repo, id, Kind::Blob, 4), Err(Damaged));
    }
}
#[test]
fn corrupt_existing_object() {
    use crate::{DbSchema, Edit, Model, Options, Type, Vault};
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("v");
    let schema = || {
        DbSchema::new(1)
            .add_model(Model::closed("items").primary_key("id", Type::Text))
            .build()
            .unwrap()
    };
    let vault = Vault::create(&path, schema(), Options::plain(), ObjectFormat::Sha256).unwrap();
    let (repo, head) = open(&path).unwrap();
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
    assert_eq!(head, open(&path).unwrap().1);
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
    use crate::{DbSchema, Edit, Model, Options, Type, Vault};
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
    let (repo, head) = open(&path).unwrap();
    assert_eq!(head, committed);
    assert_eq!(snapshot(&repo, head).unwrap().parent, Some(c.head()));
}

#[test]
fn unchanged_object_is_not_read() {
    use crate::{DbSchema, Edit, Model, Options, Type, Vault};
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
        let (repo, _) = open(&path).unwrap();
        let id = snapshot(&repo, h).unwrap().entries["a.jsonl"];
        put("b");
        READS.with_borrow_mut(Vec::clear);
        let next = v.save().unwrap();
        let reads = READS.take();
        assert!(!reads.contains(&id));
        assert!(reads.contains(&next.0));
        let (repo, _) = open(&path).unwrap();
        assert_eq!(snapshot(&repo, next).unwrap().entries["a.jsonl"], id);
        Vault::open(&path, schema(), opts()).unwrap();
    }
}
