mod common;

use common::{catalog, rows};
use json_vault::{Database, Document, Edit, Error, Limits};
use serde_json::json;

const MIB: usize = 1 << 20;

#[test]
fn only_the_final_setting_of_each_limit_is_validated() -> Result<(), Error> {
    type Setter = fn(Limits, usize) -> Limits;
    let setters: [(Setter, usize, usize); 3] = [
        (Limits::max_rows, 1_000_000, 1_000_000),
        (Limits::max_selection_bytes, 64 * MIB, 64 * MIB),
        (Limits::max_memory_bytes, 1_500_000_000, 1_500_000_000),
    ];
    for (set, default, ceiling) in setters {
        let load = |limits| Database::memory_with_limits(catalog()?, vec![], limits);
        for value in [1, default] {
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
fn lower_memory_limit_rejects_complete_candidate_and_preserves_revision() -> Result<(), Error> {
    let schema = large_items_schema()?;
    let row = json!({"id":"a","group":"g","body":"x"});
    let db = Database::memory_with_limits(
        schema,
        vec![("items", row.clone())],
        Limits::default().max_memory_bytes(1_500),
    )?;
    let before = db.view();
    let next = json!({"id":"b","group":"g","body":"x"});
    assert!(matches!(
        db.apply(before.revision(), vec![Edit::put("items", next)]),
        Err(Error::LimitExceeded)
    ));
    assert_eq!(db.view().revision(), before.revision());
    assert_eq!(db.view().collection("items")?.get("a")?, Some(row));
    assert!(db.view().collection("items")?.get("b")?.is_none());
    Ok(())
}

#[test]
fn policy_precedes_batch_size_and_malformed_rows() -> Result<(), Error> {
    for (limits, expected) in [
        (Limits::default().max_rows(0), Error::InvalidLimits),
        (Limits::default(), Error::LimitExceeded),
    ] {
        let mut input = vec![("books", Document::Null); 1_000_001];
        let mut tail = Document::Null;
        for _ in 0..12 {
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
fn row_capacity_applies_to_the_final_catalog_in_either_order() -> Result<(), Error> {
    for insert_first in [true, false] {
        let db =
            Database::memory_with_limits(catalog()?, rows().into(), Limits::default().max_rows(4))?;
        let before = db.view();
        let authors = db.view().collection("authors")?;
        let dev = rows()[3].1.clone();
        let kim = json!({"id":"a3", "name":"Kim"});
        let insert = || Edit::put("authors", kim.clone());
        let rejected = db.apply(before.revision(), vec![insert()]);
        assert!(matches!(rejected, Err(Error::LimitExceeded)));
        assert!(db.view().revision() == before.revision());
        assert!(authors.get("a3")?.is_none());
        assert!(db.view().collection("authors")?.get("a3")?.is_none());
        assert!(authors.get("a2")?.as_ref() == Some(&dev));

        let mut edits = vec![insert(), Edit::delete("authors", "a2")];
        if !insert_first {
            edits.reverse();
        }
        let swapped = db.apply(before.revision(), edits)?;
        assert!(swapped.changed == 2 && swapped.revision != before.revision());
        let current = db.view().collection("authors")?;
        assert!(current.get("a2")?.is_none() && current.get("a3")? == Some(kim));
        assert!(before.collection("authors")?.get("a2")?.as_ref() == Some(&dev));
        let restored = db.apply(
            swapped.revision,
            vec![
                Edit::put("authors", dev.clone()),
                Edit::delete("authors", "a3"),
            ],
        )?;
        assert!(restored.changed == 2 && restored.revision != before.revision());
        let current = db.view().collection("authors")?;
        assert!(current.get("a2")? == Some(dev) && current.get("a3")?.is_none());
    }
    Ok(())
}

#[test]
fn custom_bytes_follow_the_pinned_view_after_a_title_resize() -> Result<(), Error> {
    let [(_, first), (_, mut second), _, _] = rows();
    let bytes = first.to_string().len() + second.to_string().len();
    let limits = Limits::default().max_selection_bytes(bytes - 1);
    let db = Database::memory_with_limits(catalog()?, rows().into(), limits)?;
    let books = db.view().collection("books")?;
    let select = || {
        db.view()
            .collection("books")
            .unwrap()
            .find()
            .where_eq("genre", "Thriller")
    };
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
    assert!(db.view().revision() == before.revision());

    second["title"] = json!("Win");
    let edit = db.apply(before.revision(), vec![Edit::put("books", second.clone())])?;
    assert!(edit.changed == 1 && edit.revision == db.view().revision());
    assert!(matches!(held.collect(), Err(Error::LimitExceeded)));
    assert!(select().collect()? == [first, second]);
    Ok(())
}

fn large_items_schema() -> Result<json_vault::DbSchema, Error> {
    use json_vault::{DbSchema, Model, Type};
    DbSchema::new(1)
        .add_model(
            Model::closed("items")
                .primary_key("id", Type::Text)
                .required("group", Type::Text)
                .index("group")
                .required("body", Type::Text),
        )
        .build()
}

#[test]
fn defaults_admit_more_than_the_old_row_limit() -> Result<(), Error> {
    let schema = large_items_schema()?;
    let input = (0..100_001)
        .map(|n| {
            (
                "items",
                json!({"id": format!("b{n:06}"), "group":"g", "body":""}),
            )
        })
        .collect();
    let db = Database::memory(schema, input)?;
    assert_eq!(
        db.view()
            .collection("items")?
            .find()
            .where_eq("group", "g")
            .collect()?
            .len(),
        100_001
    );
    Ok(())
}

#[test]
fn default_selection_admits_more_than_eight_mib() -> Result<(), Error> {
    let schema = large_items_schema()?;
    let body = "x".repeat(MIB - 128);
    let rows = (0..9)
        .map(|n| {
            (
                "items",
                json!({"id": format!("b{n}"), "group":"g", "body":body}),
            )
        })
        .collect();
    let db = Database::memory(schema, rows)?;
    assert_eq!(
        db.view()
            .collection("items")?
            .find()
            .where_eq("group", "g")
            .collect()?
            .len(),
        9
    );
    Ok(())
}

#[test]
fn update_can_exceed_collect_limit() -> Result<(), Error> {
    let schema = large_items_schema()?;
    let rows = (0..9)
        .map(|n| {
            (
                "items",
                json!({"id": format!("b{n}"), "group":"g", "body":""}),
            )
        })
        .collect();
    let db =
        Database::memory_with_limits(schema, rows, Limits::default().max_selection_bytes(8 * MIB))?;
    let query = || {
        db.view()
            .collection("items")
            .unwrap()
            .find()
            .where_eq("group", "g")
    };
    let big = "x".repeat(MIB - 128);
    assert_eq!(
        db.update_many(query(), |row| {
            row["body"] = json!(big);
            Ok(())
        })?
        .changed,
        9
    );
    assert!(matches!(query().collect(), Err(Error::LimitExceeded)));
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn update_stops_when_changed_outputs_reach_database_cap() -> Result<(), Error> {
    let schema = large_items_schema()?;
    let rows = (0..300)
        .map(|n| {
            (
                "items",
                json!({"id": format!("b{n:03}"), "group":"g", "body":""}),
            )
        })
        .collect();
    let db = Database::memory(schema, rows)?;
    let before = db.view();
    let query = before.collection("items")?.find().where_eq("group", "g");
    let big = "x".repeat(MIB - 128);
    let mut calls = 0;
    assert!(matches!(
        db.update_many(query, |row| {
            calls += 1;
            row["body"] = json!(big);
            Ok(())
        }),
        Err(Error::LimitExceeded)
    ));
    assert_eq!(calls, 257);
    assert_eq!(db.view().revision(), before.revision());
    assert_eq!(
        db.view().collection("items")?.get("b000")?.unwrap()["body"],
        ""
    );
    Ok(())
}

#[test]
fn one_oversized_row_is_refused_under_custom_limits() -> Result<(), Error> {
    use json_vault::{DbSchema, Model, Type};
    let schema = DbSchema::new(1)
        .add_model(
            Model::closed("items")
                .primary_key("id", Type::Text)
                .required("note", Type::Text),
        )
        .build()?;
    let row = json!({"id":"a","note":"x".repeat(MIB)});
    assert!(matches!(
        Database::memory_with_limits(
            schema,
            vec![("items", row)],
            Limits::default().max_rows(200_000)
        ),
        Err(Error::LimitExceeded)
    ));
    Ok(())
}
