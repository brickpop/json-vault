use chrono::NaiveDate;
use json_vault::{Database, DbSchema, Edit, Error, Model, Type};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::str::FromStr;

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
struct Invoice {
    id: String,
    issued: NaiveDate,
    #[serde(with = "rust_decimal::serde::str")]
    amount: Decimal,
    paid: bool,
}

fn schema() -> DbSchema {
    DbSchema::new(1)
        .add_model(
            Model::closed("invoices")
                .primary_key("id", Type::Text)
                .required("issued", Type::Date)
                .required("amount", Type::Decimal)
                .required("paid", Type::Boolean)
                .index("amount"),
        )
        .build()
        .unwrap()
}

fn invoice(id: &str, amount: &str) -> Invoice {
    Invoice {
        id: id.into(),
        issued: NaiveDate::from_ymd_opt(2024, 2, 29).unwrap(),
        amount: Decimal::from_str(amount).unwrap(),
        paid: false,
    }
}

#[test]
fn structs_round_trip_through_edits_reads_and_queries() -> Result<(), Error> {
    let db = Database::memory(schema(), vec![])?;
    let first = invoice("a", "12.50");
    let second = invoice("b", "12.5");
    db.apply(
        db.view().revision(),
        vec![
            Edit::put_as("invoices", &first)?,
            Edit::put_as("invoices", &second)?,
        ],
    )?;

    let pinned = db.view();
    assert_eq!(
        pinned.collection("invoices")?.get_as::<Invoice>("a")?,
        Some(first)
    );
    assert_eq!(
        db.view().collection("invoices")?.get_as::<Invoice>("b")?,
        Some(second)
    );
    assert!(
        db.view()
            .collection("invoices")?
            .get_as::<Invoice>("missing")?
            .is_none()
    );
    let exact: Vec<Invoice> = pinned
        .collection("invoices")?
        .find()
        .where_eq("amount", "12.50")
        .collect_as()?;
    assert_eq!(exact, vec![invoice("a", "12.50")]);
    Ok(())
}

#[derive(Serialize)]
struct MissingDate<'a> {
    id: &'a str,
    amount: &'a str,
    paid: bool,
}

#[test]
fn schema_validation_still_rejects_an_incomplete_struct() -> Result<(), Error> {
    let db = Database::memory(schema(), vec![])?;
    let revision = db.view().revision();
    let incomplete = MissingDate {
        id: "a",
        amount: "12.50",
        paid: false,
    };
    assert!(matches!(
        db.apply(
            revision.clone(),
            vec![Edit::put_as("invoices", &incomplete)?]
        ),
        Err(Error::Document)
    ));
    assert_eq!(db.view().revision(), revision);
    assert!(
        db.view()
            .collection("invoices")?
            .get_as::<Invoice>("a")?
            .is_none()
    );
    Ok(())
}

#[derive(Deserialize)]
struct OnlyA {
    id: OnlyAId,
}

#[derive(Deserialize)]
enum OnlyAId {
    #[serde(rename = "a")]
    A,
}

#[test]
fn incompatible_typed_reads_return_document() -> Result<(), Error> {
    let db = Database::memory(schema(), vec![])?;
    db.apply(
        db.view().revision(),
        vec![
            Edit::put_as("invoices", &invoice("a", "12.50"))?,
            Edit::put_as("invoices", &invoice("b", "12.50"))?,
        ],
    )?;
    let invoices = db.view().collection("invoices")?;
    assert!(matches!(
        invoices.get_as::<OnlyA>("a")?.unwrap().id,
        OnlyAId::A
    ));
    assert!(matches!(
        invoices.get_as::<OnlyA>("b"),
        Err(Error::Document)
    ));
    assert!(matches!(
        invoices
            .find()
            .where_eq("amount", "12.50")
            .collect_as::<OnlyA>(),
        Err(Error::Document)
    ));
    Ok(())
}
