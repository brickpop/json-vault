mod replay_flow;
mod snapshot_flow;
#[cfg(all(target_os = "linux", feature = "local-git", feature = "client-codec"))]
mod store_flow;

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
