mod common;

use common::{catalog, rows};
use json_vault::{Collection, Database, DbSchema, Document, Error, Model, Type};
use serde_json::json;

fn select(books: &Collection, field: &str, value: &str) -> Result<Vec<Document>, Error> {
    books.find().where_eq(field, value).collect()
}

#[test]
fn catalog_indexes_return_ordered_owned_books() -> Result<(), Error> {
    let [(_, first), (_, second), ada, dev] = rows();
    let mut tenth = first.clone();
    tenth["id"] = json!("b10");
    let mut other = first.clone();
    other["id"] = json!("b3");
    other["authorId"] = json!("a2");
    other["genre"] = json!("thriller");
    let expected = [first, tenth, second];
    let mut input = vec![ada, dev, ("books", other.clone())];
    input.extend(expected.iter().rev().map(|book| ("books", book.clone())));
    let db = Database::memory(catalog()?, input)?;
    let view = db.view();
    for books in [view.collection("books")?, db.collection("books")?] {
        let mut matches = select(&books, "genre", "Thriller")?;
        assert!(matches == expected, "wrong ID order or genre matches");
        assert!(
            select(&books, "authorId", "a1")? == expected,
            "wrong author matches"
        );
        assert!(select(&books, "genre", "thriller")?.as_slice() == std::slice::from_ref(&other));
        assert!(select(&books, "authorId", "absent")?.is_empty());

        matches[0]["edition"]["languages"][0] = json!("de");
        for fresh in [view.collection("books")?, db.collection("books")?] {
            assert!(
                fresh.get("b1")?.as_ref() == Some(&expected[0]),
                "stored book changed"
            );
            assert!(
                select(&fresh, "genre", "Thriller")? == expected,
                "owned change leaked"
            );
        }
    }
    Ok(())
}

#[test]
fn equality_uses_exact_utf8_bytes() -> Result<(), Error> {
    let mut input = rows();
    input[0].1["genre"] = json!("é");
    input[1].1["genre"] = json!("e\u{301}");
    let db = Database::memory(catalog()?, input.clone().into())?;
    let books = db.collection("books")?;
    for (_, book) in &input[..2] {
        let hits = select(&books, "genre", book["genre"].as_str().unwrap())?;
        assert!(
            hits.as_slice() == std::slice::from_ref(book),
            "text normalized"
        );
    }
    assert!(select(&books, "genre", "É")?.is_empty());
    assert!(select(&books, "genre", "")?.is_empty());
    assert!(matches!(
        select(&books, "authorId", ""),
        Err(Error::InvalidBound)
    ));
    Ok(())
}

#[test]
fn unsupported_predicates_never_return_rows() -> Result<(), Error> {
    let db = Database::memory(catalog()?, rows().into())?;
    let books = db.collection("books")?;
    assert!(matches!(
        books.find().collect(),
        Err(Error::UnsupportedQuery)
    ));
    for field in ["unknown", "title", "stock", "edition", "edition.year", "id"] {
        assert!(matches!(
            select(&books, field, "b1"),
            Err(Error::UnsupportedQuery)
        ));
    }
    let repeated = books
        .find()
        .where_eq("genre", "Thriller")
        .where_eq("genre", "Thriller");
    assert!(matches!(repeated.collect(), Err(Error::UnsupportedQuery)));
    Ok(())
}

#[test]
fn field_and_reference_limits_count_utf8_bytes() -> Result<(), Error> {
    let name = "é".repeat(128);
    let id = "界".repeat(85) + "a";
    let model = Model::closed("nodes")
        .primary_key("id", Type::Text)
        .required_reference(&name, "nodes")
        .index(&name);
    let schema = DbSchema::new(1).add_model(model).build()?;
    let node = json!({"id": id, (&name): id});
    let db = Database::memory(schema, vec![("nodes", node.clone())])?;
    let nodes = db.collection("nodes")?;
    assert!(select(&nodes, &name, &id)? == [node]);
    assert!(matches!(
        select(&nodes, &format!("{name}x"), &id),
        Err(Error::LimitExceeded)
    ));
    assert!(matches!(
        select(&nodes, &name, &format!("{id}x")),
        Err(Error::LimitExceeded)
    ));
    Ok(())
}

#[test]
fn universal_limits_precede_shape_then_reference_checks() -> Result<(), Error> {
    let db = Database::memory(catalog()?, rows().into())?;
    let books = db.collection("books")?;
    let long = "é".repeat(128) + "x";
    assert!(matches!(
        select(&books, "missing", &long),
        Err(Error::UnsupportedQuery)
    ));
    assert!(matches!(
        select(&books, "authorId", &long),
        Err(Error::LimitExceeded)
    ));
    assert!(select(&books, "genre", &long)?.is_empty());
    for bound in ["", long.as_str()] {
        let two = books
            .find()
            .where_eq("authorId", bound)
            .where_eq("genre", "Thriller");
        assert!(matches!(two.collect(), Err(Error::UnsupportedQuery)));
    }

    let mut text = "é".repeat(1 << 19);
    assert!(select(&books, "genre", &text)?.is_empty());
    text.push('x');
    for (field, value) in [("genre", text.as_str()), (long.as_str(), "x")] {
        let bad = || books.find().where_eq(field, value);
        let valid = || books.find().where_eq("genre", "Thriller");
        for query in [
            bad(),
            bad().where_eq("genre", "Thriller"),
            valid().where_eq(field, value),
            valid().where_eq("authorId", "a1").where_eq(field, value),
        ] {
            assert!(matches!(query.collect(), Err(Error::LimitExceeded)));
        }
    }
    Ok(())
}

fn selection_db(documents: Vec<Document>) -> Result<Database, Error> {
    let model = Model::closed("items")
        .primary_key("id", Type::Text)
        .required("group", Type::Text)
        .required("code", Type::Text)
        .required("note", Type::Text)
        .index("group")
        .index("code");
    let schema = DbSchema::new(1).add_model(model).build()?;
    let input = documents.into_iter().map(|doc| ("items", doc)).collect();
    Database::memory(schema, input)
}

fn item(i: usize, group: &str) -> Document {
    let id = format!("{i:05}");
    json!({"id": id, "group": group, "code": id, "note": ""})
}

#[test]
fn match_limit_counts_only_the_requested_bucket() -> Result<(), Error> {
    for count in [10_000, 10_001] {
        let mut input = vec![item(0, ""), item(count + 1, "z")];
        input.extend((1..=count).rev().map(|i| item(i, "m")));
        let db = selection_db(input)?;
        let items = db.view().collection("items")?;
        assert!(select(&items, "group", "absent")?.is_empty());
        let result = select(&items, "group", "m");
        if count == 10_000 {
            let hits = result?;
            assert!(hits.len() == count);
            for (i, hit) in hits.iter().enumerate() {
                assert!(*hit == item(i + 1, "m"), "incorrect ordered match");
            }
        } else {
            assert!(
                matches!(result, Err(Error::LimitExceeded)),
                "oversized selection returned"
            );
        }
        let fresh = db.collection("items")?;
        assert!(select(&fresh, "group", "")? == [item(0, "")]);
        let last = format!("{count:05}");
        for handle in [&items, &fresh] {
            assert!(handle.get(&last)? == Some(item(count, "m")));
            assert!(select(handle, "code", &last)? == [item(count, "m")]);
        }
    }
    Ok(())
}

#[test]
fn selection_bytes_count_complete_rows_without_array_framing() -> Result<(), Error> {
    for extra in [0, 1] {
        let mut input = vec![item(0, "other")];
        // Eight million bytes plus 388,608 bytes is exactly 8 MiB.
        for i in 1..=9 {
            let size = if i == 9 { 388_608 + extra } else { 1_000_000 };
            let mut row = item(i, "m");
            let padding = size - row.to_string().len();
            row["note"] = Document::String("x".repeat(padding));
            input.push(row);
        }
        let db = selection_db(input)?;
        let items = db.view().collection("items")?;
        let result = select(&items, "group", "m");
        if extra == 0 {
            let hits = result?;
            assert!(hits.len() == 9);
            for (i, hit) in hits.iter().enumerate() {
                let id = format!("{:05}", i + 1);
                assert!(items.get(&id)?.as_ref() == Some(hit), "incomplete match");
            }
        } else {
            assert!(
                matches!(result, Err(Error::LimitExceeded)),
                "oversized result returned"
            );
        }
        let fresh = db.collection("items")?;
        for handle in [&items, &fresh] {
            let last = handle.get("00009")?.expect("missing last item");
            assert!(last.to_string().len() == 388_608 + extra);
            assert!(select(handle, "code", "00009")? == [last]);
            assert!(select(handle, "group", "other")? == [item(0, "other")]);
        }
    }
    Ok(())
}
