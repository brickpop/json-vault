mod common;

use common::{catalog, rows};
use json_vault::{Collection, Database, DbSchema, Document, Edit, Error, Model, Type, View};
use serde_json::json;

fn by_author(books: &Collection, id: &str) -> Result<Vec<Document>, Error> {
    books.find().where_eq("authorId", id).collect()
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
    Ok(())
}

#[test]
fn move_both_books_and_delete_the_author_together() -> Result<(), Error> {
    let db = Database::memory(catalog()?, rows().into())?;
    let original = db.view();
    let base = original.revision();
    let held = db.view().collection("books")?;
    let books = original.collection("books")?;
    let mut first = books.get("b1")?.ok_or(Error::Missing)?;
    let mut second = books.get("b2")?.ok_or(Error::Missing)?;
    first["authorId"] = json!("a2");
    second["authorId"] = json!("a2");

    let incomplete = db.apply(
        base.clone(),
        vec![
            Edit::put("books", first.clone()),
            Edit::delete("authors", "a1"),
        ],
    );
    assert!(matches!(incomplete, Err(Error::Reference)));
    let unchanged = db.view();
    assert!(unchanged.revision() == base);
    check_baseline(&unchanged)?;

    let pinned = held.find().where_eq("authorId", "a1");
    // Delete first so only the complete candidate has valid references.
    let moved = db.apply(
        base.clone(),
        vec![
            Edit::delete("authors", "a1"),
            Edit::put("books", second.clone()),
            Edit::put("books", first.clone()),
        ],
    )?;
    let fresh = db.view();
    assert!(moved.changed == 3 && moved.revision != base);
    assert!(fresh.revision() == moved.revision);
    assert!(fresh.collection("authors")?.get("a1")?.is_none());
    let current = fresh.collection("books")?;
    assert!(current.get("b1")?.as_ref() == Some(&first));
    assert!(current.get("b2")?.as_ref() == Some(&second));
    assert!(by_author(&current, "a1")?.is_empty());
    assert!(by_author(&current, "a2")? == [first, second]);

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
    let db = Database::memory_with_limits(
        catalog()?,
        input,
        json_vault::Limits::default().max_selection_bytes(8 * (1 << 20)),
    )?;
    let books = db.view().collection("books")?;
    let select = || {
        db.view()
            .collection("books")
            .unwrap()
            .find()
            .where_eq("genre", "Thriller")
    };
    let base = db.view().revision();
    let last = books.get("b9")?.ok_or(Error::Missing)?;
    let mut longer = last.clone();
    longer["title"] = json!(format!(
        "{}x",
        last["title"].as_str().ok_or(Error::Document)?
    ));

    let exact = select();
    let grown = db.apply(base.clone(), vec![Edit::put("books", longer.clone())])?;
    assert!(grown.changed == 1 && grown.revision != base);
    let hits = exact.collect()?;
    assert!(hits.len() == 9 && hits.last() == Some(&last));
    drop(hits);
    assert!(matches!(select().collect(), Err(Error::LimitExceeded)));
    assert!(db.view().collection("books")?.get("b9")?.as_ref() == Some(&longer));

    let oversized = select();
    let restored = db.apply(
        grown.revision.clone(),
        vec![Edit::put("books", last.clone())],
    )?;
    assert!(restored.changed == 1 && restored.revision != grown.revision);
    assert!(restored.revision != base && restored.revision == db.view().revision());
    assert!(matches!(oversized.collect(), Err(Error::LimitExceeded)));
    let hits = select().collect()?;
    assert!(hits.len() == 9 && hits.last() == Some(&last));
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
    let rejected = db.apply(before.revision(), vec![Edit::delete("nodes", "root")]);
    assert!(matches!(rejected, Err(Error::Reference)));
    assert!(db.view().revision() == before.revision());
    let deleted = db.apply(
        before.revision(),
        vec![Edit::delete("nodes", "root"), Edit::delete("nodes", "leaf")],
    )?;
    assert!(deleted.changed == 2 && deleted.revision == db.view().revision());
    for id in ["root", "leaf"] {
        assert!(db.view().collection("nodes")?.get(id)?.is_none());
        assert!(before.collection("nodes")?.get(id)?.is_some());
    }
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
    let titles = || db.view().collection("titles").unwrap();
    let first = json!({"isbn":"one", "title":"Tides"});
    let second = json!({"isbn":"one", "title":"Wind"});
    let inserted = db.apply(
        db.view().revision(),
        vec![Edit::put("titles", first.clone())],
    )?;
    assert!(inserted.changed == 1 && titles().get("one")?.as_ref() == Some(&first));
    let put = || Edit::put("titles", second.clone());
    let update = || Edit::update("titles", "one", json!({"title":"Wind"}));
    let delete = || Edit::delete("titles", "one");
    for edits in [
        vec![put(), update()],
        vec![update(), delete()],
        vec![delete(), put()],
    ] {
        assert!(matches!(
            db.apply(inserted.revision.clone(), edits),
            Err(Error::Duplicate)
        ));
        assert!(db.view().revision() == inserted.revision);
        assert!(titles().get("one")?.as_ref() == Some(&first));
    }
    let updated = db.apply(inserted.revision, vec![put()])?;
    assert!(updated.changed == 1 && titles().get("one")?.as_ref() == Some(&second));
    assert!(
        titles()
            .find()
            .where_eq("title", "Tides")
            .collect()?
            .is_empty()
    );
    assert!(titles().find().where_eq("title", "Wind").collect()? == [second]);
    let removed = db.apply(updated.revision, vec![delete()])?;
    assert!(removed.changed == 1 && titles().get("one")?.is_none());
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
    let mismatch = Edit::update("books", "b2", json!({"id":"b1"}));
    book["id"] = json!("b3");
    let missing = Edit::update("books", "b3", json!({"title":"missing"}));
    book.as_object_mut().unwrap().remove("id");
    let no_key = Edit::put("books", book);
    for (edit, expected) in [
        (mismatch, Error::Document),
        (missing, Error::Missing),
        (no_key, Error::Document),
        (Edit::put("books", extra_root), Error::Document),
        (Edit::put("books", extra_nested), Error::Document),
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
            Edit::put("books", second.clone()),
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
            Edit::put("books", second),
        ],
    )?;
    assert!(outcome.changed == 1 && outcome.revision != base);
    assert!(matches!(db.apply(base, vec![absent()]), Err(Error::Stale)));
    let fresh = db.view();
    assert!(fresh.revision() == outcome.revision);
    assert!(fresh.collection("books")?.get("b1")? == Some(changed));
    check_baseline(&other.view())?;
    Ok(())
}

#[test]
fn replacement_can_reference_an_author_added_later_in_the_batch() -> Result<(), Error> {
    let db = Database::memory(catalog()?, rows().into())?;
    let original = db.view();
    let base = original.revision();
    let books = db.view().collection("books")?;
    let authors = db.view().collection("authors")?;
    let [(_, mut first), (_, second), _, _] = rows();
    first["authorId"] = json!("a3");
    let replace = || Edit::put("books", first.clone());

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
        let authors = current.collection("authors")?;
        let books = current.collection("books")?;
        assert!(authors.get("a3")?.as_ref() == Some(&author));
        assert!(books.get("b1")?.as_ref() == Some(&first));
        assert!(by_author(&books, "a1")?.as_slice() == std::slice::from_ref(&second));
        assert!(by_author(&books, "a3")?.as_slice() == std::slice::from_ref(&first));
        Ok(())
    };
    check_move()?;
    let deletion = db.apply(fresh.revision(), vec![Edit::delete("authors", "a3")]);
    assert!(matches!(deletion, Err(Error::Reference)));
    check_move()?;
    check_baseline(&original)?;
    Ok(())
}

#[test]
fn update_sets_top_level_fields_and_validates_the_whole_row() -> Result<(), Error> {
    let db = Database::memory(catalog()?, rows().into())?;
    let original = db.view();
    let book = original
        .collection("books")?
        .get("b1")?
        .ok_or(Error::Missing)?;

    for fields in [
        json!({"edition":{"year":2026}}),
        json!({"id":"b2"}),
        json!({"extra":true}),
        json!(null),
    ] {
        assert!(matches!(
            db.apply(
                original.revision(),
                vec![Edit::update("books", "b1", fields)]
            ),
            Err(Error::Document)
        ));
        assert_eq!(db.view().revision(), original.revision());
    }
    assert!(matches!(
        db.apply(
            original.revision(),
            vec![Edit::update("books", "absent", json!({"stock":1}))]
        ),
        Err(Error::Missing)
    ));

    let changed = db.apply(
        original.revision(),
        vec![Edit::update(
            "books",
            "b1",
            json!({"stock":4,"edition":{"year":2026,"languages":["de"]}}),
        )],
    )?;
    assert_eq!(changed.changed, 1);
    let mut expected = book.clone();
    expected["stock"] = json!(4);
    expected["edition"] = json!({"year":2026,"languages":["de"]});
    assert_eq!(db.view().collection("books")?.get("b1")?, Some(expected));
    assert_eq!(original.collection("books")?.get("b1")?, Some(book));
    let unchanged = db.apply(
        changed.revision.clone(),
        vec![Edit::update("books", "b1", json!({}))],
    )?;
    assert_eq!(unchanged.changed, 0);
    assert_eq!(unchanged.revision, changed.revision);
    Ok(())
}

#[test]
fn duplicate_target_precedes_missing_update_and_long_collection_is_unknown() -> Result<(), Error> {
    let db = Database::memory(catalog()?, rows().into())?;
    let base = db.view().revision();
    let result = db.apply(base.clone(), vec![
        Edit::put("books", json!({"id":"b3","authorId":"a1","title":"x","genre":"g","stock":1,"edition":{"year":2024,"languages":["en"]}})),
        Edit::update("books", "b3", json!({"title":"y"})),
    ]);
    assert!(matches!(result, Err(Error::Duplicate)));
    assert_eq!(db.view().revision(), base);
    assert!(matches!(
        db.apply(base, vec![Edit::delete(&"x".repeat(257), "b1")]),
        Err(Error::Collection)
    ));
    Ok(())
}

#[test]
fn impossible_ids_have_read_delete_and_update_rules() -> Result<(), Error> {
    let db = Database::memory(catalog()?, rows().into())?;
    let books = db.view().collection("books")?;
    for id in ["".to_owned(), "x".repeat(257)] {
        assert!(books.get(&id)?.is_none());
        let before = db.view().revision();
        let deleted = db.apply(before.clone(), vec![Edit::delete("books", &id)])?;
        assert_eq!(deleted.changed, 0);
        assert_eq!(deleted.revision, before);
        assert!(matches!(
            db.apply(
                before.clone(),
                vec![Edit::update("books", &id, json!({"title":"x"}))]
            ),
            Err(Error::Missing)
        ));
        let mut candidate = rows()[0].1.clone();
        candidate["id"] = json!(id);
        let expected = if id.is_empty() {
            Error::Document
        } else {
            Error::LimitExceeded
        };
        assert!(matches!(
            db.apply(before.clone(), vec![Edit::put("books", candidate)]),
            Err(error) if error == expected
        ));
        assert!(matches!(
            db.apply(
                before,
                vec![
                    Edit::delete("books", &id),
                    Edit::update("books", &id, json!({}))
                ]
            ),
            Err(Error::Duplicate)
        ));
    }
    Ok(())
}

#[test]
fn unknown_collection_names_match_across_load_read_and_edit() -> Result<(), Error> {
    for length in [65, 257] {
        let name = "x".repeat(length);
        let row = json!({"id":"a"});
        assert!(matches!(
            Database::memory(catalog()?, vec![(name.as_str(), row)]),
            Err(Error::Collection)
        ));
        let db = Database::memory(catalog()?, rows().into())?;
        assert!(matches!(
            db.view().collection(&name),
            Err(Error::Collection)
        ));
        assert!(matches!(
            db.apply(db.view().revision(), vec![Edit::delete(&name, "a")]),
            Err(Error::Collection)
        ));
    }
    Ok(())
}

#[test]
fn preview_checks_the_batch_without_publishing() -> Result<(), Error> {
    let limits = json_vault::Limits::default().max_rows(4);
    let db = Database::memory_with_limits(catalog()?, rows().into(), limits)?;
    let view = db.view();
    let base = view.revision();
    for (edit, expected) in [
        (
            Edit::update("books", "b1", json!({"stock":"many"})),
            Error::Document,
        ),
        (Edit::delete("authors", "a1"), Error::Reference),
        (
            Edit::put("authors", json!({"id":"a3","name":"Kim"})),
            Error::LimitExceeded,
        ),
    ] {
        assert_eq!(view.with(vec![edit.clone()]).err(), Some(expected));
        check_baseline(&view)?;
        check_baseline(&db.view())?;
        assert_eq!(db.view().revision(), base);
        assert_eq!(db.apply(base.clone(), vec![edit]).err(), Some(expected));
    }
    assert_eq!(
        view.with(vec![Edit::delete("books", "missing")])?
            .revision(),
        base
    );
    let edits = vec![
        Edit::delete("authors", "a1"),
        Edit::update("books", "b1", json!({"authorId":"a2"})),
        Edit::update("books", "b2", json!({"authorId":"a2"})),
    ];
    let preview = view.with(edits.clone())?;
    assert!(preview.collection("authors")?.get("a1")?.is_none());
    let books = preview.collection("books")?;
    assert!(by_author(&books, "a1")?.is_empty());
    let moved = by_author(&books, "a2")?;
    assert_eq!(moved.len(), 2);
    assert_eq!(
        preview.with(vec![Edit::delete("authors", "a2")]).err(),
        Some(Error::Reference)
    );
    assert_eq!(
        db.apply(preview.revision(), vec![]).err(),
        Some(Error::Stale)
    );
    assert_eq!(
        db.update_many(books.find(), |_| panic!("unexpected callback"))
            .err(),
        Some(Error::Stale)
    );
    check_baseline(&view)?;
    check_baseline(&db.view())?;
    assert_eq!(db.view().revision(), base);
    db.apply(base.clone(), edits.clone())?;
    assert_eq!(by_author(&db.view().collection("books")?, "a2")?, moved);
    assert_eq!(
        by_author(&view.with(edits.clone())?.collection("books")?, "a2")?,
        moved
    );
    assert_eq!(db.apply(base, edits).err(), Some(Error::Stale));
    Ok(())
}
