use super::*;
use std::{collections::BTreeMap, fs, path::PathBuf};

fn inventory(path: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(root: &Path, p: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in p.read_dir().unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out)
            } else {
                out.insert(
                    path.strip_prefix(root).unwrap().to_owned(),
                    fs::read(path).unwrap(),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(path, path, &mut out);
    out
}
fn packs(path: &Path) -> Vec<PathBuf> {
    path.join("objects/pack")
        .read_dir()
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|s| s == "pack"))
        .collect()
}
pub(super) fn objects(path: &Path) -> Vec<u8> {
    git(
        path,
        &[
            "cat-file",
            "--batch-all-objects",
            "--batch-check=%(objectname)",
        ],
    )
}
pub(super) fn check(path: &Path, ids: &[u8]) {
    assert_eq!(objects(path), ids);
    git(path, &["fsck", "--strict"]);
    assert_eq!(packs(path).len(), 1);
    assert!(path.join("objects").read_dir().unwrap().all(|e| {
        let p = e.unwrap().path();
        p.file_name().unwrap().len() != 2 || p.read_dir().unwrap().next().is_none()
    }));
}
#[test]
fn history() {
    for format in [ObjectFormat::Sha1, ObjectFormat::Sha256] {
        for encrypted in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("v");
            let opts = || {
                if encrypted {
                    Options::password("old".into())
                } else {
                    Options::plain()
                }
            };
            let v = Vault::create(&path, schema(), opts(), format).unwrap();
            let mut history = vec![v.head()];
            for i in 0..100 {
                put(&v, &format!("value {}", if i == 2 { 0 } else { i }));
                history.push(v.save().unwrap());
            }
            let head = v.head();
            drop(v);
            let ids = objects(&path);
            Vault::compact(&path).unwrap();
            check(&path, &ids);
            assert_eq!(
                git(&path, &["rev-parse", "main"]),
                format!("{head}\n").as_bytes()
            );
            for id in history {
                git(&path, &["cat-file", "commit", &id.to_string()]);
            }
            let snap = inventory(&path);
            Vault::compact(&path).unwrap();
            assert_eq!(inventory(&path), snap);
            let v = Vault::open(&path, schema(), opts()).unwrap();
            assert_eq!(get(&v), "value 99");
            put(&v, "after");
            v.save().unwrap();
            drop(v);
            let ids = objects(&path);
            Vault::compact(&path).unwrap();
            check(&path, &ids);
            assert_eq!(get(&Vault::open(&path, schema(), opts()).unwrap()), "after");
        }
    }
}

#[test]
fn password_history() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("v");
    let v = Vault::create(
        &p,
        schema(),
        Options::password("first".into()),
        ObjectFormat::Sha1,
    )
    .unwrap();
    put(&v, "one");
    let first = v.save().unwrap();
    put(&v, "two");
    let second = v.change_password("second".into()).unwrap();
    drop(v);
    Vault::compact(&p).unwrap();
    for (id, pass, row) in [(first, "first", "one"), (second, "second", "two")] {
        git(&p, &["update-ref", "refs/heads/main", &id.to_string()]);
        let v = Vault::open(&p, schema(), Options::password(pass.into())).unwrap();
        assert_eq!(get(&v), row);
    }
}

#[test]
fn gc_and_refs() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("v");
    let v = Vault::create(&p, schema(), Options::plain(), ObjectFormat::Sha1).unwrap();
    put(&v, "old");
    let old = v.save().unwrap();
    drop(v);
    git(&p, &["branch", "backup"]);
    git(&p, &["tag", "saved"]);
    git(
        &p,
        &[
            "-c",
            "pack.writeReverseIndex=true",
            "-c",
            "repack.writeBitmaps=true",
            "gc",
        ],
    );
    git(&p, &["multi-pack-index", "write"]);
    let pack = packs(&p).pop().unwrap();
    assert!(pack.with_extension("bitmap").exists() && pack.with_extension("rev").exists());
    let v = Vault::open(&p, schema(), Options::plain()).unwrap();
    put(&v, "later");
    v.save().unwrap();
    drop(v);
    let ids = objects(&p);
    Vault::compact(&p).unwrap();
    check(&p, &ids);
    for ext in ["rev", "bitmap"] {
        assert!(!pack.with_extension(ext).exists());
    }
    assert!(!p.join("objects/pack/multi-pack-index").exists());
    for name in ["backup", "saved"] {
        assert_eq!(git(&p, &["rev-parse", name]), format!("{old}\n").as_bytes());
    }
}

#[test]
fn keep_foreign_files() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("v");
    let v = Vault::create(&p, schema(), Options::plain(), ObjectFormat::Sha1).unwrap();
    Vault::compact(&p).unwrap();
    let pack = packs(&p).pop().unwrap();
    let dir = pack.parent().unwrap();
    for (letter, suffix) in [
        ("a", "keep"),
        ("b", "promisor"),
        ("c", "orphan"),
        ("d", "odd"),
    ] {
        let name = if suffix == "odd" {
            "other".to_string()
        } else {
            format!("pack-{}", letter.repeat(40))
        };
        let path = dir.join(name);
        fs::copy(&pack, path.with_extension("pack")).unwrap();
        if suffix != "orphan" {
            fs::copy(pack.with_extension("idx"), path.with_extension("idx")).unwrap();
        }
        if matches!(suffix, "keep" | "promisor") {
            fs::write(path.with_extension(suffix), []).unwrap();
        }
    }
    fs::write(dir.join("tmp_pack_other"), b"keep").unwrap();
    fs::write(dir.join("tmp_pack_compact_other"), b"keep").unwrap();
    let before = inventory(&p);
    fs::write(
        dir.join(format!(
            "tmp_pack_compact_{}",
            pack.file_stem().unwrap().to_str().unwrap()
        )),
        b"marker",
    )
    .unwrap();
    Vault::compact(&p).unwrap();
    assert_eq!(inventory(&p), before);
    put(&v, "next");
    v.save().unwrap();
    drop(v);
    Vault::compact(&p).unwrap();
    for (name, data) in before {
        let f = p.join(name);
        if f.starts_with(dir) && f != pack && f != pack.with_extension("idx") {
            assert_eq!(fs::read(f).unwrap(), data);
        }
    }
    let snap = inventory(&p);
    Vault::compact(&p).unwrap();
    assert_eq!(inventory(&p), snap);
}

#[test]
fn alternates_are_untouched() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("v");
    drop(Vault::create(&p, schema(), Options::plain(), ObjectFormat::Sha1).unwrap());
    fs::create_dir_all(p.join("objects/info")).unwrap();
    fs::write(p.join("objects/info/alternates"), b"elsewhere\n").unwrap();
    let before = inventory(&p);
    assert_eq!(Vault::compact(&p), Err(VaultError::Unsupported));
    assert_eq!(inventory(&p), before);
}

#[test]
fn same_part_in_two_collections() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("v");
    let schema = || {
        DbSchema::new(1)
            .add_model(
                Model::closed("left")
                    .primary_key("id", Type::Text)
                    .required("v", Type::Text),
            )
            .add_model(
                Model::closed("right")
                    .primary_key("id", Type::Text)
                    .required("v", Type::Text),
            )
            .build()
            .unwrap()
    };
    let v = Vault::create(&path, schema(), Options::plain(), ObjectFormat::Sha1).unwrap();
    let mut history = vec![];
    for value in ["A", "B", "A"] {
        let mut edits = vec![];
        for name in ["left", "right"] {
            edits.push(Edit::put(name, json!({"id":"fixed","v":value})));
        }
        v.db().apply(v.db().view().revision(), edits).unwrap();
        history.push((v.save().unwrap(), value));
    }
    drop(v);
    let ids = objects(&path);
    Vault::compact(&path).unwrap();
    check(&path, &ids);
    let idx = packs(&path)[0].with_extension("idx");
    let index = gix_pack::index::File::at(idx, gix::hash::Kind::Sha1).unwrap();
    assert_eq!(
        index.num_objects() as usize,
        ids.iter().filter(|b| **b == b'\n').count()
    );
    drop(index);
    for (head, value) in history {
        git(&path, &["update-ref", "refs/heads/main", &head.to_string()]);
        let v = Vault::open(&path, schema(), Options::plain()).unwrap();
        for name in ["left", "right"] {
            assert_eq!(
                v.db()
                    .view()
                    .collection(name)
                    .unwrap()
                    .find()
                    .collect()
                    .unwrap(),
                [json!({"id":"fixed","v":value})]
            );
        }
    }
}
