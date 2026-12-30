use lsondb::{Broken, Database, DbSchema, Edit, Error, Model, Type};
use serde_json::json;

fn model() -> Model {
    Model::closed("accounts")
        .primary_key("id", Type::Text)
        .optional("name", Type::Text)
        .required("links", Type::array(Type::reference("accounts")))
}
fn schema(m: Model) -> DbSchema {
    DbSchema::new(1).add_model(m).build().unwrap()
}
fn database() -> Database {
    Database::memory(schema(model().unique("name")), vec![]).unwrap()
}
fn put(id: &str, name: Option<&str>, links: &[&str]) -> Edit {
    Edit::put("accounts", json!({"id":id,"name":name,"links":links}))
}
fn group(ids: &[&str]) -> Broken {
    Broken::Unique {
        collection: "accounts".into(),
        field: "name".into(),
        ids: ids.iter().map(|s| s.to_string()).collect(),
    }
}
#[test]
fn unique_final_state() {
    let db = database();
    let apply = |batch| db.apply(db.view().revision(), batch);
    apply(vec![
        put("a", Some("Private"), &[]),
        put("b", Some("private"), &[]),
        put("c", None, &[]),
        put("d", None, &[]),
    ])
    .unwrap();
    let view = db.view();
    let clash = || vec![put("b", Some("Private"), &[])];
    let errors = view.broken(clash()).unwrap();
    assert_eq!(errors, vec![group(&["a", "b"])]);
    assert!(!format!("{errors:?}").contains("Private"));
    assert_eq!(view.with(clash()).err(), Some(Error::Unique));
    assert_eq!(apply(clash()).err(), Some(Error::Unique));
    assert_eq!(Error::Unique.to_string(), "Value already used");
    let query = || {
        db.view()
            .collection("accounts")
            .unwrap()
            .find()
            .where_eq("name", "Private")
    };
    assert_eq!(
        db.update_many(query(), |row| {
            row["name"] = json!("private");
            Ok(())
        })
        .err(),
        Some(Error::Unique)
    );
    assert_eq!(view.revision(), db.view().revision());
    assert_eq!(query().collect().unwrap()[0]["id"], "a");
    apply(vec![
        put("b", Some("Private"), &[]),
        put("a", Some("private"), &[]),
    ])
    .unwrap();
    assert_eq!(query().collect().unwrap()[0]["id"], "b");
}
#[test]
fn broken_reports_final_groups() {
    let db = database();
    db.apply(
        db.view().revision(),
        vec![put("a", Some("one"), &["b", "b"]), put("b", None, &[])],
    )
    .unwrap();
    let v = db.view();
    let edits = || {
        vec![
            Edit::delete("accounts", "b"),
            put("c", Some("one"), &[]),
            put("d", Some("two"), &[]),
            put("e", Some("two"), &[]),
        ]
    };
    assert_eq!(
        v.broken(edits()).unwrap(),
        vec![
            Broken::Reference {
                collection: "accounts".into(),
                id: "a".into(),
                target: "accounts".into(),
                missing: "b".into()
            },
            group(&["a", "c"]),
            group(&["d", "e"])
        ]
    );
    for e in [
        vec![Edit::put("accounts", json!({"id":"a"}))],
        vec![Edit::delete("unknown", "a")],
        vec![put("a", None, &[]), put("a", None, &[])],
    ] {
        assert_eq!(v.broken(e.clone()).err(), v.with(e).err());
    }
}
#[test]
fn report_stops_at_whole_groups() {
    let v = database().view();
    let rows = |n: usize| {
        (0..n)
            .map(|i| put(&i.to_string(), Some("first"), &[]))
            .collect::<Vec<_>>()
    };
    let pair = vec![put("x", Some("last"), &[]), put("y", Some("last"), &[])];
    let mut edits = rows(999);
    edits.extend(pair.clone());
    let size = |edits| match v.broken(edits).unwrap().as_slice() {
        [Broken::Unique { ids, .. }] => ids.len(),
        _ => panic!(),
    };
    assert_eq!(size(edits), 999);
    assert_eq!(v.broken(pair).unwrap(), vec![group(&["x", "y"])]);
    assert_eq!(size(rows(1001)), 1000);
}
#[test]
fn unique_index_transitions() {
    let first = schema(model().index("name"));
    let second = DbSchema::from(&first)
        .version(2)
        .change_model("accounts", |m| m.unique("name"))
        .build()
        .unwrap();
    for keep in [false, true] {
        let third = DbSchema::from(&second)
            .version(3)
            .change_model("accounts", |m| {
                let m = m.drop_unique("name");
                if keep { m.index("name") } else { m }
            })
            .build()
            .unwrap();
        let db = Database::memory(third, vec![]).unwrap();
        db.apply(
            db.view().revision(),
            vec![put("a", Some("x"), &[]), put("b", Some("x"), &[])],
        )
        .unwrap();
        assert_eq!(
            db.view()
                .collection("accounts")
                .unwrap()
                .find()
                .where_eq("name", "x")
                .collect()
                .is_ok(),
            keep
        );
    }
    for m in [
        model().unique("name").index("name"),
        model().index("name").unique("name"),
        model().unique("links"),
    ] {
        assert!(matches!(
            DbSchema::new(1).add_model(m).build(),
            Err(Error::Schema)
        ));
    }
    for add in [false, true] {
        assert!(matches!(
            DbSchema::from(&second)
                .version(3)
                .change_model("accounts", |m| if add {
                    m.index("name")
                } else {
                    m.drop_index("name")
                })
                .build(),
            Err(Error::Schema)
        ));
    }
}

#[test]
fn mixed_errors_and_reference_cap() {
    let db = database();
    let pair = || {
        vec![
            put("a", Some("private"), &[]),
            put("b", Some("private"), &[]),
        ]
    };
    let edits = |n| {
        let mut edits = pair();
        edits.extend((0..n).map(|i| put(&i.to_string(), None, &["gone", "gone"])));
        edits
    };
    let view = db.view();
    assert_eq!(view.with(edits(1)).err(), Some(Error::Reference));
    assert_eq!(
        db.apply(view.revision(), edits(1)).err(),
        Some(Error::Reference)
    );
    let rows = vec![
        ("accounts", json!({"id":"a","name":"x","links":["gone"]})),
        ("accounts", json!({"id":"b","name":"x","links":[]})),
    ];
    assert_eq!(
        Database::memory(schema(model().unique("name")), rows).err(),
        Some(Error::Reference)
    );
    for (n, count) in [(998, 999), (999, 999), (1001, 1000)] {
        let report = view.broken(edits(n)).unwrap();
        assert_eq!(report.len(), count);
        assert_eq!(
            report
                .iter()
                .filter(|b| matches!(b, Broken::Reference { .. }))
                .count(),
            n.min(1000)
        );
    }
    assert_eq!(view.broken(pair()).unwrap(), vec![group(&["a", "b"])]);
}

#[test]
fn unique_scalars_share_the_index_budget() {
    let model = || {
        Model::closed("entries")
            .primary_key("id", Type::Text)
            .required("amount", Type::Decimal)
            .unique("amount")
            .required("target", Type::reference("entries"))
            .unique("target")
    };
    let db = Database::memory(schema(model()), vec![]).unwrap();
    let entry = |id: &str, amount: &str, target: &str| {
        Edit::put("entries", json!({"id":id,"amount":amount,"target":target}))
    };
    db.apply(
        db.view().revision(),
        vec![entry("a", "1.5", "b"), entry("b", "1.50", "a")],
    )
    .unwrap();
    for edit in [entry("a", "1.50", "b"), entry("b", "1.50", "b")] {
        assert_eq!(db.view().with(vec![edit]).err(), Some(Error::Unique));
    }
    let mut full = model();
    for i in 0..14 {
        let field = format!("day{i}");
        full = full.optional(&field, Type::Date).unique(&field);
    }
    let full = schema(full);
    assert!(matches!(
        DbSchema::from(&full)
            .version(2)
            .change_model("entries", |m| m.index("id"))
            .build(),
        Err(Error::LimitExceeded)
    ));
}

#[test]
fn edit_debug_omits_documents() {
    let put = Edit::put("accounts", json!({"key":"a","id":"private"}));
    let update = Edit::update("accounts", "a", json!({"note":"private"}));
    assert_eq!(format!("{put:?}"), r#"Put { collection: "accounts" }"#);
    assert_eq!(
        format!("{update:?}"),
        r#"Update { collection: "accounts", id: "a" }"#
    );
}

#[test]
fn renamed_field_stays_unique() {
    let first = schema(model().unique("name"));
    let next = DbSchema::from(&first)
        .version(2)
        .rename_field("accounts", "name", "label")
        .build()
        .unwrap();
    let db = Database::memory(next, vec![]).unwrap();
    let entry = |id: &str| Edit::put("accounts", json!({"id":id,"label":"same","links":[]}));
    assert_eq!(
        db.apply(db.view().revision(), vec![entry("a"), entry("b")])
            .err(),
        Some(Error::Unique)
    );
}
