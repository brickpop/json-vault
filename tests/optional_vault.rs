#![cfg(not(target_arch = "wasm32"))]

use lsondb::{DbSchema, Edit, Error, Model, ObjectFormat, Options, Type, Vault, VaultError};
use serde::{Deserialize, Serialize};
use serde_json::json;

fn first() -> DbSchema {
    DbSchema::new(1)
        .add_model(
            Model::closed("items")
                .primary_key("id", Type::Text)
                .required("price", Type::Decimal),
        )
        .build()
        .unwrap()
}
fn second(first: &DbSchema) -> DbSchema {
    DbSchema::from(first)
        .version(2)
        .change_model("items", |m| {
            m.make_optional("price").optional("category", Type::Text)
        })
        .build()
        .unwrap()
}
fn options(encrypted: bool) -> Options {
    if encrypted {
        Options::password("test".into())
    } else {
        Options::plain()
    }
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
struct Item {
    id: String,
    price: Option<String>,
    category: Option<String>,
}

#[test]
fn optional_values_save_and_reopen_in_both_profiles() {
    for encrypted in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault");
        let v1 = first();
        let v2 = second(&v1);
        let vault =
            Vault::create(&path, v1.clone(), options(encrypted), ObjectFormat::Sha256).unwrap();
        vault
            .db()
            .apply(
                vault.db().view().revision(),
                vec![Edit::put("items", json!({"id":"a","price":"0"}))],
            )
            .unwrap();
        vault.save().unwrap();
        drop(vault);
        let vault = Vault::open(&path, v2.clone(), options(encrypted)).unwrap();
        assert_eq!(
            vault
                .db()
                .view()
                .collection("items")
                .unwrap()
                .get("a")
                .unwrap()
                .unwrap(),
            json!({"id":"a","price":"0","category":null})
        );
        vault.save().unwrap();
        drop(vault);
        assert!(matches!(
            Vault::open(&path, v1, options(encrypted)),
            Err(VaultError::NewerVault)
        ));
        let vault = Vault::open(&path, v2.clone(), options(encrypted)).unwrap();
        let items = vault.db().view().collection("items").unwrap();
        assert_eq!(
            items.get_as::<Item>("a").unwrap(),
            Some(Item {
                id: "a".into(),
                price: Some("0".into()),
                category: None
            })
        );
        let clear = Item {
            id: "a".into(),
            price: None,
            category: None,
        };
        vault
            .db()
            .apply(
                vault.db().view().revision(),
                vec![Edit::put_as("items", &clear).unwrap()],
            )
            .unwrap();
        vault.save().unwrap();
        drop(vault);
        let vault = Vault::open(&path, v2.clone(), options(encrypted)).unwrap();
        assert_eq!(
            vault
                .db()
                .view()
                .collection("items")
                .unwrap()
                .get_as::<Item>("a")
                .unwrap(),
            Some(clear)
        );
        vault
            .db()
            .apply(
                vault.db().view().revision(),
                vec![Edit::update("items", "a", json!({"price":"0"}))],
            )
            .unwrap();
        vault.save().unwrap();
        drop(vault);
        let vault = Vault::open(&path, v2, options(encrypted)).unwrap();
        assert_eq!(
            vault
                .db()
                .view()
                .collection("items")
                .unwrap()
                .get_as::<Item>("a")
                .unwrap()
                .unwrap()
                .price
                .as_deref(),
            Some("0")
        );
    }
}

#[test]
fn failed_required_upgrade_keeps_the_saved_head() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault");
    let first = DbSchema::new(1)
        .add_model(
            Model::closed("items")
                .primary_key("id", Type::Text)
                .optional("price", Type::Decimal),
        )
        .build()
        .unwrap();
    let vault =
        Vault::create(&path, first.clone(), Options::plain(), ObjectFormat::Sha256).unwrap();
    vault
        .db()
        .apply(
            vault.db().view().revision(),
            vec![Edit::put("items", json!({"id":"a","price":null}))],
        )
        .unwrap();
    let head = vault.save().unwrap();
    drop(vault);
    let unchanged = DbSchema::from(&first)
        .version(2)
        .change_model("items", |m| m.make_required("price"))
        .change_rows("items", |_| Ok(()))
        .build()
        .unwrap();
    assert!(matches!(
        Vault::open(&path, unchanged, Options::plain()),
        Err(VaultError::Schema(Error::Document))
    ));
    assert_eq!(
        Vault::open(&path, first.clone(), Options::plain())
            .unwrap()
            .head(),
        head
    );
    let fixed = DbSchema::from(&first)
        .version(2)
        .change_model("items", |m| m.make_required("price"))
        .change_rows("items", |row| {
            row["price"] = json!("0");
            Ok(())
        })
        .build()
        .unwrap();
    let upgraded = Vault::open(&path, fixed.clone(), Options::plain()).unwrap();
    assert_eq!(
        upgraded
            .db()
            .view()
            .collection("items")
            .unwrap()
            .get("a")
            .unwrap()
            .unwrap()["price"],
        "0"
    );
    upgraded.save().unwrap();
    drop(upgraded);
    assert_eq!(
        Vault::open(&path, fixed, Options::plain())
            .unwrap()
            .db()
            .view()
            .collection("items")
            .unwrap()
            .get("a")
            .unwrap()
            .unwrap()["price"],
        "0"
    );
}

#[test]
fn same_version_changed_to_optional_has_a_different_binding() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault");
    let vault = Vault::create(&path, first(), Options::plain(), ObjectFormat::Sha256).unwrap();
    vault
        .db()
        .apply(
            vault.db().view().revision(),
            vec![Edit::put("items", json!({"id":"a","price":"0"}))],
        )
        .unwrap();
    vault.save().unwrap();
    drop(vault);
    let changed = DbSchema::new(1)
        .add_model(
            Model::closed("items")
                .primary_key("id", Type::Text)
                .optional("price", Type::Decimal),
        )
        .build()
        .unwrap();
    assert!(matches!(
        Vault::open(&path, changed, Options::plain()),
        Err(VaultError::Schema(Error::Schema))
    ));
}

#[test]
fn optional_reference_and_nested_defaults_upgrade_without_callback() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault");
    let first = DbSchema::new(1)
        .add_model(Model::closed("accounts").primary_key("id", Type::Text))
        .add_model(Model::closed("items").primary_key("id", Type::Text))
        .build()
        .unwrap();
    let second = DbSchema::from(&first)
        .version(2)
        .change_model("items", |m| {
            m.optional("account", Type::reference("accounts"))
                .required(
                    "details",
                    Type::closed_object().optional("date", Type::Date),
                )
                .optional("maybe", Type::closed_object().required("date", Type::Date))
                .required("dates", Type::array(Type::Date))
        })
        .build()
        .unwrap();
    let old = Vault::create(&path, first, Options::plain(), ObjectFormat::Sha256).unwrap();
    old.db()
        .apply(
            old.db().view().revision(),
            vec![Edit::put("items", json!({"id":"a"}))],
        )
        .unwrap();
    old.save().unwrap();
    drop(old);
    let upgraded = Vault::open(&path, second.clone(), Options::plain()).unwrap();
    assert_eq!(
        upgraded
            .db()
            .view()
            .collection("items")
            .unwrap()
            .get("a")
            .unwrap(),
        Some(json!({"id":"a","account":null,"details":{"date":null},"maybe":null,"dates":[]}))
    );
    upgraded.save().unwrap();
    drop(upgraded);
    assert_eq!(
        Vault::open(&path, second, Options::plain())
            .unwrap()
            .db()
            .view()
            .collection("items")
            .unwrap()
            .get("a")
            .unwrap()
            .unwrap()["account"],
        json!(null)
    );
}

#[test]
fn making_a_reference_optional_keeps_its_target_checks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vault");
    let first = DbSchema::new(1)
        .add_model(Model::closed("accounts").primary_key("id", Type::Text))
        .add_model(
            Model::closed("items")
                .primary_key("id", Type::Text)
                .required("account", Type::reference("accounts")),
        )
        .build()
        .unwrap();
    let second = DbSchema::from(&first)
        .version(2)
        .change_model("items", |m| m.make_optional("account"))
        .build()
        .unwrap();
    let old = Vault::create(&path, first, Options::plain(), ObjectFormat::Sha256).unwrap();
    old.db()
        .apply(
            old.db().view().revision(),
            vec![
                Edit::put("accounts", json!({"id":"a"})),
                Edit::put("items", json!({"id":"i","account":"a"})),
            ],
        )
        .unwrap();
    old.save().unwrap();
    drop(old);
    let upgraded = Vault::open(&path, second, Options::plain()).unwrap();
    assert!(matches!(
        upgraded.db().apply(
            upgraded.db().view().revision(),
            vec![Edit::delete("accounts", "a")]
        ),
        Err(Error::Reference)
    ));
    upgraded
        .db()
        .apply(
            upgraded.db().view().revision(),
            vec![
                Edit::delete("accounts", "a"),
                Edit::update("items", "i", json!({"account":null})),
            ],
        )
        .unwrap();
    upgraded.save().unwrap();
}
