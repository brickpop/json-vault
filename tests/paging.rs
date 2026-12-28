use json_vault::{Database, DbSchema, Document, Edit, Error, Limits, Model, Type};
use serde::Deserialize;
use serde_json::json;

fn schema() -> DbSchema {
    DbSchema::new(1)
        .add_model(
            Model::closed("items")
                .primary_key("id", Type::Text)
                .required("group", Type::Text)
                .index("group"),
        )
        .build()
        .unwrap()
}

fn row(id: &str, group: &str) -> Document {
    json!({"id":id,"group":group})
}

fn database() -> Database {
    Database::memory(
        schema(),
        vec![
            ("items", row("e", "y")),
            ("items", row("d", "x")),
            ("items", row("c", "y")),
            ("items", row("b", "x")),
            ("items", row("a", "x")),
        ],
    )
    .unwrap()
}

fn ids(rows: Vec<Document>) -> Vec<String> {
    rows.into_iter()
        .map(|row| row["id"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn list_and_page_in_id_order() -> Result<(), Error> {
    let db = database();
    let items = db.view().collection("items")?;
    assert_eq!(ids(items.find().collect()?), ["a", "b", "c", "d", "e"]);
    assert_eq!(ids(items.find().iter()?.skip(2).collect()), ["c", "d", "e"]);
    assert_eq!(ids(items.find().after("b").collect()?), ["c", "d", "e"]);
    assert_eq!(ids(items.find().iter()?.take(2).collect()), ["a", "b"]);
    assert_eq!(
        ids(items.find().iter()?.skip(100).collect()),
        Vec::<String>::new()
    );
    assert!(items.find().after("e").collect()?.is_empty());
    assert!(items.find().iter()?.take(0).collect::<Vec<_>>().is_empty());
    assert!(
        items
            .find()
            .where_eq("group", "missing")
            .collect()?
            .is_empty()
    );
    let combined = items.find().where_eq("group", "x").after("a").iter()?;
    assert_eq!(ids(combined.skip(1).take(1).collect()), ["d"]);
    assert_eq!(ids(items.find().after("bb").collect()?), ["c", "d", "e"]);
    Ok(())
}

#[test]
fn cursor_count_and_exhaustion() -> Result<(), Error> {
    let db = database();
    let items = db.collection("items")?;
    assert_eq!(items.find().iter()?.count(), 5);
    assert_eq!(items.find().after("b").iter()?.count(), 3);
    let mut cursor = items.find().iter()?;
    assert_eq!(cursor.next().unwrap()["id"], "a");
    assert_eq!(cursor.count(), 4);
    let mut cursor = items.find().iter()?;
    assert!(cursor.nth(100).is_none());
    assert!(cursor.next().is_none());
    assert_eq!(cursor.count(), 0);
    Ok(())
}

#[derive(Deserialize)]
struct Item {
    id: String,
}

#[test]
fn a_deleted_cursor_and_typed_page() -> Result<(), Error> {
    let db = database();
    db.apply(db.view().revision(), vec![Edit::delete("items", "c")])?;
    let items = db.collection("items")?;
    assert_eq!(ids(items.find().after("c").collect()?), ["d", "e"]);
    let page: Vec<Item> = items
        .find()
        .after("c")
        .iter()?
        .take(1)
        .map(|row| serde_json::from_value(row).unwrap())
        .collect();
    assert_eq!(
        page.into_iter().map(|row| row.id).collect::<Vec<_>>(),
        ["d"]
    );
    let typed: Vec<Item> = items.find().after("c").collect_as()?;
    assert_eq!(
        typed.into_iter().map(|row| row.id).collect::<Vec<_>>(),
        ["d", "e"]
    );
    Ok(())
}

#[test]
fn invalid_bounds_and_repeated_options_are_refused() -> Result<(), Error> {
    let db = database();
    let items = db.collection("items")?;
    assert!(matches!(
        items.find().after("").iter(),
        Err(Error::InvalidBound)
    ));
    assert!(matches!(
        items.find().after(&"x".repeat(257)).iter(),
        Err(Error::LimitExceeded)
    ));
    assert!(matches!(
        items.find().after(&"x".repeat(257)).after("a").iter(),
        Err(Error::LimitExceeded)
    ));
    assert!(matches!(
        items.find().where_eq("missing", "x").iter(),
        Err(Error::UnsupportedQuery)
    ));
    assert!(matches!(
        items.find().after("a").after("b").collect(),
        Err(Error::UnsupportedQuery)
    ));
    for query in [items.find(), items.find().where_eq("group", "x").after("a")] {
        assert!(matches!(
            query.update_many(|_| panic!("paging ran a write callback")),
            Err(Error::UnsupportedQuery)
        ));
    }
    Ok(())
}

#[test]
fn bounded_collect_refuses_a_whole_oversized_result() -> Result<(), Error> {
    let rows = [row("a", "x"), row("b", "x"), row("c", "x")];
    let one_row_bytes = serde_json::to_string(&rows[0]).unwrap().len();
    let db = Database::memory_with_limits(
        schema(),
        rows.into_iter().map(|row| ("items", row)).collect(),
        Limits::default()
            .max_matches(2)
            .max_selection_bytes(one_row_bytes),
    )?;
    let items = db.collection("items")?;
    assert!(matches!(items.find().collect(), Err(Error::LimitExceeded)));
    assert!(matches!(
        items.find().where_eq("group", "x").collect(),
        Err(Error::LimitExceeded)
    ));
    assert_eq!(ids(items.find().iter()?.take(1).collect()), ["a"]);
    assert_eq!(
        ids(items.find().after("a").iter()?.skip(1).take(1).collect()),
        ["c"]
    );

    let db = Database::memory_with_limits(
        schema(),
        [row("a", "x"), row("b", "x"), row("c", "x")]
            .into_iter()
            .map(|row| ("items", row))
            .collect(),
        Limits::default().max_matches(2),
    )?;
    let items = db.collection("items")?;
    assert!(matches!(items.find().collect(), Err(Error::LimitExceeded)));
    assert_eq!(
        ids(items
            .find()
            .where_eq("group", "x")
            .iter()?
            .take(2)
            .collect()),
        ["a", "b"]
    );
    Ok(())
}

#[test]
fn held_cursor_keeps_its_snapshot_during_an_edit() -> Result<(), Error> {
    let db = database();
    let cursor = db
        .collection("items")?
        .find()
        .where_eq("group", "x")
        .iter()?;
    db.apply(
        db.view().revision(),
        vec![Edit::put("items", row("b", "y"))],
    )?;
    assert_eq!(ids(cursor.collect()), ["a", "b", "d"]);
    assert_eq!(
        ids(db
            .collection("items")?
            .find()
            .where_eq("group", "x")
            .collect()?),
        ["a", "d"]
    );
    Ok(())
}
