use json_vault::{Database, DbSchema, Document, Error, Limits, Model, Type};
use serde_json::json;

const MIB: usize = 1 << 20;

fn load(model: Model, input: Vec<Document>, policy: Option<Limits>) -> Result<Database, Error> {
    let schema = DbSchema::new(1).add_model(model).build()?;
    let rows = input.into_iter().map(|doc| ("items", doc)).collect();
    match policy {
        Some(limits) => Database::memory_with_limits(schema, rows, limits),
        None => Database::memory(schema, rows),
    }
}

fn items() -> Model {
    Model::closed("items").primary_key("id", Type::Text)
}

#[test]
fn default_row_ceiling_is_inclusive_and_can_be_raised() -> Result<(), Error> {
    let open = |count: usize, policy| {
        let docs = (0..count).map(|i| json!({"id":i.to_string()})).collect();
        load(items(), docs, policy)
    };
    for explicit in [false, true] {
        let policy = || explicit.then(Limits::default);
        drop(open(100_000, policy())?);
        assert!(matches!(open(100_001, policy()), Err(Error::LimitExceeded)));
    }
    let raised = open(100_001, Some(Limits::default().max_rows(100_001)))?;
    assert!(raised.collection("items")?.get("100000")?.is_some());
    Ok(())
}

fn collect_matches(count: usize, policy: Option<Limits>) -> Result<usize, Error> {
    let docs = (0..count)
        .map(|i| json!({"id":i.to_string(),"group":"m","note":""}))
        .collect();
    collect(docs, policy)
}

fn collect_bytes(extra: usize, policy: Option<Limits>) -> Result<usize, Error> {
    let mut docs = Vec::new();
    for i in 0..32 {
        let mut row = json!({"id":i.to_string(),"group":"m","note":""});
        let size = 8 * MIB / 32 + if i == 31 { extra } else { 0 };
        let padding = size - row.to_string().len();
        row["note"] = Document::String("x".repeat(padding));
        assert!(row.to_string().len() == size);
        docs.push(row);
    }
    collect(docs, policy)
}

fn collect(docs: Vec<Document>, policy: Option<Limits>) -> Result<usize, Error> {
    let model = items()
        .required("group", Type::Text)
        .required("note", Type::Text)
        .index("group");
    let db = load(model, docs, policy).unwrap_or_else(|_| panic!("selection failed at load"));
    let items = db.collection("items")?;
    let hits = items.find().where_eq("group", "m").collect()?;
    Ok(hits.len())
}

#[test]
fn match_and_byte_overrides_leave_the_other_default_intact() -> Result<(), Error> {
    for explicit in [false, true] {
        let policy = || explicit.then(Limits::default);
        assert!(collect_matches(10_000, policy())? == 10_000);
        assert!(matches!(
            collect_matches(10_001, policy()),
            Err(Error::LimitExceeded)
        ));
        assert!(collect_bytes(0, policy())? == 32);
        assert!(matches!(
            collect_bytes(1, policy()),
            Err(Error::LimitExceeded)
        ));
    }
    let more_matches = || Some(Limits::default().max_matches(10_001));
    let more_bytes = || Some(Limits::default().max_selection_bytes(8 * MIB + 1));
    assert!(collect_matches(10_001, more_matches())? == 10_001);
    assert!(matches!(
        collect_bytes(1, more_matches()),
        Err(Error::LimitExceeded)
    ));
    assert!(collect_bytes(1, more_bytes())? == 32);
    assert!(matches!(
        collect_matches(10_001, more_bytes()),
        Err(Error::LimitExceeded)
    ));
    Ok(())
}

#[test]
fn raising_rows_preserves_document_and_candidate_checks() {
    let raised = || Some(Limits::default().max_rows(200_000));
    let oversized = json!({"id":"a","note":"x".repeat(MIB)});
    assert!(matches!(
        load(
            items().required("note", Type::Text),
            vec![oversized],
            raised()
        ),
        Err(Error::LimitExceeded)
    ));
    // Each row has 62,500 values, except for one additional integer on the last row.
    let docs = (0..32)
        .map(|i| {
            let mut row = json!({"id":i.to_string()});
            row["samples"] = Document::Array(vec![json!(0); 62_497 + usize::from(i == 31)]);
            row
        })
        .collect();
    let model = items().required("samples", Type::array(Type::Integer));
    assert!(matches!(
        load(model, docs, raised()),
        Err(Error::LimitExceeded)
    ));
}
