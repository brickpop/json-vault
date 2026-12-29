mod common;

use common::{catalog, rows};
use json_vault::{Database, Edit, Error};
use serde_json::json;

#[test]
fn catalog_flow() -> Result<(), Error> {
    let [(_, mut first), (_, mut second), (_, ada), (_, dev)] = rows();
    let db = Database::memory(catalog()?, rows().into())?;
    let original = db.view();
    let books = original.collection("books")?;
    let pinned = db.view().collection("books")?;
    let thrillers = || {
        db.view()
            .collection("books")
            .unwrap()
            .find()
            .where_eq("genre", "Thriller")
    };
    let selected = thrillers();
    let by_ada = pinned.find().where_eq("authorId", "a1");
    assert!(books.get("b1")?.as_ref() == Some(&first));
    assert!(books.get("b2")?.as_ref() == Some(&second));
    let loaded = books.find().where_eq("authorId", "a1").collect()?;
    assert!(loaded == [first.clone(), second.clone()]);

    first["authorId"] = json!("a2");
    second["authorId"] = json!("a2");
    let incomplete = db.apply(
        original.revision(),
        vec![
            Edit::put("books", first.clone()),
            Edit::delete("authors", "a1"),
        ],
    );
    assert!(matches!(incomplete, Err(Error::Reference)));
    assert!(db.view().revision() == original.revision());
    assert!(pinned.find().where_eq("authorId", "a1").collect()? == loaded);
    assert!(
        db.view()
            .collection("books")?
            .find()
            .where_eq("authorId", "a1")
            .collect()?
            == loaded
    );
    assert!(db.view().collection("authors")?.get("a1")?.as_ref() == Some(&ada));

    let moved = db.apply(
        original.revision(),
        vec![
            Edit::put("books", first.clone()),
            Edit::put("books", second.clone()),
            Edit::delete("authors", "a1"),
        ],
    )?;
    assert!(moved.changed == 3 && moved.revision != original.revision());
    assert!(by_ada.collect()? == loaded);
    assert!(original.collection("authors")?.get("a1")? == Some(ada));

    let before = db.view();
    let expected = [first, second];
    let check_move = || -> Result<(), Error> {
        for view in [&before, &db.view()] {
            assert!(view.revision() == moved.revision);
            let authors = view.collection("authors")?;
            assert!(authors.get("a1")?.is_none());
            assert!(authors.get("a2")?.as_ref() == Some(&dev));
            let books = view.collection("books")?;
            for (id, wanted) in ["b1", "b2"].into_iter().zip(&expected) {
                assert!(books.get(id)?.as_ref() == Some(wanted));
            }
            let lookup = |field, value| books.find().where_eq(field, value).collect();
            assert!(lookup("authorId", "a1")?.is_empty());
            assert!(lookup("authorId", "a2")? == expected);
            assert!(lookup("genre", "Thriller")? == expected);
            assert!(lookup("genre", "Mystery")?.is_empty());
        }
        Ok(())
    };
    check_move()?;
    let mut calls = 0;
    let stale = db.update_many(selected, |_| {
        calls += 1;
        Ok(())
    });
    assert!(matches!(stale, Err(Error::Stale)) && calls == 0);
    check_move()?;

    let sale = db.update_many(thrillers(), |book| {
        assert!(*book == expected[calls]);
        calls += 1;
        let stock = book["stock"]
            .as_i64()
            .ok_or(Error::Callback("invalid stock"))?;
        if stock <= 0 {
            return Err(Error::Callback("out of stock"));
        }
        book["stock"] = (stock - 1).into();
        Ok(())
    });
    assert!(matches!(sale, Err(Error::Callback("out of stock"))) && calls == 2);
    check_move()?;

    // Change the first book’s genre privately, then fail on the second book.
    calls = 0;
    let reclassify = db.update_many(thrillers(), |book| {
        assert!(*book == expected[calls]);
        calls += 1;
        if book["id"] == "b2" {
            return Err(Error::Callback("reclassification refused"));
        }
        book["genre"] = json!("Mystery");
        Ok(())
    });
    assert!(matches!(reclassify, Err(Error::Callback("reclassification refused"))) && calls == 2);
    check_move()?;

    let restock = || {
        db.update_many(thrillers(), |book| {
            book["stock"] = json!(4);
            Ok(())
        })
    };
    let restocked = restock()?;
    assert!(restocked.changed == 2 && restocked.revision != moved.revision);
    assert!(db.view().revision() == restocked.revision);
    let held = before.collection("books")?;
    let mut updated = expected.clone();
    for (i, id) in ["b1", "b2"].into_iter().enumerate() {
        assert!(held.get(id)?.as_ref() == Some(&expected[i]));
        updated[i]["stock"] = json!(4);
        assert!(db.view().collection("books")?.get(id)?.as_ref() == Some(&updated[i]));
    }
    assert!(thrillers().collect()? == updated);
    let repeated = restock()?;
    assert!(repeated.changed == 0 && repeated.revision == restocked.revision);
    assert!(db.view().revision() == restocked.revision);
    assert!(thrillers().collect()? == updated);
    Ok(())
}
