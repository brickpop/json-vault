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
fn paging_skips_ids_without_reading_or_copying_rows() {
    let rows = books(3, 0)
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
fn a_page_can_fit_when_the_whole_index_bucket_does_not() {
    let db = books(10_001, 0);
    let rows = db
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
        .collection("books")
        .unwrap()
        .find()
        .iter()
        .unwrap()
        .count();
    assert_eq!(all, 33);
    visits([0; 4]);
    let count = db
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

#[test]
fn update_refusals_do_no_document_work() {
    for (count, padding) in [(10001, 0), (9, 950_000)] {
        let db = books(count, padding);
        let live = db.collection("books").unwrap();
        let held = db.view().collection("books").unwrap();
        let version = db.view().revision();
        crate::edit::WORK.take();
        let reject = |q: crate::Query, err| {
            assert!(
                q.update_many(|_| panic!("unexpected callback"))
                    .is_err_and(|e| e == err)
            );
        };
        reject(held.find(), Error::ReadOnly);
        reject(live.find().where_eq("genre", "match"), Error::LimitExceeded);
        visits([1, 0, 0, 0]);
        reject(live.find(), Error::UnsupportedQuery);
        reject(live.find().where_eq("parent", ""), Error::InvalidBound);
        reject(
            live.find()
                .where_eq("genre", "a")
                .where_eq("genre", "b")
                .where_eq("x", &"x".repeat((1 << 20) + 1)),
            Error::LimitExceeded,
        );
        visits([0; 4]);
        assert_eq!(crate::edit::WORK.take().validations, 0);
        assert_eq!(db.view().revision(), version);
    }
}

#[test]
fn busy_and_stale_precede_selection() {
    let db = books(2, 0);
    let live = db.collection("books").unwrap();
    let busy = live.find().where_eq("genre", "match");
    let stale = live.find().where_eq("genre", "match");
    let row = json!({"id":"new","parent":"0","genre":"other","title":""});
    db.apply(db.view().revision(), vec![crate::Edit::put("books", row)])
        .unwrap();
    let guard = db.0.writer.lock().unwrap();
    assert!(matches!(busy.update_many(|_| panic!()), Err(Error::Busy)));
    drop(guard);
    assert!(matches!(stale.update_many(|_| panic!()), Err(Error::Stale)));
    visits([0; 4]);
}

#[test]
fn outputs_are_validated_once_only_when_changed() {
    let db = books(3, 0);
    let live = db.collection("books").unwrap();
    crate::edit::WORK.take();
    let result = live
        .find()
        .where_eq("genre", "match")
        .update_many(|doc| {
            if doc["id"] != "1" {
                doc["genre"] = json!("new");
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(result.changed, 2);
    visits([1, 3, 3, 3]);
    assert_eq!(crate::edit::WORK.take().validations, 2);
}

#[test]
fn deep_callback_output_is_disposed_on_both_error_paths() {
    let db = books(3, 0);
    let live = db.collection("books").unwrap();
    let version = db.view().revision();
    for error in [None, Some(Error::Callback("stop"))] {
        let mut calls = 0;
        let result = live.find().where_eq("genre", "match").update_many(|doc| {
            calls += 1;
            if calls == 1 {
                doc["title"] = json!("changed");
                return Ok(());
            }
            doc["title"] = (0..20000).fold(crate::Document::Null, |v, _| {
                crate::Document::Array(vec![v])
            });
            error.map_or(Ok(()), Err)
        });
        assert!(result.is_err_and(|e| e == error.unwrap_or(Error::Document)));
        assert_eq!(calls, 2);
        assert_eq!(db.view().revision(), version);
        assert!(db.view().0.dirty.is_empty());
        assert!(live.get("0").unwrap().unwrap()["title"] == "");
    }
    let retry = live
        .find()
        .where_eq("genre", "match")
        .update_many(|doc| {
            doc["title"] = json!("accepted");
            Ok(())
        })
        .unwrap();
    assert_eq!(retry.changed, 3);
}

#[cfg(all(not(target_arch = "wasm32"), panic = "unwind"))]
#[test]
fn caught_panic_preserves_snapshot_and_writer_access() {
    let db = books(2, 0);
    let version = db.view().revision();
    let live = db.collection("books").unwrap();
    let result = std::panic::catch_unwind(|| {
        live.find().where_eq("genre", "match").update_many(|doc| {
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
    assert!(live.get("0").unwrap().unwrap()["genre"] == "match");
    assert_eq!(
        live.find()
            .where_eq("genre", "match")
            .collect()
            .unwrap()
            .len(),
        2
    );
    assert!(
        live.find()
            .where_eq("genre", "new")
            .collect()
            .unwrap()
            .is_empty()
    );
    let mut row = live.get("0").unwrap().unwrap();
    row["genre"] = json!("new");
    let retry = db
        .apply(version, vec![crate::Edit::put("books", row)])
        .unwrap();
    assert_eq!(retry.changed, 1);
    assert!(!db.0.writer.is_poisoned());
}
