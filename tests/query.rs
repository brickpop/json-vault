mod common;

use common::{catalog, rows};
use lsondb::{Collection, Database, DbSchema, Document, Error, Model, Type};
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
    let books = view.collection("books")?;
    let mut matches = select(&books, "genre", "Thriller")?;
    assert!(matches == expected, "wrong ID order or genre matches");
    assert!(
        select(&books, "authorId", "a1")? == expected,
        "wrong author matches"
    );
    assert!(select(&books, "genre", "thriller")?.as_slice() == std::slice::from_ref(&other));
    assert!(select(&books, "authorId", "absent")?.is_empty());
    matches[0]["edition"]["languages"][0] = json!("de");
    assert!(
        books.get("b1")?.as_ref() == Some(&expected[0]),
        "stored book changed"
    );
    assert!(
        select(&books, "genre", "Thriller")? == expected,
        "owned change leaked"
    );
    Ok(())
}

#[test]
fn equality_uses_exact_utf8_bytes() -> Result<(), Error> {
    let mut input = rows();
    input[0].1["genre"] = json!("é");
    input[1].1["genre"] = json!("e\u{301}");
    let db = Database::memory(catalog()?, input.clone().into())?;
    let books = db.view().collection("books")?;
    for (_, book) in &input[..2] {
        let hits = select(&books, "genre", book["genre"].as_str().unwrap())?;
        assert!(
            hits.as_slice() == std::slice::from_ref(book),
            "text normalized"
        );
    }
    assert!(select(&books, "genre", "É")?.is_empty());
    assert!(select(&books, "genre", "")?.is_empty());
    assert!(select(&books, "authorId", "")?.is_empty());
    Ok(())
}

#[test]
fn unsupported_predicates_never_return_rows() -> Result<(), Error> {
    let db = Database::memory(catalog()?, rows().into())?;
    let books = db.view().collection("books")?;
    let all = books.find().collect()?;
    assert_eq!(all.len(), 2);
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
fn long_indexed_values_match_nothing() -> Result<(), Error> {
    let name = "é".repeat(128);
    let id = "界".repeat(85) + "a";
    let model = Model::closed("nodes")
        .primary_key("id", Type::Text)
        .required(&name, Type::reference("nodes"))
        .index(&name);
    let schema = DbSchema::new(1).add_model(model).build()?;
    let node = json!({"id": id, (&name): id});
    let db = Database::memory(schema, vec![("nodes", node.clone())])?;
    let nodes = db.view().collection("nodes")?;
    assert!(select(&nodes, &name, &id)? == [node]);
    assert!(matches!(
        select(&nodes, &format!("{name}x"), &id),
        Err(Error::UnsupportedQuery)
    ));
    assert!(select(&nodes, &name, &format!("{id}x"))?.is_empty());
    Ok(())
}
