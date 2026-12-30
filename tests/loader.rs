mod common;

use common::{catalog, rows};
use lsondb::{Database, DbSchema, Error, Model, Type};
use serde_json::{Value, json};

// Keep SDK errors and documents out of failure messages.
#[track_caller]
fn checked<T>(result: Result<T, Error>) -> T {
    result.unwrap_or_else(|_| panic!("unexpected loader error"))
}

#[test]
fn empty_catalog_has_no_books() {
    let db = checked(Database::memory(checked(catalog()), vec![]));
    let books = checked(db.view().collection("books"));
    assert!(checked(books.get("b1")).is_none());
    assert!(matches!(
        db.view().collection("unknown"),
        Err(Error::Collection)
    ));
}

#[test]
fn books_can_precede_authors_and_reads_are_owned() {
    let db = checked(Database::memory(checked(catalog()), rows().into()));
    let view = db.view();
    let pinned = checked(view.collection("books"));
    let live = checked(db.view().collection("books"));
    let mut copy = checked(live.get("b1")).expect("missing book");
    copy["edition"]["languages"][0] = json!("de");

    for (name, expected) in rows() {
        let id = expected["id"].as_str().expect("missing fixture ID");
        let hit = checked(checked(view.collection(name)).get(id));
        assert!(hit.as_ref() == Some(&expected), "incorrect pinned record");
        let hit = checked(checked(db.view().collection(name)).get(id));
        assert!(hit.as_ref() == Some(&expected), "incorrect live record");
    }
    assert!(checked(pinned.get("missing")).is_none());
    assert!(checked(live.get("missing")).is_none());
}

#[test]
fn ids_are_unique_within_each_collection() {
    let mut input = rows();
    input[3].1["id"] = json!("b1");
    let db = checked(Database::memory(checked(catalog()), input.clone().into()));
    for (name, expected) in [&input[0], &input[3]] {
        let hit = checked(checked(db.view().collection(name)).get("b1"));
        assert!(hit.as_ref() == Some(expected), "collection key collision");
    }
    input[3].1["id"] = json!("a1");
    assert!(matches!(
        Database::memory(checked(catalog()), input.into()),
        Err(Error::Duplicate)
    ));
}

#[test]
fn unresolved_references_reject_the_load() {
    let mut input = rows();
    input[1].1["authorId"] = json!("absent");
    assert!(matches!(
        Database::memory(checked(catalog()), input.into()),
        Err(Error::Reference)
    ));
}

#[track_caller]
fn rejects_book(change: impl FnOnce(&mut Value)) {
    let mut input = rows();
    change(&mut input[1].1);
    assert!(matches!(
        Database::memory(checked(catalog()), input.into()),
        Err(Error::Document)
    ));
}

#[test]
fn closed_books_reject_invalid_fields_at_each_depth() {
    rejects_book(|book| book["extra"] = json!(true));
    rejects_book(|book| book["edition"]["extra"] = json!(true));
    rejects_book(|book| {
        book.as_object_mut().unwrap().remove("stock");
    });
    rejects_book(|book| book["edition"]["year"] = json!("2025"));
    rejects_book(|book| book["edition"]["languages"] = json!(["en", 3]));
}

#[test]
fn schema_requires_a_key_and_known_reference_targets() {
    let no_key = Model::closed("books").required("title", Type::Text);
    assert!(matches!(
        DbSchema::new(1).add_model(no_key).build(),
        Err(Error::Schema)
    ));
    let book = Model::closed("books")
        .primary_key("id", Type::Text)
        .required("authorId", Type::reference("authors"));
    assert!(matches!(
        DbSchema::new(1).add_model(book).build(),
        Err(Error::Schema)
    ));
}

#[test]
fn complete_row_limit_includes_the_id_and_json_syntax() {
    let mut input = rows();
    let book = &mut input[0].1;
    book["title"] = json!("");
    // ASCII and integer fields keep compact JSON length independent of key order.
    let room = (1 << 20) - book.to_string().len();
    book["title"] = Value::String("x".repeat(room));
    checked(Database::memory(checked(catalog()), input.clone().into()));
    input[0].1["title"] = Value::String("x".repeat(room + 1));
    assert!(matches!(
        Database::memory(checked(catalog()), input.into()),
        Err(Error::LimitExceeded)
    ));
}

#[test]
fn integer_negative_zero_is_not_a_valid_row() {
    let schema = DbSchema::new(1)
        .add_model(
            Model::closed("numbers")
                .primary_key("id", Type::Text)
                .required("n", Type::Integer),
        )
        .build()
        .unwrap();
    let row: Value = serde_json::from_str(r#"{"id":"a","n":-0}"#).unwrap();
    if std::env::var_os("LSONDB_EXPECT_INTEGER_NEGATIVE_ZERO").is_some() {
        let number = row["n"].as_number().unwrap();
        assert!(number.is_i64());
        assert_eq!(number.to_string(), "-0");
    }
    assert!(matches!(
        Database::memory(schema.clone(), vec![("numbers", row)]),
        Err(Error::Document)
    ));
    assert!(Database::memory(schema, vec![("numbers", json!({"id":"b","n":0}))]).is_ok());
}
