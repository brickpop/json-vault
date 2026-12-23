mod selection;

use json_vault::{Database, Document, Edit, Error, View};
use selection::{item, padded_rows, selection_db};

fn unchanged(db: &Database, before: &View, expected: &Document) -> Result<(), Error> {
    let id = expected["id"].as_str().unwrap();
    for view in [before, &db.view()] {
        assert!(view.revision() == before.revision() && view.dirty_keys().is_empty());
        let items = view.collection("items")?;
        assert!(items.get(id)?.as_ref() == Some(expected));
        let hits = items.find().where_eq("code", id).collect()?;
        assert!(hits.as_slice() == std::slice::from_ref(expected));
    }
    Ok(())
}

#[test]
fn match_limit_precedes_even_an_unchanged_assignment() -> Result<(), Error> {
    for count in [10_000, 10_001] {
        let mut input = vec![item(0, "other")];
        input.extend((1..=count).map(|i| item(i, "m")));
        let db = selection_db(input)?;
        let before = db.view();
        let items = db.collection("items")?;
        let mut calls = 0;
        let result = items.find().where_eq("group", "m").update_many(|row| {
            calls += 1;
            assert!(*row == item(calls, "m"));
            Ok(())
        });
        if count == 10_000 {
            let outcome = result?;
            assert!(
                calls == count && outcome.changed == 0 && outcome.revision == before.revision()
            );
        } else {
            assert!(calls == 0 && matches!(result, Err(Error::LimitExceeded)));
        }
        unchanged(&db, &before, &item(count, "m"))?;
        unchanged(&db, &before, &item(0, "other"))?;
        if count == 10_001 {
            let stale = items.find().where_eq("group", "m");
            let removed = db.apply(before.revision(), vec![Edit::delete("items", "00000")])?;
            let result = stale.update_many(|_| panic!("stale selection ran a callback"));
            assert!(matches!(result, Err(Error::Stale)));
            assert!(db.view().revision() == removed.revision);
            assert!(items.get("00000")?.is_none());
        }
    }
    Ok(())
}

#[test]
fn input_and_output_have_separate_eight_mib_limits() -> Result<(), Error> {
    for extra in [0, 1] {
        let db = selection_db(padded_rows(extra))?;
        let before = db.view();
        let items = db.collection("items")?;
        let selected = || items.find().where_eq("group", "m");
        let mut calls = 0;
        let result = selected().update_many(|row| {
            calls += 1;
            // All eight earlier outputs count, even though unchanged.
            if calls == 9 {
                let text = row["note"].as_str().ok_or(Error::Document)?.to_owned() + "x";
                row["note"] = Document::String(text);
            }
            Ok(())
        });
        assert!(matches!(result, Err(Error::LimitExceeded)));
        assert!(calls == if extra == 0 { 9 } else { 0 });
        for expected in padded_rows(extra) {
            unchanged(&db, &before, &expected)?;
        }
        if extra == 0 {
            let accepted = selected().update_many(|row| {
                row["group"] = "n".into();
                Ok(())
            })?;
            assert!(accepted.changed == 9 && accepted.revision != before.revision());
            assert!(selected().collect()?.is_empty());
            assert!(items.find().where_eq("group", "n").collect()?.len() == 9);
        } else {
            assert!(matches!(selected().collect(), Err(Error::LimitExceeded)));
        }
    }
    Ok(())
}

#[test]
fn one_transformed_document_has_its_own_byte_limit() -> Result<(), Error> {
    let original = item(1, "m");
    let padding = (1 << 20) - original.to_string().len();
    let db = selection_db(vec![original.clone()])?;
    let before = db.view();
    let items = db.collection("items")?;
    let resize = |bytes| {
        items.find().where_eq("group", "m").update_many(|row| {
            row["note"] = Document::String("x".repeat(bytes));
            Ok(())
        })
    };
    assert!(matches!(resize(padding + 1), Err(Error::LimitExceeded)));
    unchanged(&db, &before, &original)?;
    let accepted = resize(padding)?;
    assert!(accepted.changed == 1 && accepted.revision != before.revision());
    let saved = items.get("00001")?.ok_or(Error::Missing)?;
    assert!(saved.to_string().len() == 1 << 20);
    assert!(items.find().where_eq("group", "m").collect()? == [saved]);
    Ok(())
}

#[test]
fn penultimate_output_overflow_stops_before_the_last_match() -> Result<(), Error> {
    let mut input = padded_rows(0);
    let tail = item(10, "m");
    let tail_bytes = tail.to_string().len();
    // Make room for the tenth match without changing the 8 MiB input total.
    let ninth = input.last_mut().unwrap();
    let padding = ninth["note"].as_str().unwrap().len() - tail_bytes;
    ninth["note"] = Document::String("x".repeat(padding));
    input.push(tail);
    let db = selection_db(input.clone())?;
    let before = db.view();
    let items = db.collection("items")?;
    let mut calls = 0;
    let result = items.find().where_eq("group", "m").update_many(|row| {
        calls += 1;
        assert!(calls <= 9 && *row == input[calls], "unexpected callback");
        if calls == 1 {
            row["group"] = "n".into();
        } else if calls == 9 {
            row["note"] = Document::String("x".repeat(padding + tail_bytes + 1));
            assert!(row.to_string().len() == 388_609);
        }
        Ok(())
    });
    assert!(matches!(result, Err(Error::LimitExceeded)) && calls == 9);
    for row in &input {
        unchanged(&db, &before, row)?;
    }
    for view in [&before, &db.view()] {
        let items = view.collection("items")?;
        let group = |key| items.find().where_eq("group", key).collect();
        assert!(group("m")? == input[1..]);
        assert!(group("n")?.is_empty());
        assert!(group("other")? == input[..1]);
    }
    Ok(())
}
