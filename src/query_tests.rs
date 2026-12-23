use crate::{Database, DbSchema, Error, Model, Type, query::VISITS};
use serde_json::json;

fn books(count: usize, padding: usize) -> Database {
    VISITS.take();
    let model = Model::closed("books")
        .primary_key("id", Type::Text)
        .required("genre", Type::Text)
        .index("genre")
        .required("title", Type::Text)
        .required_reference("parent", "books")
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
fn refusals_do_not_seek_an_index() {
    let books = books(1, 0).collection("books").unwrap();
    let repeat = "é".repeat(524_289);
    for (q, error) in [
        (books.find(), Error::UnsupportedQuery),
        (books.find().where_eq("title", "x"), Error::UnsupportedQuery),
        (books.find().where_eq("parent", ""), Error::InvalidBound),
        (
            books.find().where_eq("parent", &"a".repeat(257)),
            Error::LimitExceeded,
        ),
        (
            books
                .find()
                .where_eq("genre", "a")
                .where_eq("parent", "")
                .where_eq("genre", &repeat)
                .where_eq("title", ""),
            Error::LimitExceeded,
        ),
    ] {
        assert!(q.collect().is_err_and(|e| e == error));
        visits([0; 4]);
    }
}

#[test]
fn only_matching_ids_are_read() {
    let db = books(3, 0);
    let live = db.collection("books").unwrap();
    let query = live.find().where_eq("genre", "match");
    drop(live);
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
fn selection_limits_precede_all_reads_and_copies() {
    for (n, padding) in [(10_001, 0), (9, 950_000)] {
        let result = books(n, padding)
            .collection("books")
            .unwrap()
            .find()
            .where_eq("genre", "match")
            .collect();
        assert!(matches!(result, Err(Error::LimitExceeded)));
        visits([1, 0, 0, 0]);
    }
}
