mod common;

use common::{catalog, rows};
use json_vault::{Database, Edit, Error, Query, View};
use serde_json::json;

#[track_caller]
fn refused(query: Query, expected: Error) {
    let result = query.update_many(|_| panic!("refused query ran a callback"));
    assert!(
        matches!(result, Err(error) if error == expected),
        "wrong refusal"
    );
}

fn unchanged(db: &Database, before: &View) -> Result<(), Error> {
    let [(_, first), (_, second), _, _] = rows();
    let expected = [first, second];
    for view in [before, &db.view()] {
        assert!(view.revision() == before.revision());
        assert!(view.dirty_keys() == before.dirty_keys());
        let books = view.collection("books")?;
        for (id, book) in ["b1", "b2"].into_iter().zip(&expected) {
            assert!(books.get(id)?.as_ref() == Some(book));
        }
        let lookup = |field, value| books.find().where_eq(field, value).collect();
        assert!(lookup("authorId", "a1")? == expected);
        assert!(lookup("authorId", "a2")?.is_empty());
        assert!(lookup("genre", "Thriller")? == expected);
        assert!(lookup("genre", "Mystery")?.is_empty());
    }
    Ok(())
}

#[test]
fn changing_the_filter_key_visits_only_the_original_matches() -> Result<(), Error> {
    let mut input = rows().to_vec();
    let mut other = input[0].1.clone();
    other["id"] = json!("b0");
    other["genre"] = json!("History");
    input.push(("books", other.clone()));
    let db = Database::memory(catalog()?, input)?;
    let before = db.view();
    let live = db.collection("books")?;
    let genre = |value| live.find().where_eq("genre", value);
    let [(_, first), (_, second), _, _] = rows();
    let mut expected = [first, second];
    let mut calls = 0;
    let outcome = genre("Thriller").update_many(|book| {
        assert!(*book == expected[calls]);
        calls += 1;
        book["genre"] = json!("Mystery");
        assert!(live.get("b1")?.as_ref() == Some(&expected[0]));
        assert!(genre("Thriller").collect()? == expected);
        assert!(genre("Mystery").collect()?.is_empty());
        assert!(db.view().revision() == before.revision());
        Ok(())
    })?;
    assert!(calls == 2 && outcome.changed == 2);
    assert!(outcome.revision != before.revision() && outcome.revision == db.view().revision());
    assert!(
        before
            .collection("books")?
            .find()
            .where_eq("genre", "Thriller")
            .collect()?
            == expected
    );
    for book in &mut expected {
        book["genre"] = json!("Mystery");
    }
    assert!(genre("Mystery").collect()? == expected);
    assert!(genre("Thriller").collect()?.is_empty());
    assert!(live.get("b0")?.as_ref() == Some(&other));
    assert!(genre("History").collect()? == [other]);
    let empty = genre("Thriller").update_many(|_| panic!("empty selection ran a callback"))?;
    assert!(empty.changed == 0 && empty.revision == outcome.revision);
    Ok(())
}

#[test]
fn nested_busy_precedes_stale_and_propagation_aborts_the_batch() -> Result<(), Error> {
    let db = Database::memory(catalog()?, rows().into())?;
    let books = db.collection("books")?;
    let pinned = db.view().collection("books")?;
    let long = "x".repeat(257);
    refused(pinned.find().where_eq("authorId", "a1"), Error::ReadOnly);
    refused(pinned.find().where_eq(&long, ""), Error::ReadOnly);
    let stale = || books.find().where_eq(&long, "");
    let mut nested = Some(stale());
    let oversized = stale();
    let unsupported = books.find();
    let held = books.find().where_eq("authorId", "a1");
    db.apply(db.view().revision(), vec![Edit::delete("authors", "a2")])?;
    let before = db.view();
    let mut calls = 0;
    let result = books
        .find()
        .where_eq("genre", "Thriller")
        .update_many(|book| {
            calls += 1;
            book["genre"] = json!("Mystery");
            if calls == 2 {
                refused(pinned.find(), Error::ReadOnly);
                refused(nested.take().unwrap(), Error::Busy);
                refused(books.find().where_eq("genre", "Thriller"), Error::Busy);
                db.apply(before.revision(), vec![])?;
            }
            Ok(())
        });
    assert!(calls == 2 && matches!(result, Err(Error::Busy)));
    refused(oversized, Error::Stale);
    refused(unsupported, Error::Stale);
    assert!(held.collect()? == pinned.find().where_eq("authorId", "a1").collect()?);
    assert!(db.collection("authors")?.get("a2")?.is_none());
    unchanged(&db, &before)
}

#[test]
fn invalid_final_candidate_rejects_all_private_changes() -> Result<(), Error> {
    let db = Database::memory(catalog()?, rows().into())?;
    let before = db.view();
    let books = db.collection("books")?;
    for (field, value, error) in [
        ("id", Some("new"), Error::Document),
        ("id", None, Error::Document),
        ("extra", Some("unknown"), Error::Document),
        ("authorId", Some("absent"), Error::Reference),
    ] {
        let mut calls = 0;
        let result = books
            .find()
            .where_eq("genre", "Thriller")
            .update_many(|book| {
                book["genre"] = json!("Mystery");
                calls += 1;
                if calls == 2 {
                    if let Some(value) = value {
                        book[field] = json!(value);
                    } else {
                        book.as_object_mut().unwrap().remove(field);
                    }
                }
                Ok(())
            });
        assert!(calls == 2 && matches!(result,Err(e) if e == error));
        unchanged(&db, &before)?;
    }
    Ok(())
}

#[test]
fn predicate_limits_precede_shape_and_reference_errors() -> Result<(), Error> {
    let db = Database::memory(catalog()?, rows().into())?;
    let books = db.collection("books")?;
    let before = db.view();
    let long = "é".repeat(128) + "x";
    let huge = "x".repeat((1 << 20) + 1);
    let valid = || books.find().where_eq("genre", "Thriller");
    refused(books.find(), Error::UnsupportedQuery);
    refused(
        books.find().where_eq("missing", &long),
        Error::UnsupportedQuery,
    );
    refused(
        books.find().where_eq("authorId", &long),
        Error::LimitExceeded,
    );
    refused(books.find().where_eq("authorId", ""), Error::InvalidBound);
    refused(valid().where_eq("authorId", &long), Error::UnsupportedQuery);
    for (field, value) in [("genre", huge.as_str()), (long.as_str(), "x")] {
        refused(
            books
                .find()
                .where_eq(field, value)
                .where_eq("genre", "Thriller"),
            Error::LimitExceeded,
        );
        refused(valid().where_eq(field, value), Error::LimitExceeded);
        refused(
            valid().where_eq("authorId", "a1").where_eq(field, value),
            Error::LimitExceeded,
        );
    }
    for value in [long.as_str(), &huge[1..]] {
        let outcome = books
            .find()
            .where_eq("genre", value)
            .update_many(|_| panic!("unexpected match"))?;
        assert!(outcome.changed == 0 && outcome.revision == before.revision());
    }
    unchanged(&db, &before)
}
