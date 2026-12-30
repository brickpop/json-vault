use super::*;
use crate::{Error, Model, Type};
use std::{fs, path::Path};
fn password() -> Zeroizing<String> {
    Zeroizing::new("codec-fixture-only".into())
}

fn catalog() -> DbSchema {
    let books = Model::closed("books")
        .primary_key("id", Type::Text)
        .required("title", Type::Text)
        .required("authorId", Type::reference("authors"))
        .index("authorId");
    let authors = Model::closed("authors")
        .primary_key("id", Type::Text)
        .required("name", Type::Text);
    DbSchema::new(1)
        .add_model(books)
        .add_model(authors)
        .build()
        .unwrap()
}

fn model(name: &str) -> Model {
    Model::closed(name).primary_key("id", Type::Text)
}
fn notes() -> DbSchema {
    DbSchema::new(1)
        .add_model(model("notes").required("text", Type::Text))
        .build()
        .unwrap()
}
#[test]
fn independent_optional_vectors() {
    let optional = DbSchema::new(1)
        .add_model(model("notes").optional("text", Type::Text))
        .build()
        .unwrap();
    let db = load(fixture("optional-plain"), optional, false, None).unwrap();
    assert_eq!(
        db.view().collection("notes").unwrap().get("n1").unwrap(),
        Some(json!({"id":"n1","text":null}))
    );
    assert_eq!(
        load(fixture("required-null"), notes(), false, None).err(),
        Some(Schema(Error::Document))
    );
}
fn text() -> DbSchema {
    DbSchema::new(1)
        .add_model(model("a"))
        .add_model(
            Model::closed("a-b")
                .primary_key("schlüssel", Type::Text)
                .required("～", Type::Text)
                .required("😀", Type::Text)
                .required("n", Type::Integer)
                .required(
                    "o",
                    Type::closed_object()
                        .required("a", Type::Integer)
                        .required("b", Type::Integer),
                ),
        )
        .build()
        .unwrap()
}
type Blobs = BTreeMap<String, Vec<u8>>;
fn fixture(name: &str) -> Blobs {
    fn collect(dir: &Path, prefix: &str, out: &mut Blobs) {
        for e in fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let path = format!("{prefix}{}", e.file_name().to_str().unwrap());
            if e.path().is_dir() {
                collect(&e.path(), &format!("{path}/"), out)
            } else {
                out.insert(path, fs::read(e.path()).unwrap());
            }
        }
    }
    let mut out = Blobs::new();
    collect(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/codec/tests/vectors")
            .join(name),
        "",
        &mut out,
    );
    out
}
fn load(
    mut files: Blobs,
    schema: DbSchema,
    encrypted: bool,
    parent: Option<&str>,
) -> Result<Database> {
    let layout = Layout::new(
        &files.remove(HEADER).unwrap(),
        encrypted.then(password),
        parent,
    )?;
    layout.paths(files.keys())?;
    layout
        .open(schema, Limits::default(), || Ok(files))?
        .0
        .finish()
}
#[test]
fn vectors() {
    for encrypted in [false, true] {
        let mode = if encrypted { "encrypted" } else { "plain" };
        let db = load(fixture(&format!("notes-{mode}")), notes(), encrypted, None).unwrap();
        for (id, value) in [("n1", "Buy bread"), ("n2", "Call Ada")] {
            assert_eq!(
                db.view()
                    .collection("notes")
                    .unwrap()
                    .get(id)
                    .unwrap()
                    .unwrap(),
                json!({"id":id,"text":value})
            );
        }
        let db = load(fixture(&format!("text-{mode}")), text(), encrypted, None).unwrap();
        assert_eq!(
            db.view()
                .collection("a")
                .unwrap()
                .get("x")
                .unwrap()
                .unwrap(),
            json!({"id":"x"})
        );
        for id in ["q\"\\é", "a21", "a21!", "～201", "😀541"] {
            let (s, t, n) = if id.starts_with('q') {
                ("line\nfeed\u{1}\u{7f}", "ñ/\u{2028}", i64::MAX)
            } else {
                ("", "", i64::MIN)
            };
            assert_eq!(
                db.view()
                    .collection("a-b")
                    .unwrap()
                    .get(id)
                    .unwrap()
                    .unwrap(),
                json!({"schlüssel":id,"～":s,"😀":t,"n":n,"o":{"a":1,"b":2}})
            );
        }
    }
    for (name, title, parent) in [
        ("catalog-first", "Draft", None),
        ("catalog-child", "Tides", Some("07".repeat(32))),
    ] {
        let db = load(fixture(name), catalog(), true, parent.as_deref()).unwrap();
        assert_eq!(
            db.view()
                .collection("authors")
                .unwrap()
                .get("a1")
                .unwrap()
                .unwrap(),
            json!({"id":"a1","name":"Ada"})
        );
        for (id, title) in [("b1", title), ("b2", "Waves")] {
            assert_eq!(
                db.view()
                    .collection("books")
                    .unwrap()
                    .get(id)
                    .unwrap()
                    .unwrap(),
                json!({"id":id,"title":title,"authorId":"a1"})
            );
        }
    }
    let mut files = fixture("wrapper-plain");
    let schema = DbSchema::new(1)
        .add_model(model("pairs").required("body", Type::Text))
        .build()
        .unwrap();
    assert_eq!(
        load(files.clone(), schema, false, None)
            .unwrap()
            .view()
            .collection("pairs")
            .unwrap()
            .get("x")
            .unwrap()
            .unwrap(),
        json!({"id":"x","body":"AAAA"})
    );
    let schema = DbSchema::new(1).add_model(model("pairs")).build().unwrap();
    let mut m: Value = serde_json::from_slice(&files[HEADER]).unwrap();
    m["fingerprint"] = json!(serialization::fingerprint(&schema));
    files.insert(HEADER.into(), line(m));
    assert_eq!(
        load(files, schema, false, None).err(),
        Some(Schema(Error::Document))
    );
}
fn line(v: Value) -> Vec<u8> {
    let mut raw = serialization::encode(v);
    raw.push(b'\n');
    raw
}
#[test]
fn refused() {
    let mut count = 0;
    for entry in
        fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/codec/tests/vectors/refused"))
            .unwrap()
    {
        let name = entry.unwrap().file_name().into_string().unwrap();
        let files = fixture(&format!("refused/{name}"));
        let schema = if files.keys().any(|s| s.starts_with("notes/")) {
            notes()
        } else {
            text()
        };
        let expected = if matches!(name.as_str(), "number-decimal" | "number-too-large") {
            Schema(Error::Document)
        } else {
            Damaged
        };
        assert_eq!(
            load(files, schema, name.starts_with("encrypted-"), None).err(),
            Some(expected),
            "{name}"
        );
        count += 1;
    }
    assert_eq!(count, 40);
}

fn encode_files(db: &Database, keys: Option<&Keys>) -> Blobs {
    encode(keys, &db.view(), None, |_, _| panic!())
        .unwrap()
        .0
        .into_iter()
        .map(|(name, data)| {
            let Content::Bytes(bytes) = data else {
                panic!()
            };
            (name, bytes)
        })
        .collect()
}

#[test]
fn complete_manifest_collection_limit() {
    let mut builder = DbSchema::new(1);
    for i in 0..2048 {
        builder = builder.add_model(model(&format!("c{i}")));
    }
    let schema = builder.build().unwrap();
    let db = Database::memory(schema.clone(), vec![]).unwrap();
    let keys = Keys::new(password()).unwrap();
    for access in [None, Some(&keys)] {
        let mut files = encode_files(&db, access);
        assert_eq!(files.len(), 1);
        let mut manifest: Value = serde_json::from_slice(&files[HEADER]).unwrap();
        assert_eq!(manifest["collections"].as_object().unwrap().len(), 2048);
        let reopened = load(files.clone(), schema.clone(), access.is_some(), None).unwrap();
        assert_eq!(encode_files(&reopened, None), encode_files(&db, None));

        manifest["collections"]["c2048"] = json!(hex(Sha256::digest([])));
        if let Some(keys) = access {
            keys.sign(&mut manifest, None).unwrap();
        }
        let bytes = line(manifest);
        assert!(bytes.len() < MANIFEST);
        files.insert(HEADER.into(), bytes);
        assert_eq!(
            load(files, schema.clone(), access.is_some(), None).err(),
            Some(Damaged)
        );
    }
}

#[test]
fn same_documents_and_limits() {
    let id = "\u{1}".repeat(256);
    let overhead = serialization::encode(json!({"id":id,"text":""})).len();
    let row = |id: &str, extra: usize| json!({"id":id,"text":"x".repeat(MIB-overhead+extra)});
    let db = Database::memory(notes(), vec![("notes", row(&id, 0))]).unwrap();
    let keys = Keys::new(password()).unwrap();
    let plain = encode_files(&db, None);
    let locked = encode_files(&db, Some(&keys));
    let p: Value = serde_json::from_slice(&plain[HEADER]).unwrap();
    let e: Value = serde_json::from_slice(&locked[HEADER]).unwrap();
    assert!(e["encryption"]["sealed_key"].is_string());
    for k in ["schema", "fingerprint"] {
        assert_eq!(p[k], e[k]);
    }
    let name = files::path("notes", bucket(&id));
    assert_eq!(plain[&name].len(), MIB + 1);
    let envelope: Value = serde_json::from_slice(&locked[&name]).unwrap();
    let decoded = decrypt(
        &keys.key,
        &unpack(envelope["body"].as_str().unwrap()).unwrap(),
        &keys.row_aad(1, "notes", &id),
    )
    .unwrap();
    assert_eq!(decoded.as_slice(), &plain[&name][..MIB]);
    for (files, encrypted) in [(plain, false), (locked, true)] {
        assert_eq!(
            load(files, notes(), encrypted, None)
                .unwrap()
                .view()
                .collection("notes")
                .unwrap()
                .get(&id)
                .unwrap(),
            Some(row(&id, 0))
        );
    }
    for doc in [row(&id, 1), json!({"id":format!("{id}x"),"text":""})] {
        assert_eq!(
            Database::memory(notes(), vec![("notes", doc)]).err(),
            Some(Error::LimitExceeded)
        );
    }
    for n in [MANIFEST, MANIFEST + 1] {
        assert_eq!(
            Layout::new(&vec![0; n], None, None).err(),
            Some(if n == MANIFEST {
                Damaged
            } else {
                VaultError::Limits
            })
        );
    }
}

mod corrupt;
mod repository;

#[test]
fn authenticated_damage_precedes_upgrades() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let model = |name| model(name).required("text", Type::Text);
    let schema = DbSchema::new(1)
        .add_model(model("notes"))
        .add_model(model("other"))
        .build()
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let newer = DbSchema::from(&schema)
        .version(2)
        .change_rows("notes", move |_| {
            count.fetch_add(1, Ordering::Relaxed);
            Ok(())
        })
        .build()
        .unwrap();
    let keys = Keys::new(password()).unwrap();
    let db = Database::memory(
        schema,
        vec![
            ("notes", json!({"id":"n1","text":"A"})),
            ("notes", json!({"id":"n2","text":"B"})),
        ],
    )
    .unwrap();
    let first = "notes/67.jsonl";
    let second = "notes/04.jsonl";
    let original = encode_files(&db, Some(&keys));
    let encrypted_line = |row: &Value| {
        let mut bytes = format!(r#"{{"id":{},"body":{}}}"#, row["id"], row["body"]).into_bytes();
        files::check_envelope(&bytes);
        bytes.push(b'\n');
        bytes
    };
    for path in [first, second] {
        let row = serde_json::from_slice(&original[path]).unwrap();
        assert_eq!(encrypted_line(&row), original[path]);
    }
    let sign = |files: &mut Blobs, parent: Option<&str>| {
        let mut m: Value = serde_json::from_slice(&files[HEADER]).unwrap();
        for name in ["notes", "other"] {
            let mut list = Sha256::new();
            for (path, data) in files.iter() {
                if let Some(part) = path.strip_prefix(&format!("{name}/")) {
                    list.update(format!("{}  {part}\n", hex(Sha256::digest(data))));
                }
            }
            m["collections"][name] = json!(hex(list.finalize()));
        }
        keys.sign(&mut m, parent).unwrap();
        files.insert(HEADER.into(), line(m));
    };
    for case in 0..8 {
        let mut files = original.clone();
        let mut a: Value = serde_json::from_slice(&files[first]).unwrap();
        let mut b: Value = serde_json::from_slice(&files[second]).unwrap();
        match case {
            0 => {
                std::mem::swap(&mut a["body"], &mut b["body"]);
                files.insert(first.into(), encrypted_line(&a));
                files.insert(second.into(), encrypted_line(&b));
            }
            1 => {
                let data = files.remove(first).unwrap();
                files.insert("other/67.jsonl".into(), data);
            }
            2 => {
                a["id"] = json!("new");
                files.remove(first);
                files.insert(files::path("notes", bucket("new")), encrypted_line(&a));
            }
            3 => {
                files.insert("notes/00.jsonl".into(), files[first].clone());
            }
            4 => {
                files.insert("notes/00.jsonl".into(), vec![]);
            }
            5 => {
                files.insert("unknown/67.jsonl".into(), files[first].clone());
            }
            6 => {
                files.insert("notes/x/67.jsonl".into(), files[first].clone());
            }
            _ => {}
        }
        sign(
            &mut files,
            if case == 7 {
                Some("0123456789012345678901234567890123456789")
            } else {
                None
            },
        );
        assert_eq!(
            load(files, newer.clone(), true, None).err(),
            Some(Damaged),
            "case {case}"
        );
    }
    let mut files = original;
    files.remove(first);
    assert_eq!(load(files, newer, true, None).err(), Some(Damaged));
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

#[test]
fn new_types_have_distinct_schema_bindings() {
    let binding = |field| {
        let db = Database::memory(
            DbSchema::new(1)
                .add_model(
                    Model::closed("items")
                        .primary_key("id", Type::Text)
                        .required("v", field),
                )
                .build()
                .unwrap(),
            vec![],
        )
        .unwrap();
        db.0.snapshot().binding.clone()
    };
    let names = [Type::Text, Type::Boolean, Type::Date, Type::Decimal].map(binding);
    for (i, first) in names.iter().enumerate() {
        for second in &names[i + 1..] {
            assert_ne!(first, second);
        }
    }
}

fn scalar_catalog() -> DbSchema {
    DbSchema::new(1)
        .add_model(
            Model::closed("items")
                .primary_key("id", Type::Text)
                .required("flag", Type::Boolean)
                .required("date", Type::Date)
                .required("amount", Type::Decimal),
        )
        .build()
        .unwrap()
}

fn scalar_row() -> Value {
    json!({"id":"a","flag":true,"date":"2024-02-29","amount":"-12.50"})
}
#[test]
fn scalar_documents() {
    let db = Database::memory(scalar_catalog(), vec![("items", scalar_row())]).unwrap();
    let keys = Keys::new(password()).unwrap();
    for k in [None, Some(&keys)] {
        let db = load(encode_files(&db, k), scalar_catalog(), k.is_some(), None).unwrap();
        assert_eq!(
            db.view().collection("items").unwrap().get("a").unwrap(),
            Some(scalar_row())
        );
    }
    let mut row = scalar_row();
    row["date"] = json!("2023-02-29");
    let mut files = encode_files(&db, None);
    let mut m: Value = serde_json::from_slice(&files[HEADER]).unwrap();
    let bytes = line(row);
    m["collections"]["items"] = json!(hex(Sha256::digest(format!(
        "{:x}  ca.jsonl\n",
        Sha256::digest(&bytes)
    ))));
    files.insert(HEADER.into(), line(m));
    files.insert("items/ca.jsonl".into(), bytes);
    assert_eq!(
        load(files, scalar_catalog(), false, None).err(),
        Some(Schema(Error::Document))
    );
}

#[test]
fn reuse_compares_with_the_supplied_parent() {
    let source =
        |text| Database::memory(notes(), vec![("notes", json!({"id":"n1","text":text}))]).unwrap();
    let parent = source("first");
    let current = source("other");
    let keys = Keys::new(password()).unwrap();
    for k in [None, Some(&keys)] {
        let (_, digests) = encode(k, &parent.view(), None, |_, _| panic!()).unwrap();
        for (view, same) in [(source("first").view(), true), (current.view(), false)] {
            assert!(view.0.dirty.is_empty());
            let base = Parent {
                id: &"07".repeat(32),
                view: &parent.view(),
                digests: Some(&digests),
            };
            let (files, next) = encode(k, &view, Some(base), |_, _| panic!()).unwrap();
            assert_eq!(matches!(files["notes/67.jsonl"], Content::Unchanged), same);
            assert_eq!(next == digests, same);
        }
    }
}

#[test]
fn stored_document_boundaries() {
    let keys = Keys::new(password()).unwrap();
    for encrypted in [false, true] {
        for (id, extra) in [("n1".into(), 1), ("\u{1}".repeat(257), 0)] {
            let mut row = json!({"id":id,"text":""});
            row["text"] = json!("x".repeat(MIB + extra - row.to_string().len()));
            let raw = serialization::encode(row);
            let mut m: Value = serde_json::from_slice(&fixture("notes-plain")[HEADER]).unwrap();
            let id: &str = &id;
            let bytes = if encrypted {
                let body = seal(&keys.key, &raw, &keys.row_aad(1, "notes", id)).unwrap();
                format!("{{\"id\":{},\"body\":\"{body}\"}}\n", json!(id)).into_bytes()
            } else {
                [raw.as_slice(), b"\n"].concat()
            };
            let part = format!("{:02x}.jsonl", bucket(id));
            m["collections"]["notes"] = json!(hex(Sha256::digest(format!(
                "{:x}  {part}\n",
                Sha256::digest(&bytes)
            ))));
            if encrypted {
                keys.sign(&mut m, None).unwrap();
            }
            let files = Blobs::from([(HEADER.into(), line(m)), (format!("notes/{part}"), bytes)]);
            assert_eq!(
                load(files, notes(), encrypted, None).err(),
                Some(VaultError::Limits)
            );
        }
    }
}

#[test]
fn loader_requires_exact_collection_names() {
    let schema = catalog();
    let db = Database::memory(schema.clone(), vec![]).unwrap();
    let files = encode_files(&db, None);
    assert!(load(files.clone(), schema.clone(), false, None).is_ok());
    for extra in [false, true] {
        let mut changed = files.clone();
        let mut manifest: Value = serde_json::from_slice(&changed[HEADER]).unwrap();
        if extra {
            manifest["collections"]["extra"] = json!(hex(Sha256::digest([])));
        } else {
            manifest["collections"]
                .as_object_mut()
                .unwrap()
                .remove("books");
        }
        changed.insert(HEADER.into(), line(manifest));
        assert_eq!(
            load(changed, schema.clone(), false, None).err(),
            Some(Damaged)
        );
    }
}

#[test]
fn rotation_rewrites_every_row_then_reuses_unchanged_parts() {
    use crate::{Edit, ObjectFormat, Options, Vault, git};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes");
    let v = Vault::create(
        &path,
        notes(),
        Options::password("old".into()),
        ObjectFormat::Sha256,
    )
    .unwrap();
    let snapshot = |head, pass: &str| {
        let (repo, _) = git::open(&path, MIB).unwrap();
        let mut tree = git::snapshot(&repo, head).unwrap();
        tree.list(&repo, 10, |name| name == "notes").unwrap();
        let mut manifest =
            serde_json::from_slice(&tree.file(&repo, HEADER, MANIFEST).unwrap()).unwrap();
        let keys = Keys::unlock(
            &mut manifest,
            Zeroizing::new(pass.into()),
            tree.parent.map(|p| p.to_string()).as_deref(),
        )
        .unwrap();
        (keys, tree.files(&repo, HEADER, MIB).unwrap())
    };
    let note = |id: &str, text: &str| Edit::put("notes", json!({"id":id,"text":text}));
    v.db()
        .apply(
            v.db().view().revision(),
            vec![note("a", "first"), note("b", "second")],
        )
        .unwrap();
    let (old, before) = snapshot(v.save().unwrap(), "old");
    let (new, after) = snapshot(v.change_password("new".into()).unwrap(), "new");
    assert_eq!(old.vault, new.vault);
    assert_ne!(old.salt, new.salt);
    assert_ne!(old.sealed_key, new.sealed_key);
    assert_eq!(after.len(), 2);
    for (name, bytes) in &after {
        assert_ne!(&before[name], bytes);
        let row: Value = serde_json::from_slice(bytes).unwrap();
        let raw = unpack(row["body"].as_str().unwrap()).unwrap();
        let aad = new.row_aad(1, "notes", row["id"].as_str().unwrap());
        assert!(decrypt(&new.key, &raw, &aad).is_ok());
        assert!(decrypt(&old.key, &raw, &aad).is_err());
    }
    v.db()
        .apply(v.db().view().revision(), vec![note("a", "later")])
        .unwrap();
    let (saved, later) = snapshot(v.save().unwrap(), "new");
    assert_eq!(saved.sealed_key, new.sealed_key);
    assert_eq!(later.len(), 2);
    let a = files::path("notes", bucket("a"));
    let b = files::path("notes", bucket("b"));
    assert_ne!(after[&a], later[&a]);
    assert_eq!(after[&b], later[&b]);
    let reopened = Vault::open(&path, notes(), Options::password("new".into())).unwrap();
    let rows = reopened.db().view().collection("notes").unwrap();
    for (id, text) in [("a", "later"), ("b", "second")] {
        assert_eq!(rows.get(id).unwrap(), Some(json!({"id":id,"text":text})));
    }
}
