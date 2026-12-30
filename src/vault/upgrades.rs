use super::*;
use crate::{Model, Type};
use serde_json::json;

fn options(encrypted: bool) -> Options {
    if encrypted {
        Options::password("test".into())
    } else {
        Options::plain()
    }
}
fn original() -> crate::Builder {
    DbSchema::new(1)
        .add_model(
            Model::closed("old")
                .primary_key("key", Type::Text)
                .required("v", Type::Text)
                .index("v")
                .required("text", Type::Text),
        )
        .add_model(Model::closed("gone").primary_key("id", Type::Text))
}
fn old() -> DbSchema {
    original().build().unwrap()
}
fn second() -> Model {
    Model::closed("items")
        .primary_key("id", Type::Text)
        .required("flag", Type::Boolean)
        .required("date", Type::Date)
        .required("num", Type::Integer)
        .required("amount", Type::Decimal)
        .required("list", Type::array(Type::Text))
        .required(
            "object",
            Type::closed_object().required("flag", Type::Boolean),
        )
        .index("date")
}
fn convert(row: &mut crate::Document) -> Result<(), Error> {
    assert_eq!(
        row,
        &json!({"id":"a","flag":"yes","text":"old","num":0,"amount":"0","list":[],"object":{"flag":false}})
    );
    row["flag"] = json!(true);
    row["date"] = json!("2026-01-01");
    Ok(())
}
fn newer(version: u32) -> DbSchema {
    let v1 = old();
    let b = {
        DbSchema::from(&v1)
            .version(2)
            .change_model("items", |m| {
                m.drop_field("text")
                    .drop_index("flag")
                    .change_type("flag", Type::Boolean)
                    .index("date")
                    .required("date", Type::Date)
                    .required("num", Type::Integer)
                    .required("amount", Type::Decimal)
                    .required("list", Type::array(Type::Text))
                    .required(
                        "object",
                        Type::closed_object().required("flag", Type::Boolean),
                    )
            })
            .rename_field("items", "key", "id")
            .rename_field("items", "v", "flag")
            .rename_model("old", "items")
            .drop_model("gone")
            .change_rows("items", convert)
            .build()
            .unwrap()
    };
    if version == 2 {
        return b;
    }
    DbSchema::from(&b)
        .version(3)
        .add_model(Model::closed("gone").primary_key("id", Type::Text))
        .change_model("items", |m| m.required("text", Type::Text))
        .change_rows("items", |row| {
            assert_eq!(row["text"], "");
            assert_eq!(row["flag"], true);
            row["flag"] = json!(false);
            Ok(())
        })
        .build()
        .unwrap()
}
#[test]
fn upgrade_direct_and_through_intermediate() {
    for encrypted in [false, true] {
        for through in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("vault");
            let v = Vault::create(&path, old(), options(encrypted), ObjectFormat::Sha256).unwrap();
            v.db()
                .apply(
                    v.db().view().revision(),
                    vec![
                        Edit::put("old", json!({"key":"a","v":"yes","text":"old"})),
                        Edit::put("gone", json!({"id":"x"})),
                    ],
                )
                .unwrap();
            let mut head = v.save().unwrap();
            drop(v);
            if through {
                head = Vault::open(&path, newer(2), options(encrypted))
                    .unwrap()
                    .save()
                    .unwrap();
            }
            let v = Vault::open(&path, newer(3), options(encrypted)).unwrap();
            assert!(v.changes().is_empty());
            assert!(!v.has_changes());
            assert_eq!(v.head(), head);
            let saved = v.save().unwrap();
            assert_ne!(saved, head);
            assert_eq!(v.save(), Ok(saved));
            let short = DbSchema::new(3)
                .add_model(second().required("text", Type::Text))
                .add_model(Model::closed("gone").primary_key("id", Type::Text))
                .build()
                .unwrap();
            assert!(matches!(
                Vault::open(&path, short, options(encrypted)),
                Err(Schema(Error::Schema))
            ));
            let fresh = Vault::open(&path, newer(3), options(encrypted)).unwrap();
            assert_eq!(fresh.head(), saved);
            assert_eq!(
                fresh
                    .db()
                    .view()
                    .collection("items")
                    .unwrap()
                    .get("a")
                    .unwrap(),
                Some(
                    json!({"id":"a","flag":false,"date":"2026-01-01","amount":"0","num":0,"list":[],"text":"","object":{"flag":false}})
                )
            );
            assert!(
                fresh
                    .db()
                    .view()
                    .collection("gone")
                    .unwrap()
                    .get("x")
                    .unwrap()
                    .is_none()
            );
            assert!(matches!(
                Vault::open(&path, old(), options(encrypted)),
                Err(VaultError::NewerVault)
            ));
            assert_eq!(
                Vault::open(&path, newer(3), options(encrypted))
                    .unwrap()
                    .head(),
                saved
            );
        }
    }
}
#[test]
fn upgrade_references() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault");
    let v1 = old();
    let v2 = DbSchema::from(&v1)
        .version(2)
        .change_model("old", |m| {
            m.change_type("text", Type::reference("gone"))
                .required("parent", Type::reference("old"))
        })
        .change_rows("old", |row| {
            row["parent"] = row["key"].clone();
            Ok(())
        })
        .build()
        .unwrap();
    let v = Vault::create(&path, v1, Options::plain(), ObjectFormat::Sha256).unwrap();
    v.db()
        .apply(
            v.db().view().revision(),
            vec![
                Edit::put("gone", json!({"id":"x"})),
                Edit::put("old", json!({"key":"a","text":"x","v":"keep"})),
            ],
        )
        .unwrap();
    v.save().unwrap();
    let upgraded = Vault::open(&path, v2.clone(), Options::plain()).unwrap();
    let expected = json!({"key":"a","text":"x","parent":"a","v":"keep"});
    let read = |v: &Vault| {
        v.db()
            .view()
            .collection("old")
            .unwrap()
            .get("a")
            .unwrap()
            .unwrap()
    };
    assert_eq!(read(&upgraded), expected);
    let head = upgraded.save().unwrap();
    let fresh = Vault::open(&path, v2, Options::plain()).unwrap();
    assert_eq!(fresh.head(), head);
    assert_eq!(read(&fresh), expected);
    for field in ["text", "parent"] {
        let mut row = expected.clone();
        row[field] = json!("missing");
        assert!(matches!(
            fresh
                .db()
                .apply(fresh.db().view().revision(), vec![Edit::put("old", row)]),
            Err(Error::Reference)
        ));
    }
}

#[test]
fn refusal_leaves_previous_head() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("v");
    let v = Vault::create(&p, old(), Options::plain(), ObjectFormat::Sha256).unwrap();
    v.db()
        .apply(
            v.db().view().revision(),
            vec![
                Edit::put("old", json!({"key":"a","v":"yes","text":"old"})),
                Edit::put("old", json!({"key":"b","v":"unknown","text":"old"})),
                Edit::put("gone", json!({"id":"x"})),
            ],
        )
        .unwrap();
    let head = v.save().unwrap();
    let v1 = old();
    let open = |b: DbSchema| Vault::open(&p, b, Options::plain());
    let start = |n| DbSchema::new(n).add_model(second());
    assert!(matches!(
        open(start(2).build().unwrap()),
        Err(VaultError::OlderVault)
    ));
    assert!(matches!(
        open(
            DbSchema::from(&start(1).build().unwrap())
                .version(2)
                .build()
                .unwrap()
        ),
        Err(Schema(Error::Schema))
    ));
    assert!(matches!(
        open(
            DbSchema::from(&v1)
                .version(2)
                .change_rows("old", |r| if r["v"] == "yes" {
                    Ok(())
                } else {
                    Err(Error::Callback("unknown"))
                })
                .build()
                .unwrap()
        ),
        Err(Schema(Error::Callback("unknown")))
    ));
    for field in ["key", "date", "v", "parent"] {
        let b = DbSchema::from(&v1)
            .version(2)
            .change_model("old", |m| {
                m.required("date", Type::Date)
                    .required("parent", Type::reference("old"))
            })
            .change_rows("old", |r| {
                assert!(r.get("date").is_none());
                r["date"] = json!("2026-01-01");
                r["parent"] = json!("a");
                Ok(())
            })
            .change_rows("old", move |r| {
                if r["key"] == "b" {
                    match field {
                        "key" => r["key"] = json!("new"),
                        "date" => {
                            r.as_object_mut().unwrap().remove("date");
                        }
                        "parent" => r["parent"] = json!("missing"),
                        _ => r["v"] = json!("x".repeat(1 << 20)),
                    }
                }
                Ok(())
            })
            .build()
            .unwrap();
        let b = DbSchema::from(&b)
            .version(3)
            .change_rows("old", |_| panic!("invalid intermediate version"));
        let e = open(b.build().unwrap()).err().unwrap();
        assert_eq!(
            e,
            match field {
                "v" => VaultError::Limits,
                "parent" => Schema(Error::Reference),
                _ => Schema(Error::Document),
            }
        );
    }
    assert_eq!(
        Vault::open(&p, old(), Options::plain()).unwrap().head(),
        head
    );
    for through in [true, false] {
        let b = DbSchema::from(&v1)
            .version(2)
            .change_model("old", |m| m.change_type("text", Type::reference("gone")))
            .change_rows("old", |_| Ok(()));
        let b = if through {
            b
        } else {
            DbSchema::from(&b.build().unwrap())
                .version(3)
                .change_model("old", |m| m.drop_field("text"))
                .change_rows("old", |_| panic!("missing reference"))
        };
        assert!(matches!(
            open(b.build().unwrap()),
            Err(Schema(Error::Reference))
        ));
    }
    let second_path = dir.path().join("two");
    let second_head = Vault::create(
        &second_path,
        newer(2),
        Options::plain(),
        ObjectFormat::Sha256,
    )
    .unwrap()
    .head();
    assert!(matches!(
        Vault::open(
            &second_path,
            DbSchema::from(&v1).version(3).build().unwrap(),
            Options::plain()
        ),
        Err(VaultError::OlderVault)
    ));
    assert_eq!(
        Vault::open(&second_path, newer(2), Options::plain())
            .unwrap()
            .head(),
        second_head
    );
}

#[test]
fn invalid_versions() {
    let v1 = old();
    let linked = DbSchema::from(&v1)
        .version(2)
        .change_model("old", |m| m.change_type("text", Type::reference("gone")))
        .change_rows("old", |_| Ok(()))
        .build()
        .unwrap();
    let gone = || Model::closed("gone").primary_key("id", Type::Text);
    for b in [
        DbSchema::from(&v1).version(2).add_model(gone()).build(),
        DbSchema::from(&v1)
            .version(2)
            .drop_model("gone")
            .add_model(gone())
            .build(),
        DbSchema::from(&v1)
            .version(2)
            .rename_model("old", "items")
            .change_model("old", |m| m.drop_field("text"))
            .build(),
        DbSchema::from(&linked)
            .version(3)
            .change_model("old", |m| m.change_type("text", Type::reference("old")))
            .build(),
        DbSchema::from(&v1)
            .version(2)
            .add_model(second())
            .add_model(second())
            .build(),
        DbSchema::from(&v1)
            .version(2)
            .change_model("old", |m| m.required("text", Type::reference("gone")))
            .change_rows("old", |_| Ok(()))
            .build(),
        DbSchema::from(&v1)
            .version(2)
            .rename_model("old", "a")
            .change_rows("old", |_| Ok(()))
            .build(),
        DbSchema::from(&v1)
            .version(2)
            .rename_model("old", "a")
            .rename_field("old", "v", "flag")
            .build(),
        DbSchema::from(&v1)
            .version(2)
            .rename_field("old", "text", "label")
            .change_model("old", |m| m.drop_field("text"))
            .build(),
        DbSchema::from(&v1)
            .version(2)
            .change_model("old", |m| m.index("v"))
            .build(),
        DbSchema::from(&v1)
            .version(2)
            .change_model("old", |m| m.drop_index("text"))
            .build(),
        DbSchema::from(&v1)
            .version(2)
            .change_model("old", |m| {
                m.required("obj", Type::closed_object().required("date", Type::Date))
            })
            .build(),
        {
            let v2 = DbSchema::from(&v1)
                .version(2)
                .change_model("old", |m| m.required("list", Type::array(Type::Text)))
                .build()
                .unwrap();
            DbSchema::from(&v2)
                .version(3)
                .change_model("old", |m| m.change_type("list", Type::array(Type::Integer)))
        }
        .build(),
        DbSchema::from(&v1)
            .version(2)
            .change_model("old", |m| m.index("text").drop_field("text"))
            .build(),
        DbSchema::from(&v1).version(1).build(),
        DbSchema::from(&v1).version(2).drop_model("missing").build(),
        DbSchema::from(&v1)
            .version(2)
            .rename_model("old", "gone")
            .drop_model("gone")
            .build(),
        DbSchema::from(&v1)
            .version(2)
            .rename_model("old", "new")
            .add_model(Model::closed("old").primary_key("id", Type::Text))
            .build(),
        DbSchema::from(&v1)
            .version(2)
            .rename_field("old", "v", "new")
            .change_model("old", |m| m.required("v", Type::Text))
            .build(),
        DbSchema::from(&v1)
            .version(2)
            .change_model("old", |m| m.drop_field("text").required("text", Type::Text))
            .build(),
        DbSchema::from(&v1)
            .version(2)
            .change_model("old", |m| m.required("date", Type::Date))
            .build(),
        DbSchema::from(&v1)
            .version(2)
            .change_model("old", |m| m.required("p", Type::reference("old")))
            .build(),
        DbSchema::from(&v1)
            .version(2)
            .change_model("old", |m| m.change_type("text", Type::reference("old")))
            .build(),
        DbSchema::from(&v1)
            .version(2)
            .change_model("old", |m| m.change_type("text", Type::Boolean))
            .build(),
        DbSchema::from(&v1)
            .version(2)
            .change_model("old", |m| m.drop_field("key"))
            .build(),
        DbSchema::from(&v1)
            .version(2)
            .change_model("old", |m| m.change_type("key", Type::Integer))
            .change_rows("old", |_| Ok(()))
            .build(),
        DbSchema::from(&v1)
            .version(2)
            .change_rows("missing", |_| Ok(()))
            .build(),
        DbSchema::from(&v1)
            .version(2)
            .change_model("old", |m| m.required("text", Type::Text))
            .build(),
        DbSchema::from(&v1)
            .version(2)
            .add_model(Model::closed("old").primary_key("id", Type::Text))
            .build(),
        DbSchema::from(&linked)
            .version(3)
            .drop_model("gone")
            .build(),
    ] {
        assert!(matches!(b, Err(Error::Schema)))
    }
}

#[test]
fn renames_preserve_indexes_and_references() {
    let v1 = DbSchema::new(1)
        .add_model(
            Model::closed("a")
                .primary_key("id", Type::Text)
                .required("parent", Type::reference("a"))
                .index("parent"),
        )
        .build()
        .unwrap();
    let schema = DbSchema::from(&v1)
        .version(2)
        .rename_model("a", "b")
        .rename_field("b", "parent", "p")
        .build()
        .unwrap();
    let db = crate::Database::memory(schema, vec![("b", json!({"id":"x","p":"x"}))]).unwrap();
    let table = &db.view().0.tables["b"];
    assert!(matches!(&table.model.fields()["p"].kind,crate::schema::Kind::Reference(t) if t=="b"));
    assert!(table.model.indexes.contains("p"));
}

#[test]
fn shared_history_and_fingerprint() {
    let model = |name, key| Model::closed(name).primary_key(key, Type::Text);
    let first = DbSchema::new(1)
        .add_model(model("a", "id"))
        .build()
        .unwrap();
    let v2 = DbSchema::from(&first)
        .version(2)
        .rename_model("a", "b")
        .rename_field("b", "id", "key")
        .change_rows("b", |_| Ok(()))
        .build()
        .unwrap();
    let reordered = DbSchema::from(&first)
        .version(2)
        .change_rows("b", |_| Ok(()))
        .rename_field("b", "id", "key")
        .rename_model("a", "b")
        .build()
        .unwrap();
    assert_eq!(reordered.binding, v2.binding);
    let third = |s: &DbSchema| DbSchema::from(s).version(3).build().unwrap();
    let v3 = third(&v2);
    // Node crypto.createHash("sha256") over compact JSON arrays, including each prior hex digest.
    assert_eq!(
        v3.binding,
        "f00e7f27b46612d4962bad4c88132fa975cad0c7b81b7b6b786bd6fccb31901b"
    );
    let no_conversion = DbSchema::from(&first)
        .version(2)
        .rename_model("a", "b")
        .rename_field("b", "id", "key")
        .build()
        .unwrap();
    let different = DbSchema::from(&first)
        .version(2)
        .drop_model("a")
        .add_model(model("b", "key"))
        .build()
        .unwrap();
    let indexed = DbSchema::new(1)
        .add_model(model("a", "id").index("id"))
        .build()
        .unwrap();
    let changed = DbSchema::from(&indexed)
        .version(2)
        .rename_model("a", "b")
        .rename_field("b", "id", "key")
        .change_model("b", |m| m.drop_index("key"))
        .change_rows("b", |_| Ok(()))
        .build()
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    for n in [2, 3] {
        let chain = |s: &DbSchema| if n == 2 { s.clone() } else { third(s) };
        let p = dir.path().join(n.to_string());
        let h = Vault::create(&p, chain(&v2), Options::plain(), ObjectFormat::Sha256)
            .unwrap()
            .head();
        for incompatible in [&changed, &no_conversion, &different] {
            assert!(matches!(
                Vault::open(&p, chain(incompatible), Options::plain()),
                Err(Schema(Error::Schema))
            ));
        }
        assert_eq!(
            Vault::open(&p, chain(&reordered), Options::plain())
                .unwrap()
                .head(),
            h
        );
        Vault::open(&p, v3.clone(), Options::plain()).unwrap();
        // Keep both models and callback presence fixed while changing renames.
        let other = dir.path().join(format!("without-{n}"));
        let head = Vault::create(
            &other,
            chain(&no_conversion),
            Options::plain(),
            ObjectFormat::Sha256,
        )
        .unwrap()
        .head();
        for changed in [&different, &v2] {
            assert!(matches!(
                Vault::open(&other, chain(changed), Options::plain()),
                Err(Schema(Error::Schema))
            ));
        }
        assert_eq!(
            Vault::open(&other, chain(&no_conversion), Options::plain())
                .unwrap()
                .head(),
            head
        );
    }
}

#[test]
fn password_change_commits_pending_upgrade_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v");
    let v = Vault::create(&path, old(), options(true), ObjectFormat::Sha256).unwrap();
    v.db()
        .apply(
            v.db().view().revision(),
            vec![Edit::put("old", json!({"key":"a","v":"yes","text":"old"}))],
        )
        .unwrap();
    let prior = v.save().unwrap();
    let v = Vault::open(&path, newer(2), options(true)).unwrap();
    let next = v.change_password("new".into()).unwrap();
    let (repo, head) = open_repo(&path).unwrap();
    assert_eq!(head, next);
    assert_eq!(git::snapshot(&repo, head).unwrap().parent, Some(prior));
    let fresh = Vault::open(&path, newer(2), Options::password("new".into())).unwrap();
    assert_eq!(
        fresh
            .db()
            .view()
            .collection("items")
            .unwrap()
            .get("a")
            .unwrap()
            .unwrap()["flag"],
        true
    );
    assert_eq!(fresh.save(), Ok(next));
    assert_eq!(v.save(), Ok(next));
}

#[test]
fn nested_counts_match_reopened_vault() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault");
    let schema = DbSchema::new(1)
        .add_model(
            Model::closed("nodes")
                .primary_key("id", Type::Text)
                .required("label", Type::Text)
                .index("label")
                .required("token", Type::Text)
                .unique("token")
                .required("links", Type::array(Type::reference("nodes"))),
        )
        .build()
        .unwrap();
    let vault = Vault::create(
        &path,
        schema.clone(),
        Options::plain(),
        ObjectFormat::Sha256,
    )
    .unwrap();
    let db = vault.db();
    let mut seed = 17u32;
    let mut next = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed >> 16) % 8
    };
    let row = |i: u32, label: u32, links: Vec<String>| {
        Edit::put(
            "nodes",
            json!({"id":i.to_string(),"label":label.to_string(),"token":format!("{i}-{label}"),"links":links}),
        )
    };
    db.apply(
        db.view().revision(),
        (0..8).map(|i| row(i, i, vec![])).collect(),
    )
    .unwrap();
    let before = db.view();
    assert_eq!(
        db.apply(
            before.revision(),
            vec![Edit::update("nodes", "0", json!({"token":"1-1"}))]
        )
        .err(),
        Some(Error::Unique)
    );
    assert_eq!(before.revision(), db.view().revision());
    let check = |edits| {
        db.apply(db.view().revision(), edits).unwrap();
        vault.save().unwrap();
        let fresh = Vault::open(&path, schema.clone(), Options::plain()).unwrap();
        let live = db.view();
        let reopened = fresh.db().view();
        let a = &live.0.tables["nodes"];
        let b = &reopened.0.tables["nodes"];
        assert_eq!(a.incoming, b.incoming);
        assert_eq!(a.indexes, b.indexes);
    };
    let refuse = |edit| {
        let before = db.view();
        assert!(matches!(
            db.apply(before.revision(), vec![edit]),
            Err(Error::Reference)
        ));
        let after = db.view();
        assert_eq!(before.revision(), after.revision());
        assert_eq!(
            before.0.tables["nodes"].incoming,
            after.0.tables["nodes"].incoming
        );
    };
    for round in 0..32 {
        let links = (0..next()).map(|_| next().to_string()).collect();
        check(vec![row(next(), next(), links)]);
        // Only this source can point to the temporary ninth node.
        let source = next();
        let own = source.to_string();
        check(vec![
            row(8, next(), vec![]),
            row(source, next(), vec![own.clone(), "8".into(), "8".into()]),
        ]);
        check(vec![row(source, next(), vec![own.clone(), "8".into()])]);
        refuse(row(source, next(), vec!["missing".into()]));
        refuse(Edit::delete("nodes", "8"));
        let mut edits = vec![row(source, next(), vec![own]), Edit::delete("nodes", "8")];
        if round % 2 == 0 {
            edits.reverse();
        }
        check(edits);
    }
}

#[test]
fn unique_each_version_requires_repair() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault");
    let first = old();
    let second = DbSchema::from(&first)
        .version(2)
        .change_model("old", |m| m.unique("v"))
        .build()
        .unwrap();
    let third = DbSchema::from(&second)
        .version(3)
        .change_model("old", |m| m.drop_unique("v"))
        .build()
        .unwrap();
    let v = Vault::create(&path, first.clone(), Options::plain(), ObjectFormat::Sha256).unwrap();
    let put = |id: &str, value: &str| Edit::put("old", json!({"key":id,"text":"x","v":value}));
    v.db()
        .apply(
            v.db().view().revision(),
            vec![put("a", "duplicate"), put("b", "duplicate")],
        )
        .unwrap();
    let head = v.save().unwrap();
    drop(v);
    for schema in [second, third.clone()] {
        assert!(matches!(
            Vault::open(&path, schema, Options::plain()),
            Err(VaultError::Schema(Error::Unique))
        ));
    }
    let repair = Vault::open(&path, first, Options::plain()).unwrap();
    assert_eq!(repair.head(), head);
    repair
        .db()
        .apply(repair.db().view().revision(), vec![put("b", "fixed")])
        .unwrap();
    repair.save().unwrap();
    let v = Vault::open(&path, third, Options::plain()).unwrap();
    v.db()
        .apply(v.db().view().revision(), vec![put("b", "duplicate")])
        .unwrap();
}
