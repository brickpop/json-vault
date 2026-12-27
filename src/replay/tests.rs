use super::*;
use crate::{Model, Type, validation::MIB};
use serde_json::json;

fn schema() -> DbSchema {
    DbSchema::new(1)
        .add_model(
            Model::closed("m")
                .primary_key("id", Type::Text)
                .required("note", Type::Text)
                .index("note"),
        )
        .build()
        .unwrap()
}

fn doc(id: &str, note: &str) -> Document {
    json!({"id":id,"note":note})
}
fn put(id: &str, note: &str) -> Edit {
    Edit::put("m", doc(id, note))
}
fn start(n: usize) -> Draft {
    Draft::memory(
        schema(),
        7,
        (0..n).map(|i| ("m", doc(&i.to_string(), "x"))).collect(),
        Limits::default(),
    )
    .unwrap()
}
fn rebuild(image: &Image) -> Result<Draft, Error> {
    Draft::replay(schema(), 7, Limits::default(), image)
}
fn apply(d: &Draft, edits: Vec<Edit>) -> Result<Outcome, Error> {
    d.apply(d.view().revision(), edits)
}
fn assert_same(d: &Draft, v: &View, image: &Image) {
    let now = d.view();
    assert!(now.revision() == v.revision() && now.dirty_keys() == v.dirty_keys());
    let a = now.collection("m").unwrap();
    let b = v.collection("m").unwrap();
    for key in ["0", "1", "2"] {
        assert!(a.get(key).unwrap() == b.get(key).unwrap());
    }
    for note in ["x", "y"] {
        assert!(
            a.find().where_eq("note", note).collect().unwrap()
                == b.find().where_eq("note", note).collect().unwrap()
        );
    }
    assert!(d.freeze() == *image);
}

#[test]
fn old_prefixes_and_policy_retry() -> Result<(), Error> {
    let d = start(4);
    let original = d.view().revision();
    let zero = d.freeze();
    apply(&d, vec![Edit::delete("m", "3")])?;
    let one = d.freeze();
    apply(&d, vec![put("0", "y")])?;
    let two = d.freeze();
    assert_eq!([zero.len(), one.len(), two.len()], [0, 1, 2]);
    let first = rebuild(&zero)?;
    assert!(matches!(first.apply(original, vec![]), Err(Error::Stale)));
    assert!(first.view().collection("m")?.get("3")?.is_some());
    let next = rebuild(&one)?;
    assert!(next.view().collection("m")?.get("3")?.is_none());
    assert!(next.view().collection("m")?.get("0")? == Some(doc("0", "x")));
    assert!(matches!(
        Draft::replay(schema(), 7, Limits::default().max_rows(3), &two),
        Err(Error::LimitExceeded)
    ));
    assert!(rebuild(&two)?.freeze() == two);
    assert!(
        rebuild(&two)?.delta()
            == vec![
                Delta::Put("m".into(), doc("0", "y")),
                Delta::Delete("m".into(), "3".into())
            ]
    );
    Ok(())
}

#[test]
fn binding_precedes_loading() -> Result<(), Error> {
    let binding = |primary: &str, other: &str| {
        DbSchema::new(1)
            .add_model(
                Model::closed("m")
                    .primary_key(primary, Type::Text)
                    .required(other, Type::Text),
            )
            .build()
    };
    let d = Draft::memory(
        binding("id", "alias")?,
        7,
        vec![("m", json!({"id":"a","alias":"x"}))],
        Limits::default(),
    )?;
    apply(&d, vec![Edit::put("m", json!({"id":"a","alias":"y"}))])?;
    let image = d.freeze();
    for (schema, token) in [(binding("alias", "id")?, 7), (binding("id", "alias")?, 8)] {
        for limits in [Limits::default(), Limits::default().max_rows(0)] {
            assert!(matches!(
                Draft::replay(schema.clone(), token, limits, &image),
                Err(Error::Schema)
            ));
        }
    }
    Ok(())
}

#[test]
fn rejected_publication_retries_once() -> Result<(), Error> {
    for filtered in [false, true] {
        let d = start(2);
        let v = d.view();
        let image = d.freeze();
        let mut calls = 0;
        let mut write = || {
            if filtered {
                d.update_many(v.revision(), "m", "note", "x", |row| {
                    calls += 1;
                    row["note"] = json!("y");
                    Ok(())
                })
            } else {
                d.apply(v.revision(), vec![put("1", "y"), put("0", "y")])
            }
        };
        d.refuse.store(true, Ordering::Relaxed);
        assert!(matches!(write(), Err(Error::LimitExceeded)));
        assert_same(&d, &v, &image);
        let result = write()?;
        assert!(result.revision != v.revision() && result.changed == 2);
        let frozen = d.freeze();
        assert_eq!(frozen.len(), 1);
        assert!(rebuild(&frozen)?.delta() == d.delta());
        assert_eq!(calls, if filtered { 4 } else { 0 });
    }
    Ok(())
}

#[test]
fn reentry_and_failure_leave_the_old_publication() -> Result<(), Error> {
    for unwind in [false, true] {
        if unwind && cfg!(target_arch = "wasm32") {
            continue;
        }
        let d = start(2);
        let v = d.view();
        let image = d.freeze();
        let mut calls = 0;
        let mut write = || {
            d.update_many(v.revision(), "m", "note", "x", |row| {
                calls += 1;
                if calls == 2 {
                    assert_same(&d, &v, &image);
                    assert!(matches!(d.apply(v.revision(), vec![]), Err(Error::Busy)));
                    assert!(matches!(
                        d.update_many(v.revision(), "m", "note", "x", |_| Ok(())),
                        Err(Error::Busy)
                    ));
                    if unwind {
                        panic!("controlled unwind")
                    }
                    return Err(Error::Callback("stop"));
                }
                row["note"] = json!("y");
                Ok(())
            })
        };
        if unwind {
            #[cfg(not(target_arch = "wasm32"))]
            {
                let payload = std::panic::catch_unwind(std::panic::AssertUnwindSafe(&mut write))
                    .expect_err("expected callback to unwind");
                assert_eq!(payload.downcast_ref::<&str>(), Some(&"controlled unwind"));
            }
        } else {
            assert!(matches!(write(), Err(Error::Callback("stop"))));
        }
        assert_same(&d, &v, &image);
        assert_eq!(write()?.changed, 2);
        assert_eq!(d.freeze().len(), 1);
        assert!(rebuild(&d.freeze())?.delta() == d.delta());
        assert_eq!(calls, 4);
    }
    Ok(())
}

fn last(image: &mut Image) -> &mut Batch {
    Arc::make_mut(Arc::make_mut(&mut image.batches).last_mut().unwrap())
}

#[test]
fn reject_invalid_prefixes_and_metadata() -> Result<(), Error> {
    let d = start(2);
    apply(&d, vec![put("1", "y"), put("0", "y")])?;
    apply(&d, vec![put("0", "x")])?;
    let image = d.freeze();
    for damage in 0..9 {
        let mut bad = image.clone();
        let batch = last(&mut bad);
        match damage {
            0 => batch.sequence += 1,
            1 => Arc::make_mut(&mut batch.ops).clear(),
            2 => Arc::make_mut(&mut batch.ops)[0] = Delta::Delete("m".into(), "9".into()),
            3 => Arc::make_mut(&mut batch.ops)[0] = Delta::Put("m".into(), doc("0", "y")),
            4 => {
                let ops = Arc::make_mut(&mut batch.ops);
                ops.push(ops[0].clone())
            }
            5 => Arc::make_mut(&mut Arc::make_mut(&mut Arc::make_mut(&mut bad.batches)[0]).ops)
                .reverse(),
            6 => bad.count += 1,
            7 => bad.total += 1,
            _ => Arc::make_mut(&mut batch.ops)[0] = Delta::Put("m".into(), json!({"note":"x"})),
        }
        let retained = bad.clone();
        assert!(rebuild(&bad).is_err());
        assert!(bad == retained);
    }
    assert!(rebuild(&image)?.freeze() == image);
    Ok(())
}

#[test]
fn multibyte_mixed_batch_and_dangling_tail() -> Result<(), Error> {
    let binding = || {
        DbSchema::new(1)
            .add_model(
                Model::closed("é")
                    .primary_key("key", Type::Text)
                    .required_reference("ref", "é"),
            )
            .build()
    };
    let d = Draft::memory(
        binding()?,
        9,
        vec![("é", json!({"key":"旧","ref":"旧"}))],
        Limits::default(),
    )?;
    let new = json!({"key":"新","ref":"新"});
    apply(
        &d,
        vec![Edit::delete("é", "旧"), Edit::put("é", new.clone())],
    )?;
    assert_eq!(
        d.freeze().bytes(),
        16 + 2 * (9 + 2) + 3 + new.to_string().len()
    );
    apply(&d, vec![Edit::put("é", json!({"key":"另","ref":"新"}))])?;
    let mut image = d.freeze();
    let Delta::Put(_, doc) = &mut Arc::make_mut(&mut last(&mut image).ops)[0] else {
        unreachable!()
    };
    doc["ref"] = json!("旧");
    let retained = image.clone();
    assert!(matches!(
        Draft::replay(binding()?, 9, Limits::default(), &image),
        Err(Error::Reference)
    ));
    assert!(image == retained);
    Ok(())
}

#[test]
fn exact_batch_count() -> Result<(), Error> {
    let d = start(1);
    for i in 0..1024 {
        apply(&d, vec![put("0", if i % 2 == 0 { "y" } else { "x" })])?;
    }
    let v = d.view();
    let image = d.freeze();
    assert_eq!(image.len(), 1024);
    assert!(rebuild(&image)?.freeze() == image);
    assert_eq!(apply(&d, vec![put("0", "x")])?.changed, 0);
    assert!(matches!(
        apply(&d, vec![put("0", "y")]),
        Err(Error::LimitExceeded)
    ));
    assert_same(&d, &v, &image);
    let mut bad = image.clone();
    let first = bad.batches[0].clone();
    Arc::make_mut(&mut bad.batches).push(first);
    last(&mut bad).sequence = 1025;
    bad.count += 1;
    bad.total += 26 + doc("0", "y").to_string().len();
    assert!(matches!(rebuild(&bad), Err(Error::LimitExceeded)));
    Ok(())
}

#[test]
fn exact_byte_ceiling() -> Result<(), Error> {
    let d = start(1);
    let size = MIB - 26 - doc("0", "").to_string().len();
    let x = "x".repeat(size);
    let y = "y".repeat(size);
    let over = "x".repeat(size + 1);
    for i in 0..127 {
        apply(&d, vec![put("0", if i % 2 == 0 { &y } else { &x })])?;
    }
    let v = d.view();
    let saved = d.freeze();
    let check_overflow = || -> Result<(), Error> {
        assert_same(&d, &v, &saved);
        let rows = d.view().collection("m")?;
        assert!(rows.find().where_eq("note", &y).collect()? == [doc("0", &y)]);
        assert!(rows.find().where_eq("note", &over).collect()?.is_empty());
        Ok(())
    };
    assert!(matches!(
        apply(&d, vec![put("0", &over)]),
        Err(Error::LimitExceeded)
    ));
    check_overflow()?;
    let mut calls = 0;
    let mut filtered = |value: &str| {
        d.update_many(v.revision(), "m", "note", &y, |row| {
            calls += 1;
            row["note"] = json!(value);
            Ok(())
        })
    };
    assert!(matches!(filtered(&over), Err(Error::LimitExceeded)));
    check_overflow()?;
    assert_eq!(filtered(&x)?.changed, 1);
    assert_eq!(calls, 2);
    let mut full = d.freeze();
    assert_eq!(full.bytes(), 128 * MIB);
    assert!(rebuild(&full)?.freeze() == full);
    let at_limit = d.view();
    assert_eq!(apply(&d, vec![put("0", &x)])?.changed, 0);
    assert_eq!(
        d.update_many(at_limit.revision(), "m", "note", &x, |_| Ok(()))?
            .changed,
        0
    );
    assert_same(&d, &at_limit, &full);
    Arc::make_mut(&mut last(&mut full).ops)[0] = Delta::Put("m".into(), doc("0", &over));
    full.total += 1;
    assert!(matches!(rebuild(&full), Err(Error::LimitExceeded)));
    Ok(())
}

#[test]
fn binding_compares_declarations_independent_of_order() -> Result<(), Error> {
    fn declarations(
        reverse: bool,
        version: u32,
        target: &str,
        index: &str,
        item: Type,
    ) -> Result<DbSchema, Error> {
        let parent = Model::closed("p").primary_key("id", Type::Text);
        let child = Model::closed("c")
            .primary_key("id", Type::Text)
            .required_reference("parent", target)
            .required(
                "nested",
                Type::array(Type::closed_object().required("item", item)),
            )
            .index(index);
        let models = if reverse {
            [child, parent]
        } else {
            [parent, child]
        };
        models
            .into_iter()
            .fold(DbSchema::new(version), crate::Builder::add_model)
            .build()
    }
    let schema = declarations(false, 1, "p", "id", Type::Text)?;
    let image = Draft::memory(schema, 7, vec![], Limits::default())?.freeze();
    Draft::replay(
        declarations(true, 1, "p", "id", Type::Text)?,
        7,
        Limits::default(),
        &image,
    )?;
    for other in [
        declarations(false, 2, "p", "id", Type::Text)?,
        declarations(false, 1, "c", "id", Type::Text)?,
        declarations(false, 1, "p", "parent", Type::Text)?,
        declarations(false, 1, "p", "id", Type::Integer)?,
    ] {
        assert!(matches!(
            Draft::replay(other, 7, Limits::default(), &image),
            Err(Error::Schema)
        ));
    }
    Ok(())
}

#[test]
fn invalid_intermediate_link_cannot_be_repaired_by_later_batch() -> Result<(), Error> {
    let binding = || {
        DbSchema::new(1)
            .add_model(
                Model::closed("m")
                    .primary_key("id", Type::Text)
                    .required_reference("ref", "m"),
            )
            .build()
    };
    let d = Draft::memory(binding()?, 7, vec![], Limits::default())?;
    for id in ["a", "b"] {
        apply(&d, vec![Edit::put("m", json!({"id":id,"ref":id}))])?;
    }
    let mut image = d.freeze();
    let first = Arc::make_mut(&mut Arc::make_mut(&mut image.batches)[0]);
    let Delta::Put(_, doc) = &mut Arc::make_mut(&mut first.ops)[0] else {
        unreachable!()
    };
    doc["ref"] = json!("b");
    assert!(matches!(
        Draft::replay(binding()?, 7, Limits::default(), &image),
        Err(Error::Reference)
    ));
    Ok(())
}

// Moving a callback into preparation would run its captures' destructors
// while the writer is still held and before the new rows are visible.
#[test]
fn callback_capture_drops_after_publication() -> Result<(), Error> {
    struct Check<'a>(&'a Database);
    impl Drop for Check<'_> {
        fn drop(&mut self) {
            let view = self.0.view();
            assert!(view.collection("m").unwrap().get("0").unwrap() == Some(doc("0", "y")));
            assert!(self.0.apply(view.revision(), vec![]).is_ok());
        }
    }
    let db = Database::memory(schema(), vec![("m", doc("0", "x"))])?;
    let check = Check(&db);
    db.collection("m")?
        .find()
        .where_eq("note", "x")
        .update_many(move |row| {
            let _keep = &check;
            row["note"] = json!("y");
            Ok(())
        })?;
    Ok(())
}
