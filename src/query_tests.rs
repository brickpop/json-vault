use crate::{Database, DbSchema, Error, Model, Type, query::VISITS};
use serde_json::json;

fn books(count: usize, padding: usize) -> Database {
    VISITS.take();
    let model = Model::closed("books")
        .primary_key("id", Type::Text)
        .required("genre", Type::Text)
        .index("genre")
        .required("title", Type::Text)
        .required("parent", Type::reference("books"))
        .index("parent");
    let schema = DbSchema::new(1).add_model(model).build().unwrap();
    let rows = (0..count + 30)
        .rev()
        .map(|n| {
            (
                "books",
                json!({
                    "id":n.to_string(),"parent":"0","genre":if n<count {"match"} else {"other"},
                    "title":if n<count {"x".repeat(padding)} else {String::new()}
                }),
            )
        })
        .collect();
    Database::memory(schema, rows).unwrap()
}

// Exact lookups, matching IDs visited, primary reads and document copies.
fn visits(expected: [usize; 4]) {
    assert_eq!(VISITS.take(), expected);
}

#[test]
fn unsupported_filter_does_not_seek_an_index() {
    let books = books(1, 0).view().collection("books").unwrap();
    assert!(matches!(
        books.find().where_eq("title", "x").collect(),
        Err(Error::UnsupportedQuery)
    ));
    visits([0; 4]);
    for value in ["", &"a".repeat(257)] {
        assert!(
            books
                .find()
                .where_eq("parent", value)
                .collect()
                .unwrap()
                .is_empty()
        );
        visits([1, 0, 0, 0]);
    }
}

#[test]
fn only_matching_ids_are_read() {
    let db = books(3, 0);
    let pinned = db.view().collection("books").unwrap();
    let query = pinned.find().where_eq("genre", "match");
    drop(pinned);
    drop(db);
    let rows = query.collect().unwrap();
    assert!(
        rows.iter()
            .map(|r| r["id"].as_str().unwrap())
            .eq(["0", "1", "2"])
    );
    visits([1, 3, 3, 3]);
    assert!(
        books(0, 0)
            .view()
            .collection("books")
            .unwrap()
            .find()
            .where_eq("genre", "none")
            .collect()
            .unwrap()
            .is_empty()
    );
    visits([1, 0, 0, 0]);
}

#[test]
fn paging_skips_ids_without_reading_or_copying_rows() {
    let rows = books(3, 0)
        .view()
        .collection("books")
        .unwrap()
        .find()
        .where_eq("genre", "match")
        .after("0")
        .iter()
        .unwrap()
        .skip(1)
        .take(1)
        .collect::<Vec<_>>();
    assert_eq!(rows[0]["id"], "2");
    visits([1, 1, 1, 1]);
}

#[test]
fn paging_visits_only_requested_rows() {
    let db = books(10_001, 0);
    let rows = db
        .view()
        .collection("books")
        .unwrap()
        .find()
        .where_eq("genre", "match")
        .iter()
        .unwrap()
        .take(50)
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 50);
    visits([1, 50, 50, 50]);
}

#[test]
fn counting_a_cursor_does_not_read_or_copy_rows() {
    let db = books(3, 0);
    let all = db
        .view()
        .collection("books")
        .unwrap()
        .find()
        .iter()
        .unwrap()
        .count();
    assert_eq!(all, 33);
    visits([0; 4]);
    let count = db
        .view()
        .collection("books")
        .unwrap()
        .find()
        .where_eq("genre", "match")
        .iter()
        .unwrap()
        .count();
    assert_eq!(count, 3);
    visits([1, 0, 0, 0]);
    let mut cursor = db
        .view()
        .collection("books")
        .unwrap()
        .find()
        .where_eq("genre", "match")
        .after("0")
        .iter()
        .unwrap();
    assert_eq!(cursor.next().unwrap()["id"], "1");
    assert_eq!(cursor.count(), 1);
    visits([1, 1, 1, 1]);
}

#[test]
fn busy_and_stale_precede_selection() {
    let db = books(2, 0);
    let pinned = db.view().collection("books").unwrap();
    let busy = pinned.find().where_eq("genre", "match");
    let stale = pinned.find().where_eq("genre", "match");
    let row = json!({"id":"new","parent":"0","genre":"other","title":""});
    db.apply(db.view().revision(), vec![crate::Edit::put("books", row)])
        .unwrap();
    let guard = db.0.writer.lock().unwrap();
    assert!(matches!(
        db.update_many(busy, |_| panic!()),
        Err(Error::Busy)
    ));
    drop(guard);
    assert!(matches!(
        db.update_many(stale, |_| panic!()),
        Err(Error::Stale)
    ));
    visits([0; 4]);
}

#[test]
fn invalid_callback_output_rolls_back_on_both_error_paths() {
    let db = books(3, 0);
    let pinned = db.view().collection("books").unwrap();
    let version = db.view().revision();
    for error in [None, Some(Error::Callback("stop"))] {
        let mut calls = 0;
        let result = db.update_many(pinned.find().where_eq("genre", "match"), |doc| {
            calls += 1;
            if calls == 1 {
                doc["title"] = json!("changed");
                return Ok(());
            }
            doc["title"] = json!(["not text"]);
            error.map_or(Ok(()), Err)
        });
        assert!(result.is_err_and(|e| e == error.unwrap_or(Error::Document)));
        assert_eq!(calls, 2);
        assert_eq!(db.view().revision(), version);
        assert!(db.view().0.dirty.is_empty());
        assert!(pinned.get("0").unwrap().unwrap()["title"] == "");
    }
    let retry = db
        .update_many(
            db.view()
                .collection("books")
                .unwrap()
                .find()
                .where_eq("genre", "match"),
            |doc| {
                doc["title"] = json!("accepted");
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(retry.changed, 3);
}

#[cfg(all(not(target_arch = "wasm32"), panic = "unwind"))]
#[test]
fn caught_panic_preserves_snapshot_and_writer_access() {
    let db = books(2, 0);
    let version = db.view().revision();
    let pinned = db.view().collection("books").unwrap();
    let result = std::panic::catch_unwind(|| {
        db.update_many(pinned.find().where_eq("genre", "match"), |doc| {
            if doc["id"] == "1" {
                panic!("second match");
            }
            doc["genre"] = json!("new");
            Ok(())
        })
    });
    assert!(result.is_err());
    assert_eq!(version, db.view().revision());
    assert!(db.view().0.dirty.is_empty());
    assert!(pinned.get("0").unwrap().unwrap()["genre"] == "match");
    assert_eq!(
        pinned
            .find()
            .where_eq("genre", "match")
            .collect()
            .unwrap()
            .len(),
        2
    );
    assert!(
        pinned
            .find()
            .where_eq("genre", "new")
            .collect()
            .unwrap()
            .is_empty()
    );
    let mut row = pinned.get("0").unwrap().unwrap();
    row["genre"] = json!("new");
    let retry = db
        .apply(version, vec![crate::Edit::put("books", row)])
        .unwrap();
    assert_eq!(retry.changed, 1);
    assert!(!db.0.writer.is_poisoned());
}

#[test]
fn load_stops_during_the_first_index_at_the_memory_limit() {
    use crate::{
        Limits,
        query::INDEX_BUILD_FIELDS,
        validation::{Budget, INDEX_ENTRY_MEMORY, index_value_cost},
    };
    INDEX_BUILD_FIELDS.take();
    let schema = DbSchema::new(1)
        .add_model(
            Model::closed("items")
                .primary_key("id", Type::Text)
                .required("a", Type::Text)
                .index("a")
                .required("b", Type::Text)
                .index("b"),
        )
        .build()
        .unwrap();
    let rows: Vec<_> = (0..5)
        .map(|n| {
            (
                "items",
                json!({"id":n.to_string(), "a":format!("a{n}"), "b":"same"}),
            )
        })
        .collect();
    let mut row_cost = Budget::default();
    row_cost
        .measure(&schema.models["items"], &rows[0].1)
        .unwrap();
    let first_entry = INDEX_ENTRY_MEMORY + index_value_cost("a0");
    let max_memory = 5 * row_cost.estimated_memory + 4 * first_entry;
    assert!(matches!(
        Database::memory_with_limits(schema, rows, Limits::default().max_memory_bytes(max_memory)),
        Err(Error::LimitExceeded)
    ));
    assert_eq!(INDEX_BUILD_FIELDS.take(), 1);
}
