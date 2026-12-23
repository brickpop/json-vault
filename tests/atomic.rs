mod common;

use common::{catalog, rows};
use json_vault::{Collection, Database, DbSchema, Document, Edit, Error, Model, Type, View};
use serde_json::json;
use std::collections::BTreeSet;

fn by_author(books: &Collection, id: &str) -> Result<Vec<Document>, Error> {
    books.find().where_eq("authorId", id).collect()
}

fn check_dirty(view: &View, expected: &[(&str, &str)]) {
    let keys = view.dirty_keys();
    let actual: BTreeSet<_> = keys
        .iter()
        .map(|(name, id)| (name.as_str(), id.as_str()))
        .collect();
    assert!(
        keys.len() == expected.len() && actual == expected.iter().copied().collect(),
        "unexpected dirty keys"
    );
}

fn check_baseline(view: &View) -> Result<(), Error> {
    let [(_, first), (_, second), (_, ada), (_, dev)] = rows();
    let authors = view.collection("authors")?;
    assert!(authors.get("a1")? == Some(ada));
    assert!(authors.get("a2")? == Some(dev));
    let books = view.collection("books")?;
    assert!(books.get("b1")?.as_ref() == Some(&first));
    assert!(books.get("b2")?.as_ref() == Some(&second));
    assert!(by_author(&books, "a1")? == [first, second]);
    assert!(by_author(&books, "a2")?.is_empty());
    check_dirty(view, &[]);
    Ok(())
}

#[test]
fn move_both_books_and_delete_the_author_together() -> Result<(), Error> {
    let db = Database::memory(catalog()?, rows().into())?;
    let original = db.view();
    let base = original.revision();
    let live = db.collection("books")?;
    let books = original.collection("books")?;
    let mut first = books.get("b1")?.ok_or(Error::Missing)?;
    let mut second = books.get("b2")?.ok_or(Error::Missing)?;
    first["authorId"] = json!("a2");
    second["authorId"] = json!("a2");

    let incomplete = db.apply(
        base.clone(),
        vec![
            Edit::replace("books", "b1", first.clone()),
            Edit::delete("authors", "a1"),
        ],
    );
    assert!(matches!(incomplete, Err(Error::Reference)));
    let unchanged = db.view();
    assert!(unchanged.revision() == base);
    check_baseline(&unchanged)?;

    let pinned = live.find().where_eq("authorId", "a1");
    // Delete first so only the complete candidate has valid references.
    let moved = db.apply(
        base.clone(),
        vec![
            Edit::delete("authors", "a1"),
            Edit::replace("books", "b2", second.clone()),
            Edit::replace("books", "b1", first.clone()),
        ],
    )?;
    let fresh = db.view();
    assert!(moved.changed == 3 && moved.revision != base);
    assert!(fresh.revision() == moved.revision);
    assert!(fresh.collection("authors")?.get("a1")?.is_none());
    assert!(live.get("b1")?.as_ref() == Some(&first));
    assert!(live.get("b2")?.as_ref() == Some(&second));
    assert!(by_author(&live, "a1")?.is_empty());
    assert!(by_author(&live, "a2")? == [first, second]);
    check_dirty(
        &fresh,
        &[("authors", "a1"), ("books", "b1"), ("books", "b2")],
    );

    assert!(original.revision() == base);
    check_baseline(&original)?;
    let expected = by_author(&original.collection("books")?, "a1")?;
    assert!(pinned.collect()? == expected);
    assert!(by_author(&books, "a1")? == expected);
    Ok(())
}

#[test]
fn resizing_only_a_title_crosses_the_selection_limit_both_ways() -> Result<(), Error> {
    let [(_, template), _, ada, dev] = rows();
    let mut input = vec![ada, dev];
    // Exactly 8 MiB of complete books, with room to grow the final row.
    for i in 1..=9 {
        let bytes = if i == 9 { 388_608 } else { 1_000_000 };
        let mut book = template.clone();
        book["id"] = json!(format!("b{i}"));
        book["title"] = json!("");
        book["title"] = Document::String("x".repeat(bytes - book.to_string().len()));
        input.push(("books", book));
    }
    let db = Database::memory(catalog()?, input)?;
    let books = db.collection("books")?;
    let select = || books.find().where_eq("genre", "Thriller");
    let base = db.view().revision();
    let last = books.get("b9")?.ok_or(Error::Missing)?;
    let mut longer = last.clone();
    longer["title"] = json!(format!(
        "{}x",
        last["title"].as_str().ok_or(Error::Document)?
    ));

    let exact = select();
    let grown = db.apply(
        base.clone(),
        vec![Edit::replace("books", "b9", longer.clone())],
    )?;
    assert!(grown.changed == 1 && grown.revision != base);
    check_dirty(&db.view(), &[("books", "b9")]);
    let hits = exact.collect()?;
    assert!(hits.len() == 9 && hits.last() == Some(&last));
    drop(hits);
    assert!(matches!(select().collect(), Err(Error::LimitExceeded)));
    assert!(books.get("b9")?.as_ref() == Some(&longer));

    let oversized = select();
    let restored = db.apply(
        grown.revision.clone(),
        vec![Edit::replace("books", "b9", last.clone())],
    )?;
    assert!(restored.changed == 1 && restored.revision != grown.revision);
    assert!(restored.revision != base && restored.revision == db.view().revision());
    assert!(matches!(oversized.collect(), Err(Error::LimitExceeded)));
    let hits = select().collect()?;
    assert!(hits.len() == 9 && hits.last() == Some(&last));
    check_dirty(&db.view(), &[]);
    assert!(matches!(db.apply(base, vec![]), Err(Error::Stale)));
    Ok(())
}

#[test]
fn unindexed_incoming_links_are_checked_in_the_final_state() -> Result<(), Error> {
    let node = Model::closed("nodes")
        .primary_key("id", Type::Text)
        .required_reference("parent", "nodes");
    let schema = DbSchema::new(1).add_model(node).build()?;
    let db = Database::memory(
        schema,
        vec![
            ("nodes", json!({"id":"root", "parent":"root"})),
            ("nodes", json!({"id":"leaf", "parent":"root"})),
        ],
    )?;
    let before = db.view();
    let nodes = db.collection("nodes")?;
    let rejected = db.apply(before.revision(), vec![Edit::delete("nodes", "root")]);
    assert!(matches!(rejected, Err(Error::Reference)));
    assert!(db.view().revision() == before.revision());
    check_dirty(&db.view(), &[]);
    let deleted = db.apply(
        before.revision(),
        vec![Edit::delete("nodes", "root"), Edit::delete("nodes", "leaf")],
    )?;
    assert!(deleted.changed == 2 && deleted.revision == db.view().revision());
    for id in ["root", "leaf"] {
        assert!(nodes.get(id)?.is_none());
        assert!(before.collection("nodes")?.get(id)?.is_some());
    }
    check_dirty(&db.view(), &[("nodes", "root"), ("nodes", "leaf")]);
    Ok(())
}

#[test]
fn put_uses_the_declared_key_and_rejects_repeated_targets() -> Result<(), Error> {
    let model = Model::closed("titles")
        .primary_key("isbn", Type::Text)
        .required("title", Type::Text)
        .index("title");
    let schema = DbSchema::new(1).add_model(model).build()?;
    let db = Database::memory(schema, vec![])?;
    let titles = db.collection("titles")?;
    let first = json!({"isbn":"one", "title":"Tides"});
    let second = json!({"isbn":"one", "title":"Wind"});
    let inserted = db.apply(
        db.view().revision(),
        vec![Edit::put("titles", first.clone())],
    )?;
    assert!(inserted.changed == 1 && titles.get("one")?.as_ref() == Some(&first));
    let put = || Edit::put("titles", second.clone());
    let replace = || Edit::replace("titles", "one", second.clone());
    let delete = || Edit::delete("titles", "one");
    for edits in [
        vec![put(), replace()],
        vec![replace(), delete()],
        vec![delete(), put()],
    ] {
        assert!(matches!(
            db.apply(inserted.revision.clone(), edits),
            Err(Error::Duplicate)
        ));
        assert!(db.view().revision() == inserted.revision);
        assert!(titles.get("one")?.as_ref() == Some(&first));
        check_dirty(&db.view(), &[("titles", "one")]);
    }
    let updated = db.apply(inserted.revision, vec![put()])?;
    assert!(updated.changed == 1 && titles.get("one")?.as_ref() == Some(&second));
    assert!(
        titles
            .find()
            .where_eq("title", "Tides")
            .collect()?
            .is_empty()
    );
    assert!(titles.find().where_eq("title", "Wind").collect()? == [second]);
    let removed = db.apply(updated.revision, vec![delete()])?;
    assert!(removed.changed == 1 && titles.get("one")?.is_none());
    check_dirty(&db.view(), &[]);
    Ok(())
}

#[test]
fn invalid_final_edits_leave_both_collections_clean() -> Result<(), Error> {
    let db = Database::memory(catalog()?, rows().into())?;
    let before = db.view();
    let [(_, mut book), _, _, _] = rows();
    let mut extra_root = book.clone();
    extra_root["extra"] = json!(true);
    let mut extra_nested = book.clone();
    extra_nested["edition"]["extra"] = json!(true);
    let mismatch = Edit::replace("books", "b2", book.clone());
    book["id"] = json!("b3");
    let missing = Edit::replace("books", "b3", book.clone());
    book.as_object_mut().unwrap().remove("id");
    let no_key = Edit::put("books", book);
    for (edit, expected) in [
        (mismatch, Error::Document),
        (missing, Error::Missing),
        (no_key, Error::Document),
        (Edit::replace("books", "b1", extra_root), Error::Document),
        (Edit::replace("books", "b1", extra_nested), Error::Document),
    ] {
        let added = Edit::put("authors", json!({"id":"a3", "name":"New"}));
        let result = db.apply(before.revision(), vec![added, edit]);
        assert!(
            matches!(result, Err(error) if error == expected),
            "wrong edit error"
        );
        let fresh = db.view();
        assert!(fresh.revision() == before.revision());
        assert!(fresh.collection("authors")?.get("a3")?.is_none());
        check_baseline(&fresh)?;
        check_baseline(&before)?;
    }
    Ok(())
}

#[test]
fn even_no_ops_require_the_current_database_revision() -> Result<(), Error> {
    let db = Database::memory(catalog()?, rows().into())?;
    let other = Database::memory(catalog()?, rows().into())?;
    let base = db.view().revision();
    assert!(matches!(
        db.apply(other.view().revision(), vec![]),
        Err(Error::Stale)
    ));
    let [(_, first), (_, second), _, _] = rows();
    let absent = || Edit::delete("books", "absent");
    for edits in [
        vec![],
        vec![
            absent(),
            Edit::put("books", first.clone()),
            Edit::replace("books", "b2", second.clone()),
        ],
    ] {
        let outcome = db.apply(base.clone(), edits)?;
        assert!(outcome.changed == 0 && outcome.revision == base);
        assert!(db.view().revision() == base);
        check_baseline(&db.view())?;
    }

    let mut changed = first;
    changed["stock"] = json!(4);
    let outcome = db.apply(
        base.clone(),
        vec![
            absent(),
            Edit::put("books", changed.clone()),
            Edit::replace("books", "b2", second),
        ],
    )?;
    assert!(outcome.changed == 1 && outcome.revision != base);
    assert!(matches!(db.apply(base, vec![absent()]), Err(Error::Stale)));
    let fresh = db.view();
    assert!(fresh.revision() == outcome.revision);
    assert!(fresh.collection("books")?.get("b1")? == Some(changed));
    check_dirty(&fresh, &[("books", "b1")]);
    check_baseline(&other.view())?;
    Ok(())
}

#[test]
fn replacement_can_reference_an_author_added_later_in_the_batch() -> Result<(), Error> {
    let db = Database::memory(catalog()?, rows().into())?;
    let original = db.view();
    let base = original.revision();
    let books = db.collection("books")?;
    let authors = db.collection("authors")?;
    let [(_, mut first), (_, second), _, _] = rows();
    first["authorId"] = json!("a3");
    let replace = || Edit::replace("books", "b1", first.clone());

    let rejected = db.apply(base.clone(), vec![replace()]);
    assert!(matches!(rejected, Err(Error::Reference)));
    let unchanged = db.view();
    assert!(unchanged.revision() == base);
    check_baseline(&unchanged)?;
    assert!(authors.get("a3")?.is_none());
    assert!(by_author(&books, "a3")?.is_empty());

    let author = json!({"id":"a3", "name":"Kim"});
    let moved = db.apply(
        base.clone(),
        vec![replace(), Edit::put("authors", author.clone())],
    )?;
    let fresh = db.view();
    assert!(moved.changed == 2 && moved.revision != base);
    assert!(fresh.revision() == moved.revision);
    let check_move = || -> Result<(), Error> {
        let current = db.view();
        assert!(current.revision() == moved.revision);
        assert!(authors.get("a3")?.as_ref() == Some(&author));
        assert!(books.get("b1")?.as_ref() == Some(&first));
        assert!(by_author(&books, "a1")?.as_slice() == std::slice::from_ref(&second));
        assert!(by_author(&books, "a3")?.as_slice() == std::slice::from_ref(&first));
        check_dirty(&current, &[("authors", "a3"), ("books", "b1")]);
        Ok(())
    };
    check_move()?;
    let deletion = db.apply(fresh.revision(), vec![Edit::delete("authors", "a3")]);
    assert!(matches!(deletion, Err(Error::Reference)));
    check_move()?;
    check_baseline(&original)?;
    Ok(())
}
