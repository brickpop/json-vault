use super::*;
use serde_json::json;

fn links() -> Database {
    let model = Model::closed("nodes")
        .primary_key("id", Type::Text)
        .required_reference("left", "nodes")
        .required_reference("right", "nodes");
    Database::memory(
        DbSchema::new(1).add_model(model).build().unwrap(),
        vec![
            ("nodes", json!({"id":"a","left":"a","right":"a"})),
            ("nodes", json!({"id":"b","left":"a","right":"a"})),
        ],
    )
    .unwrap()
}

#[test]
fn two_incoming_links_and_self_links() {
    let db = links();
    let v = db.view().revision();
    let remove = || Edit::delete("nodes", "a");
    let change =
        |right: &str| Edit::replace("nodes", "b", json!({"id":"b","left":"b","right":right}));
    assert!(matches!(
        db.apply(v.clone(), vec![remove(), change("a")]),
        Err(Error::Reference)
    ));
    assert_eq!(v, db.view().revision());
    assert_eq!(db.apply(v, vec![remove(), change("b")]).unwrap().changed, 2);
    assert_eq!(
        db.apply(db.view().revision(), vec![Edit::delete("nodes", "b")])
            .unwrap()
            .changed,
        1
    );
}

fn deep() -> Edit {
    let doc = (0..20000).fold(Document::Null, |v, _| Document::Array(vec![v]));
    Edit::replace("nodes", "a", doc)
}

#[test]
fn contention_and_stale_precede_input() {
    let db = links();
    let foreign = links().view().revision();
    let lock = db.0.writer.lock().unwrap();
    assert!(matches!(
        db.apply(foreign.clone(), vec![deep()]),
        Err(Error::Busy)
    ));
    assert!(matches!(
        db.apply(db.view().revision(), vec![]),
        Err(Error::Busy)
    ));
    drop(lock);
    assert!(matches!(db.apply(foreign, vec![deep()]), Err(Error::Stale)));
    assert!(matches!(
        db.apply(db.view().revision(), vec![Edit::delete("bad", "a"), deep()]),
        Err(Error::Collection)
    ));
    assert!(matches!(
        db.apply(db.view().revision(), vec![deep()]),
        Err(Error::Document)
    ));
}

#[test]
fn count_limit_includes_missing_deletes() {
    let db = links();
    let v = db.view().revision();
    let missing = || {
        (0..100_000)
            .map(|i| Edit::delete("nodes", &i.to_string()))
            .collect::<Vec<_>>()
    };
    assert_eq!(db.apply(v.clone(), missing()).unwrap().changed, 0);
    let mut over = missing();
    over.push(deep());
    assert!(matches!(
        db.apply(v.clone(), over),
        Err(Error::LimitExceeded)
    ));
    assert_eq!(db.view().revision(), v);
}

#[test]
fn one_row_work_with_and_without_a_held_view() {
    let doc = |i: usize, group: &str, title: &str| json!({"id":i.to_string(),"group":group,"title":title});
    for hold in [false, true] {
        let model = Model::closed("items")
            .primary_key("id", Type::Text)
            .required("title", Type::Text)
            .required("group", Type::Text)
            .index("group")
            .index("id");
        let db = Database::memory(
            DbSchema::new(1).add_model(model).build().unwrap(),
            (0..10_000).map(|i| ("items", doc(i, "A", "x"))).collect(),
        )
        .unwrap();
        let held = hold.then(|| db.view());
        let change = |group: &str, title: &str| {
            edit::WORK.take();
            let result = db
                .apply(
                    db.view().revision(),
                    vec![Edit::put("items", doc(0, group, title))],
                )
                .unwrap();
            let w = edit::WORK.take();
            assert_eq!(w.copies, 0);
            assert_eq!(w.validations, result.changed);
            assert_eq!(w.tables, result.changed);
            assert_eq!(w.row_keys, result.changed * 10_000);
            assert_eq!(w.index_handles, result.changed * 2);
            w
        };
        let same = change("A", "x");
        assert_eq!(same.validations, 0);
        let title = change("A", "y");
        assert_eq!(
            (
                title.index_fields,
                title.bucket_keys,
                title.member_ids,
                title.dirty
            ),
            (0, 0, 0, 0)
        );
        let resize = change("A", "yy");
        assert_eq!(
            (
                resize.index_fields,
                resize.bucket_keys,
                resize.member_ids,
                resize.dirty
            ),
            (2, 10_001, 0, 1)
        );
        let moved = change("B", "yy");
        assert_eq!(
            (
                moved.index_fields,
                moved.bucket_keys,
                moved.member_ids,
                moved.dirty
            ),
            (1, 1, 10_000, 1)
        );
        if let Some(view) = held {
            assert!(view.collection("items").unwrap().get("0").unwrap() == Some(doc(0, "A", "x")));
        }
        assert!(Arc::ptr_eq(
            &db.0.base.tables["items"].rows["1"],
            &db.0.snapshot().tables["items"].rows["1"]
        ));
    }
}

#[test]
fn final_value_limit_counts_untouched_rows() {
    let model = Model::closed("items")
        .primary_key("id", Type::Text)
        .required("v", Type::array(Type::Integer));
    let row = |i: usize, n: usize| json!({"id":i.to_string(),"v":vec![0;n]});
    let db = Database::memory(
        DbSchema::new(1).add_model(model).build().unwrap(),
        (0..32).map(|i| ("items", row(i, 62497))).collect(),
    )
    .unwrap();
    let v = db.view().revision();
    let edit = |i, n| Edit::put("items", row(i, n));
    assert!(matches!(
        db.apply(v.clone(), vec![edit(0, 62498)]),
        Err(Error::LimitExceeded)
    ));
    assert_eq!(db.view().revision(), v);
    assert_eq!(
        db.apply(v, vec![edit(0, 62498), edit(1, 62496)])
            .unwrap()
            .changed,
        2
    );
}

#[test]
fn unchanged_puts_and_missing_deletes_pay_the_input_budget() {
    let model = Model::closed("x")
        .primary_key("isbn", Type::Text)
        .required("v", Type::Text);
    let db = Database::memory(DbSchema::new(1).add_model(model).build().unwrap(), vec![]).unwrap();
    // One MiB per operation including collection and target. Leave two
    // bytes in the last operation for a missing one-byte ID in x.
    let batch = || {
        (0..64)
            .map(|i| {
                let id = format!("{i:02}");
                let mut row = json!({"isbn":id,"v":""});
                let len = validation::MIB
                    - 1
                    - id.len()
                    - row.to_string().len()
                    - if i == 63 { 2 } else { 0 };
                row["v"] = Document::String("x".repeat(len));
                Edit::put("x", row)
            })
            .collect::<Vec<_>>()
    };
    let mut exact = batch();
    exact.push(Edit::delete("x", "a"));
    let saved = db.apply(db.view().revision(), exact).unwrap();
    assert_eq!(saved.changed, 64);
    let mut over = batch();
    over.push(Edit::delete("x", "ab"));
    assert!(matches!(
        db.apply(saved.revision.clone(), over),
        Err(Error::LimitExceeded)
    ));
    assert_eq!(db.view().revision(), saved.revision);
}

#[test]
fn duplicate_across_insert_and_replace_before_publication() {
    let db = links();
    let row = json!({"id":"c","left":"a","right":"b"});
    let edits = vec![
        Edit::put("nodes", row.clone()),
        Edit::replace("nodes", "c", row),
    ];
    assert!(matches!(
        db.apply(db.view().revision(), edits),
        Err(Error::Duplicate)
    ));
}

#[test]
fn moving_one_link_copies_the_destination_count_map() {
    let targets = Model::closed("targets").primary_key("id", Type::Text);
    let links = Model::closed("links")
        .primary_key("id", Type::Text)
        .required_reference("target", "targets");
    let schema = DbSchema::new(1)
        .add_model(targets)
        .add_model(links)
        .build()
        .unwrap();
    let mut rows = Vec::new();
    for i in 0..1_000 {
        let id = i.to_string();
        rows.push(("targets", json!({"id":id})));
        rows.push(("links", json!({"id":id,"target":id})));
    }
    // Count distinct referenced IDs separately from the number of links.
    rows.push(("links", json!({"id":"extra","target":"1"})));
    let db = Database::memory(schema, rows).unwrap();
    let version = db.view().revision();
    let moved = Edit::replace("links", "0", json!({"id":"0","target":"1"}));
    edit::WORK.take();
    let result = db.apply(version, vec![moved]).unwrap();
    let work = edit::WORK.take();
    assert_eq!((work.links, work.incoming_keys), (1, 1_000));
    assert_eq!((work.validations, work.copies), (1, 0));
    assert_eq!(result.changed, 1);
    assert!(matches!(
        db.apply(result.revision.clone(), vec![Edit::delete("targets", "1")]),
        Err(Error::Reference)
    ));
    assert_eq!(
        db.apply(result.revision, vec![Edit::delete("targets", "0")])
            .unwrap()
            .changed,
        1
    );
}

fn nodes_with_limits(count: usize, max_rows: usize) -> Database {
    let schema = DbSchema::new(1)
        .add_model(Model::closed("nodes").primary_key("id", Type::Text))
        .build()
        .unwrap();
    let rows = (0..count)
        .map(|i| ("nodes", json!({"id":i.to_string()})))
        .collect();
    Database::memory_with_limits(schema, rows, Limits::default().max_rows(max_rows)).unwrap()
}

#[test]
fn raised_row_limit_keeps_the_operation_cap() {
    let db = nodes_with_limits(100_001, 200_000);
    let revision = db.view().revision();
    // At most 18 bytes per operation including the collection name.
    let missing = |n| {
        (0..n)
            .map(|i| Edit::delete("nodes", &format!("missing{i}")))
            .collect()
    };
    assert_eq!(
        db.apply(revision.clone(), missing(100_000))
            .unwrap()
            .changed,
        0
    );
    assert_eq!(db.view().revision(), revision);
    assert!(matches!(
        db.apply(revision.clone(), missing(100_001)),
        Err(Error::LimitExceeded)
    ));
    assert_eq!(db.view().revision(), revision);
    assert!(db.view().dirty_keys().is_empty());
}

#[test]
fn single_row_limit_allows_a_swap_in_either_order() {
    for reverse in [false, true] {
        let db = nodes_with_limits(1, 1);
        let mut edits = vec![
            Edit::delete("nodes", "0"),
            Edit::put("nodes", json!({"id":"1"})),
        ];
        if reverse {
            edits.reverse();
        }
        assert_eq!(db.apply(db.view().revision(), edits).unwrap().changed, 2);
        let nodes = db.collection("nodes").unwrap();
        assert!(nodes.get("0").unwrap().is_none());
        assert!(nodes.get("1").unwrap().is_some());
    }
}
