mod common;

use common::{catalog, rows};
use json_vault::{Database, DbSchema, Error, Model, Type};
use serde_json::{Value, json};

// Keep SDK errors and documents out of failure messages.
#[track_caller]
fn checked<T>(result: Result<T, Error>) -> T {
    result.unwrap_or_else(|_| panic!("unexpected loader error"))
}

#[test]
fn empty_catalog_has_no_books() {
    let db = checked(Database::memory(checked(catalog()), vec![]));
    let books = checked(db.collection("books"));
    assert!(checked(books.get("b1")).is_none());
    assert!(matches!(db.collection("unknown"), Err(Error::Collection)));
}

#[test]
fn books_can_precede_authors_and_reads_are_owned() {
    let db = checked(Database::memory(checked(catalog()), rows().into()));
    let view = db.view();
    let pinned = checked(view.collection("books"));
    let live = checked(db.collection("books"));
    let mut copy = checked(live.get("b1")).expect("missing book");
    copy["edition"]["languages"][0] = json!("de");

    for (name, expected) in rows() {
        let id = expected["id"].as_str().expect("missing fixture ID");
        let hit = checked(checked(view.collection(name)).get(id));
        assert!(hit.as_ref() == Some(&expected), "incorrect pinned record");
        let hit = checked(checked(db.collection(name)).get(id));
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
        let hit = checked(checked(db.collection(name)).get("b1"));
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
        .required_reference("authorId", "authors");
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
fn objects_inside_arrays_are_closed() {
    let schema = || {
        let edition = Type::closed_object().required("year", Type::Integer);
        let book = Model::closed("books")
            .primary_key("id", Type::Text)
            .required("editions", Type::array(edition));
        checked(DbSchema::new(1).add_model(book).build())
    };
    let mut book = json!({"id": "b1", "editions": [{"year": 2024}, {"year": 2025}]});
    let db = checked(Database::memory(schema(), vec![("books", book.clone())]));
    let books = checked(db.collection("books"));
    assert!(
        checked(books.get("b1")).as_ref() == Some(&book),
        "array changed on load"
    );

    book["editions"][1]["extra"] = json!(true);
    assert!(matches!(
        Database::memory(schema(), vec![("books", book)]),
        Err(Error::Document)
    ));
}

#[test]
fn references_and_indexes_share_one_declaration_limit() {
    fn schema(extra_index: bool) -> Result<DbSchema, Error> {
        let mut builder = DbSchema::new(1);
        for i in 0..256 {
            let name = format!("model{i}");
            let mut model = Model::closed(&name).primary_key("id", Type::Text);
            for j in 0..14 {
                model = model.required_reference(&format!("link{j}"), &name);
            }
            model = model.index("link0").index("link1");
            if extra_index && i == 255 {
                model = model.index("link2");
            }
            builder = builder.add_model(model);
        }
        builder.build()
    }

    // Both have 4,096 shape nodes. Only the declaration count changes.
    checked(schema(false));
    assert!(matches!(schema(true), Err(Error::LimitExceeded)));
}

#[test]
fn snapshot_value_limit_counts_across_rows() {
    fn load(extra: usize) -> Result<Database, Error> {
        let model = Model::closed("series")
            .primary_key("id", Type::Text)
            .required("samples", Type::array(Type::Integer));
        let schema = checked(DbSchema::new(1).add_model(model).build());
        // 32 × 62,500 = 2,000,000. Each row counts its root, ID and array.
        let mut rows = Vec::with_capacity(32);
        for i in 0..32 {
            let count = 62_500 - 3 + if i == 31 { extra } else { 0 };
            let mut row = json!({"id": i.to_string()});
            row["samples"] = Value::Array(vec![json!(0); count]);
            rows.push(("series", row));
        }
        Database::memory(schema, rows)
    }

    drop(checked(load(0)));
    assert!(matches!(load(1), Err(Error::LimitExceeded)));
}
