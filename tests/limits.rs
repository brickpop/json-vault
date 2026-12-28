mod common;

use common::{catalog, rows};
use json_vault::{Database, Document, Edit, Error, Limits};
use serde_json::json;

const MIB: usize = 1 << 20;

#[test]
fn only_the_final_setting_of_each_limit_is_validated() -> Result<(), Error> {
    type Setter = fn(Limits, usize) -> Limits;
    let setters: [(Setter, usize, usize); 3] = [
        (Limits::max_rows, 100_000, 1_000_000),
        (Limits::max_matches, 10_000, 1_000_000),
        (Limits::max_selection_bytes, 8 * MIB, 64 * MIB),
    ];
    for (set, default, ceiling) in setters {
        let load = |limits| Database::memory_with_limits(catalog()?, vec![], limits);
        for value in [1, default * 2, ceiling] {
            load(set(Limits::default(), value))?;
        }
        for value in [0, ceiling + 1, usize::MAX] {
            assert!(matches!(
                load(set(Limits::default(), value)),
                Err(Error::InvalidLimits)
            ));
        }
        load(set(set(Limits::default(), 0), default))?;
        assert!(matches!(
            load(set(set(Limits::default(), default), 0)),
            Err(Error::InvalidLimits)
        ));
    }
    Ok(())
}

#[test]
fn policy_precedes_batch_size_and_malformed_rows() -> Result<(), Error> {
    for (limits, expected) in [
        (Limits::default().max_matches(0), Error::InvalidLimits),
        (Limits::default(), Error::LimitExceeded),
    ] {
        let mut input = vec![("books", Document::Null); 100_001];
        let mut tail = Document::Null;
        for _ in 0..20_000 {
            tail = Document::Array(vec![tail]);
        }
        input.last_mut().unwrap().1 = tail;
        let result = Database::memory_with_limits(catalog()?, input, limits);
        assert!(
            matches!(result, Err(error) if error == expected),
            "wrong refusal"
        );
    }
    Ok(())
}

#[test]
fn held_queries_keep_their_snapshot_and_instance_policy() -> Result<(), Error> {
    let ordinary = Database::memory(catalog()?, rows().into())?;
    let small =
        Database::memory_with_limits(catalog()?, rows().into(), Limits::default().max_matches(1))?;
    let [(_, first), (_, second), _, _] = rows();
    let expected = [first, second];
    let all = ordinary.collection("books")?;
    let books = small.collection("books")?;
    let before = small.view();
    let selected = || books.find().where_eq("genre", "Thriller");
    let held = selected();
    assert!(matches!(selected().collect(), Err(Error::LimitExceeded)));
    assert!(books.get("b1")?.as_ref() == Some(&expected[0]));
    let refused = selected().update_many(|_| panic!("over-limit selection ran a callback"));
    assert!(matches!(refused, Err(Error::LimitExceeded)));
    assert!(small.view().revision() == before.revision() && small.view().dirty_keys().is_empty());

    let deleted = small.apply(before.revision(), vec![Edit::delete("books", "b2")])?;
    assert!(deleted.changed == 1 && deleted.revision != before.revision());
    assert!(matches!(held.collect(), Err(Error::LimitExceeded)));
    assert!(matches!(
        before
            .collection("books")?
            .find()
            .where_eq("genre", "Thriller")
            .collect(),
        Err(Error::LimitExceeded)
    ));
    assert!(selected().collect()? == expected[..1]);
    assert!(all.find().where_eq("genre", "Thriller").collect()? == expected);
    assert!(ordinary.view().dirty_keys().is_empty());
    Ok(())
}

#[test]
fn row_capacity_applies_to_the_final_catalog_in_either_order() -> Result<(), Error> {
    for insert_first in [true, false] {
        let db =
            Database::memory_with_limits(catalog()?, rows().into(), Limits::default().max_rows(4))?;
        let before = db.view();
        let authors = db.collection("authors")?;
        let dev = rows()[3].1.clone();
        let kim = json!({"id":"a3", "name":"Kim"});
        let insert = || Edit::put("authors", kim.clone());
        let rejected = db.apply(before.revision(), vec![insert()]);
        assert!(matches!(rejected, Err(Error::LimitExceeded)));
        assert!(db.view().revision() == before.revision() && db.view().dirty_keys().is_empty());
        assert!(authors.get("a3")?.is_none());
        assert!(authors.get("a2")?.as_ref() == Some(&dev));

        let mut edits = vec![insert(), Edit::delete("authors", "a2")];
        if !insert_first {
            edits.reverse();
        }
        let swapped = db.apply(before.revision(), edits)?;
        assert!(swapped.changed == 2 && swapped.revision != before.revision());
        assert!(authors.get("a2")?.is_none() && authors.get("a3")? == Some(kim));
        assert!(before.collection("authors")?.get("a2")?.as_ref() == Some(&dev));
        let restored = db.apply(
            swapped.revision,
            vec![
                Edit::put("authors", dev.clone()),
                Edit::delete("authors", "a3"),
            ],
        )?;
        assert!(restored.changed == 2 && restored.revision != before.revision());
        assert!(db.view().dirty_keys().is_empty());
        assert!(authors.get("a2")? == Some(dev) && authors.get("a3")?.is_none());
    }
    Ok(())
}

#[test]
fn custom_bytes_follow_the_pinned_index_after_a_title_resize() -> Result<(), Error> {
    let [(_, first), (_, mut second), _, _] = rows();
    let bytes = first.to_string().len() + second.to_string().len();
    let limits = Limits::default().max_selection_bytes(bytes - 1);
    let db = Database::memory_with_limits(catalog()?, rows().into(), limits)?;
    let books = db.collection("books")?;
    let select = || books.find().where_eq("genre", "Thriller");
    let held = select();
    let before = db.view();
    assert!(matches!(select().collect(), Err(Error::LimitExceeded)));
    assert!(books.get("b2")?.as_ref() == Some(&second));
    assert!(
        books
            .find()
            .where_eq("genre", "absent")
            .collect()?
            .is_empty()
    );
    let refused = select().update_many(|_| panic!("byte limit must precede callbacks"));
    assert!(matches!(refused, Err(Error::LimitExceeded)));
    assert!(db.view().revision() == before.revision() && db.view().dirty_keys().is_empty());

    second["title"] = json!("Win");
    let edit = db.apply(
        before.revision(),
        vec![Edit::replace("books", "b2", second.clone())],
    )?;
    assert!(edit.changed == 1 && edit.revision == db.view().revision());
    assert!(matches!(held.collect(), Err(Error::LimitExceeded)));
    assert!(select().collect()? == [first, second]);
    Ok(())
}

#[test]
fn filtered_output_charges_unchanged_books_at_the_custom_ceiling() -> Result<(), Error> {
    let [(_, first), (_, second), _, _] = rows();
    let bytes = first.to_string().len() + second.to_string().len();
    let limits = Limits::default().max_selection_bytes(bytes);
    let db = Database::memory_with_limits(catalog()?, rows().into(), limits)?;
    let books = db.collection("books")?;
    let selected = || books.find().where_eq("genre", "Thriller");
    let before = db.view();
    let expected = [first, second];
    let mut calls = 0;
    let result = selected().update_many(|book| {
        assert!(*book == expected[calls]);
        calls += 1;
        if calls == 1 {
            book["genre"] = json!("Thrillers");
        }
        Ok(())
    });
    assert!(matches!(result, Err(Error::LimitExceeded)) && calls == 2);
    for view in [&before, &db.view()] {
        assert!(view.revision() == before.revision() && view.dirty_keys().is_empty());
        let books = view.collection("books")?;
        for (i, id) in ["b1", "b2"].into_iter().enumerate() {
            assert!(books.get(id)?.as_ref() == Some(&expected[i]));
        }
        let lookup = |field, value| books.find().where_eq(field, value).collect();
        assert!(lookup("genre", "Thriller")? == expected);
        assert!(lookup("genre", "Thrillers")?.is_empty());
        assert!(lookup("authorId", "a1")? == expected);
    }
    let accepted = selected().update_many(|book| {
        book["genre"] = json!("Thriller");
        Ok(())
    })?;
    assert!(accepted.changed == 0 && accepted.revision == before.revision());
    Ok(())
}

#[test]
fn row_and_match_overrides_survive_either_setter_order() -> Result<(), Error> {
    for limits in [
        Limits::default().max_rows(4).max_matches(1),
        Limits::default().max_matches(1).max_rows(4),
    ] {
        let db = Database::memory_with_limits(catalog()?, rows().into(), limits)?;
        let base = db.view().revision();
        let fifth = Edit::put("authors", json!({"id":"a3","name":"Kim"}));
        assert!(matches!(
            db.apply(base.clone(), vec![fifth]),
            Err(Error::LimitExceeded)
        ));
        let hits = db
            .collection("books")?
            .find()
            .where_eq("genre", "Thriller")
            .collect();
        assert!(matches!(hits, Err(Error::LimitExceeded)));

        let fresh = db.view();
        assert!(fresh.revision() == base && fresh.dirty_keys().is_empty());
        assert!(fresh.collection("authors")?.get("a3")?.is_none());
        for (collection, expected) in rows() {
            let id = expected["id"].as_str().ok_or(Error::Document)?;
            assert!(fresh.collection(collection)?.get(id)?.as_ref() == Some(&expected));
        }
    }
    Ok(())
}
