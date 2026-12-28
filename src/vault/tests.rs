use super::*;
use crate::DbSchema;
use crate::{Model, Type};
use serde_json::json;

pub(super) fn schema() -> DbSchema {
    DbSchema::new(1)
        .add_model(
            Model::closed("items")
                .primary_key("id", Type::Text)
                .required("v", Type::Text)
                .index("v"),
        )
        .build()
        .unwrap()
}
pub(super) fn put(id: &str, v: &str) -> Edit {
    Edit::put("items", json!({"id":id,"v":v}))
}

#[test]
fn pin_and_live_union() {
    let db = Database::memory(schema(), vec![("items", json!({"id":"a","v":"A"}))]).unwrap();
    db.apply(db.view().revision(), vec![put("a", "B"), put("b", "saved")])
        .unwrap();
    let pin = db.0.snapshot();
    let live = db
        .apply(db.view().revision(), vec![put("a", "A"), put("c", "live")])
        .unwrap();
    db.accept(pin);
    assert_eq!(db.view().revision(), live.revision);
    assert_eq!(
        changes(&db.0.snapshot()),
        vec![
            Change::Put {
                collection: "items".into(),
                document: json!({"id":"a","v":"A"})
            },
            Change::Put {
                collection: "items".into(),
                document: json!({"id":"c","v":"live"})
            },
        ]
    );
    db.apply(
        live.revision,
        vec![
            put("a", "B"),
            Edit::delete("items", "c"),
            Edit::delete("items", "b"),
        ],
    )
    .unwrap();
    assert_eq!(
        changes(&db.0.snapshot()),
        vec![Change::Delete {
            collection: "items".into(),
            id: "b".into()
        }]
    );
}

#[test]
fn options_require_explicit_access() {
    assert_eq!(
        format!("{:?}", Options::password("private".into()).access),
        "Password(..)"
    );
    assert!(matches!(Options::plain().access, Access::Plain));
    assert_eq!(ObjectFormat::default(), ObjectFormat::Sha256);
}

#[test]
fn edit_publishes_against_the_new_base() {
    let db = Database::memory(schema(), vec![]).unwrap();
    db.apply(db.view().revision(), vec![put("a", "A"), put("b", "B")])
        .unwrap();
    db.collection("items")
        .unwrap()
        .find()
        .where_eq("v", "A")
        .update_many(|row| {
            db.accept(db.0.snapshot());
            row["v"] = json!("edited");
            Ok(())
        })
        .unwrap();
    assert_eq!(
        changes(&db.0.snapshot()),
        vec![Change::Put {
            collection: "items".into(),
            document: json!({"id":"a","v":"edited"})
        }]
    );
}
