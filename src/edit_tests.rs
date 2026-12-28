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
    let change = |right: &str| Edit::put("nodes", json!({"id":"b","left":"b","right":right}));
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

fn invalid() -> Edit {
    Edit::put("nodes", Document::Null)
}

#[test]
fn contention_and_stale_precede_input() {
    let db = links();
    let foreign = links().view().revision();
    let lock = db.0.writer.lock().unwrap();
    assert!(matches!(
        db.apply(foreign.clone(), vec![invalid()]),
        Err(Error::Busy)
    ));
    assert!(matches!(
        db.apply(db.view().revision(), vec![]),
        Err(Error::Busy)
    ));
    drop(lock);
    assert!(matches!(
        db.apply(foreign, vec![invalid()]),
        Err(Error::Stale)
    ));
    assert!(matches!(
        db.apply(
            db.view().revision(),
            vec![Edit::delete("bad", "a"), invalid()]
        ),
        Err(Error::Collection)
    ));
    assert!(matches!(
        db.apply(db.view().revision(), vec![invalid()]),
        Err(Error::Document)
    ));
}

#[test]
fn unchanged_puts_and_missing_deletes_do_not_change_revision() {
    let model = Model::closed("x")
        .primary_key("isbn", Type::Text)
        .required("v", Type::Text);
    let db = Database::memory(DbSchema::new(1).add_model(model).build().unwrap(), vec![]).unwrap();
    let row = json!({"isbn":"a","v":"value"});
    db.apply(db.view().revision(), vec![Edit::put("x", row.clone())])
        .unwrap();
    let saved = db.view().revision();
    let unchanged = db
        .apply(
            saved.clone(),
            vec![Edit::put("x", row), Edit::delete("x", "missing")],
        )
        .unwrap();
    assert_eq!(unchanged.changed, 0);
    assert_eq!(unchanged.revision, saved);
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
    let moved = Edit::put("links", json!({"id":"0","target":"1"}));
    let result = db.apply(version, vec![moved]).unwrap();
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
        let nodes = db.view().collection("nodes").unwrap();
        assert!(nodes.get("0").unwrap().is_none());
        assert!(nodes.get("1").unwrap().is_some());
    }
}
