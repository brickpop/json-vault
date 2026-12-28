mod selection;

use json_vault::{Database, Document, Error, View};
use selection::{item, selection_db};

fn unchanged(db: &Database, before: &View, expected: &Document) -> Result<(), Error> {
    let id = expected["id"].as_str().unwrap();
    for view in [before, &db.view()] {
        assert!(view.revision() == before.revision());
        let items = view.collection("items")?;
        assert!(items.get(id)?.as_ref() == Some(expected));
        let hits = items.find().where_eq("code", id).collect()?;
        assert!(hits.as_slice() == std::slice::from_ref(expected));
    }
    Ok(())
}

#[test]
fn one_transformed_document_has_its_own_byte_limit() -> Result<(), Error> {
    let original = item(1, "m");
    let padding = (1 << 20) - original.to_string().len();
    let db = selection_db(vec![original.clone()])?;
    let before = db.view();
    let items = db.view().collection("items")?;
    let resize = |bytes| {
        db.update_many(items.find().where_eq("group", "m"), |row| {
            row["note"] = Document::String("x".repeat(bytes));
            Ok(())
        })
    };
    assert!(matches!(resize(padding + 1), Err(Error::LimitExceeded)));
    unchanged(&db, &before, &original)?;
    let accepted = resize(padding)?;
    assert!(accepted.changed == 1 && accepted.revision != before.revision());
    let saved = db
        .view()
        .collection("items")?
        .get("00001")?
        .ok_or(Error::Missing)?;
    assert!(saved.to_string().len() == 1 << 20);
    assert!(
        db.view()
            .collection("items")?
            .find()
            .where_eq("group", "m")
            .collect()?
            == [saved]
    );
    Ok(())
}
