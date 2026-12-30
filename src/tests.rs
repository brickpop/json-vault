use super::*;
use serde_json::json;

fn schema(field: Type) -> Result<DbSchema, Error> {
    DbSchema::new(1)
        .add_model(
            Model::closed("items")
                .primary_key("id", Type::Text)
                .required("v", field),
        )
        .build()
}

#[test]
fn scalar_types_validate_load_and_edit() {
    let cases = [
        (Type::Boolean, json!(true), json!(false), json!("true")),
        (
            Type::Date,
            json!("2024-02-29"),
            json!("2000-01-01"),
            json!("2023-02-29"),
        ),
        (Type::Decimal, json!("-12.50"), json!("0"), json!("1e3")),
    ];
    for (field, first, second, bad) in cases {
        let valid = schema(field.clone()).unwrap();
        let row = |v| json!({"id":"a","v":v});
        assert!(matches!(
            Database::memory(valid, vec![("items", row(bad.clone()))]),
            Err(Error::Document)
        ));
        let db = Database::memory(schema(field).unwrap(), vec![("items", row(first))]).unwrap();
        assert!(matches!(
            db.apply(db.view().revision(), vec![Edit::put("items", row(bad))]),
            Err(Error::Document)
        ));
        db.apply(
            db.view().revision(),
            vec![Edit::put("items", row(second.clone()))],
        )
        .unwrap();
        assert_eq!(
            db.view().collection("items").unwrap().get("a").unwrap(),
            Some(row(second))
        );
    }
    for bad in [
        "2024-00-01",
        "2024-04-31",
        "1900-02-29",
        "0000-01-01",
        "2024-1-01",
        "2024-01-01Z",
    ] {
        assert!(matches!(
            Database::memory(
                schema(Type::Date).unwrap(),
                vec![("items", json!({"id":"a","v":bad}))]
            ),
            Err(Error::Document)
        ));
    }
    for bad in [
        "", "-", "+1", ".5", "1.", "1.2.3", " 1", "007", "-0", "-0.00",
    ] {
        assert!(matches!(
            Database::memory(
                schema(Type::Decimal).unwrap(),
                vec![("items", json!({"id":"a","v":bad}))]
            ),
            Err(Error::Document)
        ));
    }
    for (field, value) in [(Type::Date, "2000-02-29"), (Type::Decimal, "-0.5")] {
        Database::memory(
            schema(field).unwrap(),
            vec![("items", json!({"id":"a","v":value}))],
        )
        .unwrap();
    }
}

#[test]
fn date_and_decimal_indexes_use_exact_strings() {
    for (field, value, other) in [
        (Type::Date, "2024-02-29", "2024-03-01"),
        (Type::Decimal, "-12.50", "-12.5"),
    ] {
        let schema = DbSchema::new(1)
            .add_model(
                Model::closed("items")
                    .primary_key("id", Type::Text)
                    .required("v", field)
                    .index("v"),
            )
            .build()
            .unwrap();
        let row = json!({"id":"a","v":value});
        let db = Database::memory(
            schema,
            vec![
                ("items", row.clone()),
                ("items", json!({"id":"b","v":other})),
            ],
        )
        .unwrap();
        assert_eq!(
            db.view()
                .collection("items")
                .unwrap()
                .find()
                .where_eq("v", value)
                .collect()
                .unwrap(),
            vec![row]
        );
    }
}

#[test]
fn rejects_bad_declarations() {
    let model = || Model::closed("m").primary_key("id", Type::Text);
    for invalid in [
        model().index("x"),
        model().index("id").index("id"),
        model().required("id", Type::Text),
        model().primary_key("k", Type::Text),
        Model::closed("m").primary_key("id", Type::Integer),
    ] {
        assert!(matches!(
            DbSchema::new(1).add_model(invalid).build(),
            Err(Error::Schema)
        ));
    }
    assert!(matches!(
        DbSchema::new(1)
            .add_model(model())
            .add_model(model())
            .build(),
        Err(Error::Schema)
    ));
}

#[test]
fn arrays_of_closed_objects() {
    let load = |v| {
        Database::memory(
            schema(Type::array(
                Type::closed_object().required("n", Type::Integer),
            ))?,
            vec![("items", json!({"id":"a","v":v}))],
        )
    };
    assert!(load(json!([{"n":i64::MIN},{"n":i64::MAX}])).is_ok());
    for v in [
        json!([{"n":1,"extra":2}]),
        json!([{"n":1.0}]),
        json!([{"n":u64::MAX}]),
    ] {
        assert!(matches!(load(v), Err(Error::Document)));
    }
}

#[test]
fn depth_and_value_count_include_root_and_id() {
    let nested = |n| (0..n).fold(Type::Text, |t, _| Type::array(t));
    assert!(schema(nested(6)).is_ok());
    assert!(matches!(schema(nested(7)), Err(Error::LimitExceeded)));
    let load = |n| {
        Database::memory(
            schema(Type::array(Type::Integer))?,
            vec![("items", json!({"id":"a","v":vec![1;n]}))],
        )
    };
    assert!(load(65533).is_ok());
    assert!(matches!(load(65534), Err(Error::LimitExceeded)));
}

#[test]
fn rejects_a_value_deeper_than_its_model() {
    let mut row = json!({"id":"a"});
    row["v"] = (0..12).fold(Document::Null, |v, _| Document::Array(vec![v]));
    assert!(matches!(
        Database::memory(schema(Type::Text).unwrap(), vec![("items", row)]),
        Err(Error::Document)
    ));
}

#[test]
fn references_and_names_are_bounded_before_use() {
    let long = "é".repeat(129);
    let model = || Model::closed("a").primary_key("id", Type::Text);
    assert!(matches!(
        DbSchema::new(1).add_model(model().index(&long)).build(),
        Err(Error::LimitExceeded)
    ));
    let db = DbSchema::new(1)
        .add_model(model().required("parent", Type::reference("a")))
        .build()
        .unwrap();
    assert!(matches!(
        Database::memory(db, vec![("a", json!({"id":"a","parent":long}))]),
        Err(Error::LimitExceeded)
    ));
}

#[test]
fn schema_node_limit_is_shared_across_models() {
    let mut db = DbSchema::new(1);
    for i in 0..16 {
        let mut model = Model::closed(&format!("m{i}")).primary_key("id", Type::Text);
        for j in 0..254 {
            model = model.required(&format!("f{j}"), Type::Text);
        }
        db = db.add_model(model);
    }
    assert!(matches!(
        db.add_model(Model::closed("more").primary_key("id", Type::Text))
            .build(),
        Err(Error::LimitExceeded)
    ));
}

#[test]
fn dirty_keys_follow_changes_against_the_baseline() {
    let row = |id, v| json!({"id":id,"v":v});
    let db = Database::memory(
        schema(Type::Text).unwrap(),
        vec![("items", row("a", "old")), ("items", row("b", "old"))],
    )
    .unwrap();
    let apply = |edit, ids: &[&str]| {
        db.apply(db.view().revision(), vec![edit]).unwrap();
        assert_eq!(
            db.view().0.dirty,
            ids.iter()
                .map(|id| ("items".into(), id.to_string()))
                .collect()
        );
    };
    apply(Edit::put("items", row("c", "new")), &["c"]);
    apply(Edit::put("items", row("a", "new")), &["a", "c"]);
    apply(Edit::delete("items", "b"), &["a", "b", "c"]);
    apply(Edit::put("items", row("a", "old")), &["b", "c"]);
    apply(Edit::put("items", row("b", "old")), &["c"]);
    apply(Edit::delete("items", "c"), &[]);
}

#[test]
fn portable_collection_names() {
    let build = |name: &str| {
        DbSchema::new(1)
            .add_model(Model::closed(name).primary_key("Field Name", Type::Text))
            .build()
    };
    for name in [
        "a",
        "0",
        "-",
        "_",
        "a-z_09",
        "con0",
        "com",
        "com10",
        "lpt01",
        "nul_",
        &"z".repeat(64),
    ] {
        assert!(build(name).is_ok(), "{name}");
    }
    for name in [
        "", "A", "aB", "é", "a b", "a.b", "a/b", "a\\b", "a\0b", "con", "prn", "aux", "nul",
    ] {
        assert!(matches!(build(name), Err(Error::Schema)), "{name:?}");
    }
    for prefix in ["com", "lpt"] {
        for digit in 0..=9 {
            assert!(matches!(
                build(&format!("{prefix}{digit}")),
                Err(Error::Schema)
            ));
        }
    }
    assert!(matches!(build(&"z".repeat(65)), Err(Error::LimitExceeded)));
    let bad_ref = Model::closed("items")
        .primary_key("id", Type::Text)
        .required("parent", Type::reference(&"x".repeat(65)));
    assert!(matches!(
        DbSchema::new(1).add_model(bad_ref).build(),
        Err(Error::LimitExceeded)
    ));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn stable_reference_fingerprints() {
    assert_eq!(
        DbSchema::new(1)
            .add_model(
                Model::closed("items")
                    .primary_key("id", Type::Text)
                    .required("v", Type::reference("items"))
            )
            .build()
            .unwrap()
            .binding,
        "66efd9034873fd0de89c4e9106dd3b29dd09198f66719303c6d549bd25a87510"
    );
    assert_eq!(
        DbSchema::new(1)
            .add_model(
                Model::closed("items")
                    .primary_key("id", Type::Text)
                    .optional("v", Type::reference("items"))
            )
            .build()
            .unwrap()
            .binding,
        "abe77eff6f0e39ab720d786db4f985daaf316d94c3a7420a3d9025f0cf1a3bd3"
    );
    assert_ne!(
        schema(Type::array(Type::reference("items")))
            .unwrap()
            .binding,
        schema(Type::array(Type::Text)).unwrap().binding
    );

    let movement = Type::closed_object().required("account", Type::reference("accounts"));
    let ledger = DbSchema::new(1)
        .add_model(Model::closed("accounts").primary_key("id", Type::Text))
        .add_model(
            Model::closed("transactions")
                .primary_key("id", Type::Text)
                .required("movements", Type::array(movement)),
        )
        .build()
        .unwrap();
    assert_eq!(
        ledger.binding,
        "fd70ad05e47640b05d3c63d3dac42e279abb9500135dc30a98584c774b808163"
    );
    let fingerprint = |target: &str| {
        DbSchema::new(1)
            .add_model(Model::closed("a").primary_key("id", Type::Text))
            .add_model(
                Model::closed("b")
                    .primary_key("id", Type::Text)
                    .required("list", Type::array(Type::reference(target))),
            )
            .build()
            .unwrap()
            .binding
    };
    assert_ne!(fingerprint("a"), fingerprint("b"));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn unique_fingerprint() {
    let model = || {
        Model::closed("a")
            .primary_key("id", Type::Text)
            .required("v", Type::Text)
    };
    let fingerprint = |m| DbSchema::new(1).add_model(m).build().unwrap().binding;
    let unique = fingerprint(model().unique("v"));
    assert_eq!(
        unique,
        "a322fe82da715355784cbdd4eef45600ab786f07ce6e2c16b8bebbb20596550b"
    );
    assert_ne!(unique, fingerprint(model()));
    assert_ne!(unique, fingerprint(model().index("v")));
}
