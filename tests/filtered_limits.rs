mod selection;

use json_vault::{Database, DbSchema, Document, Error, Limits, Model, Type, View};
use selection::{item, selection_db};
use serde_json::json;

fn unchanged(db: &Database, before: &View, expected: &Document) -> Result<(), Error> {
    let id = expected["id"].as_str().unwrap();
    for view in [before, &db.view()] {
        assert!(view.revision() == before.revision());
        let items = view.collection("items")?;
        assert!(items.get(id)?.as_ref() == Some(expected));
        let hits = items.find().where_eq("code", id).collect()?;
        assert!(hits.as_slice() == std::slice::from_ref(expected));
    }
    Ok(())
}

#[test]
fn one_transformed_document_has_its_own_byte_limit() -> Result<(), Error> {
    let original = item(1, "m");
    let padding = (1 << 20) - original.to_string().len();
    let db = selection_db(vec![original.clone()])?;
    let before = db.view();
    let items = db.view().collection("items")?;
    let resize = |bytes| {
        db.update_many(items.find().where_eq("group", "m"), |row| {
            row["note"] = Document::String("x".repeat(bytes));
            Ok(())
        })
    };
    assert!(matches!(resize(padding + 1), Err(Error::LimitExceeded)));
    unchanged(&db, &before, &original)?;
    let accepted = resize(padding)?;
    assert!(accepted.changed == 1 && accepted.revision != before.revision());
    let saved = db
        .view()
        .collection("items")?
        .get("00001")?
        .ok_or(Error::Missing)?;
    assert!(saved.to_string().len() == 1 << 20);
    assert!(
        db.view()
            .collection("items")?
            .find()
            .where_eq("group", "m")
            .collect()?
            == [saved]
    );
    Ok(())
}

#[test]
fn memory_refusal_stops_before_requesting_later_callback_rows() -> Result<(), Error> {
    let schema = DbSchema::new(1)
        .add_model(
            Model::closed("items")
                .primary_key("id", Type::Text)
                .required("group", Type::Text)
                .index("group")
                .required(
                    "body",
                    Type::array(Type::closed_object().required("a", Type::Integer)),
                ),
        )
        .build()?;
    let rows = (0..4)
        .map(|n| {
            (
                "items",
                json!({"id": n.to_string(), "group":"x", "body":[]}),
            )
        })
        .collect();
    let db =
        Database::memory_with_limits(schema, rows, Limits::default().max_memory_bytes(20_000))?;
    let before = db.view();
    let query = before.collection("items")?.find().where_eq("group", "x");
    let mut calls = 0;
    assert!(matches!(
        db.update_many(query, |row| {
            calls += 1;
            row["body"] = json!(vec![json!({"a":0}); 20]);
            Ok(())
        }),
        Err(Error::LimitExceeded)
    ));
    assert_eq!(calls, 2);
    assert_eq!(db.view().revision(), before.revision());
    assert_eq!(
        db.view().collection("items")?.get("0")?.unwrap()["body"],
        json!([])
    );
    Ok(())
}
