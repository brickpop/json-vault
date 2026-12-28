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
            db.apply(
                db.view().revision(),
                vec![Edit::replace("items", "a", row(bad))]
            ),
            Err(Error::Document)
        ));
        db.apply(
            db.view().revision(),
            vec![Edit::replace("items", "a", row(second.clone()))],
        )
        .unwrap();
        assert_eq!(
            db.collection("items").unwrap().get("a").unwrap(),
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
            db.collection("items")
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
fn rejects_deep_values_without_recursive_cleanup() {
    let mut row = json!({"id":"a"});
    row["v"] = deep();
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
        .add_model(model().required_reference("parent", "a"))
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

fn deep() -> Document {
    (0..20_000).fold(Document::Null, |v, _| Document::Array(vec![v]))
}

#[test]
fn invalid_first_row_with_deep_tail() {
    let rows = vec![("items", Document::Null), ("items", deep())];
    assert!(matches!(
        Database::memory(schema(Type::Text).unwrap(), rows),
        Err(Error::Document)
    ));
}

#[test]
fn duplicate_with_deep_tail() {
    let row = ("items", json!({"id":"a","v":"ok"}));
    let rows = vec![row.clone(), row, ("items", deep())];
    assert!(matches!(
        Database::memory(schema(Type::Text).unwrap(), rows),
        Err(Error::Duplicate)
    ));
}

#[test]
fn oversized_id_before_deep_tail() {
    let rows = vec![
        ("items", json!({"id":"a","v":"ok"})),
        ("items", json!({"id":"x".repeat(257),"v":"ok"})),
        ("items", deep()),
    ];
    assert!(matches!(
        Database::memory(schema(Type::Text).unwrap(), rows),
        Err(Error::LimitExceeded)
    ));
}

#[test]
fn oversized_batch_with_deep_tail() {
    let mut rows = vec![("items", Document::Null); 100_000];
    rows.push(("items", deep()));
    assert!(matches!(
        Database::memory(schema(Type::Text).unwrap(), rows),
        Err(Error::LimitExceeded)
    ));
}

#[test]
fn rejects_wide_arrays_and_objects() {
    let wide_array = Document::Array(vec![Document::Null; 100_000]);
    let wide_object = Document::Object(
        (0..10_000)
            .map(|i| (i.to_string(), Document::Null))
            .collect(),
    );
    for wide in [wide_array, wide_object] {
        let mut row = json!({"id":"a"});
        row["v"] = wide;
        assert!(matches!(
            Database::memory(schema(Type::Text).unwrap(), vec![("items", row)]),
            Err(Error::Document)
        ));
    }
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
    apply(Edit::replace("items", "a", row("a", "new")), &["a", "c"]);
    apply(Edit::delete("items", "b"), &["a", "b", "c"]);
    apply(Edit::replace("items", "a", row("a", "old")), &["b", "c"]);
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
        .required_reference("parent", &"x".repeat(65));
    assert!(matches!(
        DbSchema::new(1).add_model(bad_ref).build(),
        Err(Error::LimitExceeded)
    ));
}
