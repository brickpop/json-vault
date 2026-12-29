use json_vault::{Database, DbSchema, Edit, Error, Model, Type};
use serde_json::{Value, json};

fn schema() -> DbSchema {
    DbSchema::new(1)
        .add_model(Model::closed("accounts").primary_key("id", Type::Text))
        .add_model(
            Model::closed("items")
                .primary_key("id", Type::Text)
                .required("name", Type::Text)
                .index("name")
                .optional("text", Type::Text)
                .index("text")
                .optional("integer", Type::Integer)
                .optional("boolean", Type::Boolean)
                .optional("date", Type::Date)
                .optional("price", Type::Decimal)
                .index("price")
                .optional("list", Type::array(Type::Text))
                .optional(
                    "object",
                    Type::closed_object()
                        .required("flag", Type::Boolean)
                        .optional("note", Type::Text),
                )
                .optional_reference("account", "accounts")
                .index("account"),
        )
        .build()
        .unwrap()
}

fn row(id: &str) -> Value {
    json!({"id":id,"name":"","text":null,"integer":null,"boolean":null,
        "date":null,"price":null,"list":null,"object":null,"account":null})
}

fn kind(name: &str) -> Type {
    match name {
        "text" => Type::Text,
        "integer" => Type::Integer,
        "boolean" => Type::Boolean,
        "date" => Type::Date,
        "decimal" => Type::Decimal,
        "list" => Type::array(Type::Text),
        "object" => Type::closed_object().optional("inner", Type::Text),
        _ => unreachable!(),
    }
}

#[test]
fn every_type_distinguishes_complete_null_and_missing_fields() {
    for (name, value, wrong) in [
        ("text", json!(""), json!(4)),
        ("integer", json!(0), json!("0")),
        ("boolean", json!(false), json!(0)),
        ("date", json!("2024-02-29"), json!("2025-02-29")),
        ("decimal", json!("0"), json!(0)),
        ("list", json!([]), json!([null])),
        ("object", json!({"inner":null}), json!({})),
    ] {
        for optional in [false, true] {
            let model = Model::closed("items").primary_key("id", Type::Text);
            let model = if optional {
                model.optional("value", kind(name))
            } else {
                model.required("value", kind(name))
            };
            let schema = DbSchema::new(1).add_model(model).build().unwrap();
            for (field, allowed) in [
                (value.clone(), true),
                (Value::Null, optional),
                (wrong.clone(), false),
            ] {
                let result = Database::memory(
                    schema.clone(),
                    vec![("items", json!({"id":"a","value":field}))],
                );
                if allowed {
                    assert!(result.is_ok(), "{name} optional={optional}");
                } else {
                    assert!(
                        matches!(result, Err(Error::Document)),
                        "{name} optional={optional}"
                    );
                }
            }
            assert!(matches!(
                Database::memory(schema, vec![("items", json!({"id":"a"}))]),
                Err(Error::Document)
            ));
        }
    }
}

#[test]
fn complete_rows_require_every_key_and_only_optional_values_allow_null() {
    let input = row("a");
    Database::memory(schema(), vec![("items", input.clone())]).unwrap();
    for field in [
        "text", "integer", "boolean", "date", "price", "list", "object", "account",
    ] {
        let mut missing = input.clone();
        missing.as_object_mut().unwrap().remove(field);
        assert!(matches!(
            Database::memory(schema(), vec![("items", missing)]),
            Err(Error::Document)
        ));
    }
    let mut invalid = input.clone();
    invalid["name"] = Value::Null;
    assert!(matches!(
        Database::memory(schema(), vec![("items", invalid)]),
        Err(Error::Document)
    ));
    let mut invalid = input.clone();
    invalid["object"] = json!({"flag":false});
    assert!(matches!(
        Database::memory(schema(), vec![("items", invalid)]),
        Err(Error::Document)
    ));
    let mut valid = input.clone();
    valid["text"] = json!("");
    valid["integer"] = json!(0);
    valid["boolean"] = json!(false);
    valid["date"] = json!("2024-02-29");
    valid["price"] = json!("0");
    valid["list"] = json!([]);
    valid["object"] = json!({"flag":false,"note":null});
    valid["account"] = json!("acct");
    Database::memory(
        schema(),
        vec![("accounts", json!({"id":"acct"})), ("items", valid)],
    )
    .unwrap();
}

#[test]
fn update_clear_and_nested_replacement_are_distinct() {
    let db = Database::memory(schema(), vec![("items", row("a"))]).unwrap();
    let put = |fields| {
        db.apply(
            db.view().revision(),
            vec![Edit::update("items", "a", fields)],
        )
    };
    put(json!({"price":"0","object":{"flag":true,"note":"hi"}})).unwrap();
    put(json!({"price":null})).unwrap();
    let item = db
        .view()
        .collection("items")
        .unwrap()
        .get("a")
        .unwrap()
        .unwrap();
    assert_eq!(item["price"], Value::Null);
    assert_eq!(item["object"], json!({"flag":true,"note":"hi"}));
    assert!(matches!(
        put(json!({"object":{"flag":false}})),
        Err(Error::Document)
    ));
    assert!(matches!(
        put(json!({"object":{"flag":false,"note":null,"extra":0}})),
        Err(Error::Document)
    ));
    put(json!({"object":{"flag":false,"note":null},"price":"0"})).unwrap();
    assert_eq!(
        db.view()
            .collection("items")
            .unwrap()
            .get("a")
            .unwrap()
            .unwrap()["price"],
        "0"
    );
}

#[test]
fn null_reference_and_deletion_use_final_state() {
    let mut used = row("used");
    used["account"] = json!("acct");
    let db = Database::memory(
        schema(),
        vec![("accounts", json!({"id":"acct"})), ("items", used)],
    )
    .unwrap();
    assert!(matches!(
        db.apply(db.view().revision(), vec![Edit::delete("accounts", "acct")]),
        Err(Error::Reference)
    ));
    let mut missing = row("bad");
    missing["account"] = json!("absent");
    assert!(matches!(
        db.apply(db.view().revision(), vec![Edit::put("items", missing)]),
        Err(Error::Reference)
    ));
    db.apply(
        db.view().revision(),
        vec![
            Edit::delete("accounts", "acct"),
            Edit::update("items", "used", json!({"account":null})),
        ],
    )
    .unwrap();
    assert!(
        db.view()
            .collection("accounts")
            .unwrap()
            .get("acct")
            .unwrap()
            .is_none()
    );
    assert_eq!(
        db.view()
            .collection("items")
            .unwrap()
            .get("used")
            .unwrap()
            .unwrap()["account"],
        Value::Null
    );
}

#[test]
fn null_index_is_distinct_from_empty_and_supports_filtered_update() {
    let mut empty = row("b");
    empty["text"] = json!("");
    let mut named = row("c");
    named["text"] = json!("other");
    let db = Database::memory(
        schema(),
        vec![("items", row("a")), ("items", empty), ("items", named)],
    )
    .unwrap();
    let ids = |q: json_vault::Query| {
        q.collect()
            .unwrap()
            .into_iter()
            .map(|r| r["id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let items = || db.view().collection("items").unwrap();
    assert_eq!(ids(items().find().where_null("text")), ["a"]);
    assert_eq!(ids(items().find().where_eq("text", "")), ["b"]);
    assert_eq!(ids(items().find().where_null("name")), Vec::<String>::new());
    assert!(matches!(
        items().find().where_null("integer").collect(),
        Err(Error::UnsupportedQuery)
    ));
    assert!(matches!(
        items()
            .find()
            .where_null("text")
            .where_eq("name", "")
            .collect(),
        Err(Error::UnsupportedQuery)
    ));
    assert!(matches!(
        items()
            .find()
            .where_eq("name", "")
            .where_null("text")
            .collect(),
        Err(Error::UnsupportedQuery)
    ));
    let mut calls = 0;
    db.update_many(items().find().where_null("text"), |item| {
        calls += 1;
        item["text"] = json!("");
        Ok(())
    })
    .unwrap();
    assert_eq!(calls, 1);
    assert!(ids(items().find().where_null("text")).is_empty());
    assert_eq!(ids(items().find().where_eq("text", "")), ["a", "b"]);
    db.apply(
        db.view().revision(),
        vec![Edit::update("items", "b", json!({"text":null}))],
    )
    .unwrap();
    assert_eq!(ids(items().find().where_null("text")), ["b"]);
}

#[test]
fn schema_toggles_require_callbacks_only_when_values_need_conversion() {
    let first = DbSchema::new(1)
        .add_model(
            Model::closed("items")
                .primary_key("id", Type::Text)
                .required("price", Type::Decimal)
                .optional("note", Type::Text),
        )
        .build()
        .unwrap();
    DbSchema::from(&first)
        .version(2)
        .change_model("items", |m| {
            m.make_optional("price").optional("category", Type::Text)
        })
        .build()
        .unwrap();
    assert!(matches!(
        DbSchema::from(&first)
            .version(2)
            .change_model("items", |m| m.make_required("note"))
            .build(),
        Err(Error::Schema)
    ));
    DbSchema::from(&first)
        .version(2)
        .change_model("items", |m| m.make_required("note"))
        .change_rows("items", |row| {
            if row["note"].is_null() {
                row["note"] = json!("");
            }
            Ok(())
        })
        .build()
        .unwrap();
    for edit in [
        Box::new(|m: json_vault::ModelChanges| m.make_optional("id"))
            as Box<dyn FnOnce(json_vault::ModelChanges) -> json_vault::ModelChanges>,
        Box::new(|m| m.make_optional("absent")),
        Box::new(|m| m.make_optional("note")),
        Box::new(|m| m.make_required("price")),
        Box::new(|m| m.make_optional("price").make_required("price")),
        Box::new(|m| m.optional("new", Type::Text).make_required("new")),
        Box::new(|m| m.drop_field("price").make_optional("price")),
    ] {
        assert!(matches!(
            DbSchema::from(&first)
                .version(2)
                .change_model("items", edit)
                .build(),
            Err(Error::Schema)
        ));
    }
}

#[test]
fn type_and_reference_changes_combine_with_toggles_in_both_orders() {
    let value_first = DbSchema::new(1)
        .add_model(
            Model::closed("items")
                .primary_key("id", Type::Text)
                .required("value", Type::Text),
        )
        .build()
        .unwrap();
    let optional_value_first = DbSchema::new(1)
        .add_model(
            Model::closed("items")
                .primary_key("id", Type::Text)
                .optional("value", Type::Text),
        )
        .build()
        .unwrap();
    let reference_first = DbSchema::new(1)
        .add_model(Model::closed("one").primary_key("id", Type::Text))
        .add_model(Model::closed("two").primary_key("id", Type::Text))
        .add_model(
            Model::closed("items")
                .primary_key("id", Type::Text)
                .required_reference("target", "one"),
        )
        .build()
        .unwrap();
    let optional_reference_first = DbSchema::new(1)
        .add_model(Model::closed("one").primary_key("id", Type::Text))
        .add_model(Model::closed("two").primary_key("id", Type::Text))
        .add_model(
            Model::closed("items")
                .primary_key("id", Type::Text)
                .optional_reference("target", "one"),
        )
        .build()
        .unwrap();

    for renamed in [false, true] {
        for reverse in [false, true] {
            let field = if renamed { "amount" } else { "value" };
            for required in [false, true] {
                for callback in [false, true] {
                    let first = if required {
                        &optional_value_first
                    } else {
                        &value_first
                    };
                    let version = DbSchema::from(first).version(2);
                    let version = if renamed {
                        version.rename_field("items", "value", field)
                    } else {
                        version
                    };
                    let version = version.change_model("items", |m| {
                        if (reverse, required) == (true, true) {
                            m.change_type(field, Type::Integer).make_required(field)
                        } else if (reverse, required) == (false, true) {
                            m.make_required(field).change_type(field, Type::Integer)
                        } else if reverse {
                            m.change_type(field, Type::Integer).make_optional(field)
                        } else {
                            m.make_optional(field).change_type(field, Type::Integer)
                        }
                    });
                    let version = if callback {
                        version.change_rows("items", |_| Ok(()))
                    } else {
                        version
                    };
                    let built = version.build();
                    if callback {
                        let schema = built.unwrap();
                        Database::memory(
                            schema.clone(),
                            vec![("items", json!({"id":"a",field:0}))],
                        )
                        .unwrap();
                        let null = Database::memory(
                            schema.clone(),
                            vec![("items", json!({"id":"a",field:null}))],
                        );
                        if required {
                            assert!(matches!(null, Err(Error::Document)));
                        } else {
                            null.unwrap();
                        }
                        assert!(matches!(
                            Database::memory(
                                schema,
                                vec![("items", json!({"id":"a",field:"old"}))]
                            ),
                            Err(Error::Document)
                        ));
                    } else {
                        assert!(matches!(built, Err(Error::Schema)));
                    }
                }
            }

            let field = if renamed { "link" } else { "target" };
            for required in [false, true] {
                for callback in [false, true] {
                    let first = if required {
                        &optional_reference_first
                    } else {
                        &reference_first
                    };
                    let version = DbSchema::from(first).version(2);
                    let version = if renamed {
                        version.rename_field("items", "target", field)
                    } else {
                        version
                    };
                    let version = version.change_model("items", |m| {
                        if (reverse, required) == (true, true) {
                            m.change_reference(field, "two").make_required(field)
                        } else if (reverse, required) == (false, true) {
                            m.make_required(field).change_reference(field, "two")
                        } else if reverse {
                            m.change_reference(field, "two").make_optional(field)
                        } else {
                            m.make_optional(field).change_reference(field, "two")
                        }
                    });
                    let version = if callback {
                        version.change_rows("items", |_| Ok(()))
                    } else {
                        version
                    };
                    let built = version.build();
                    if callback {
                        let schema = built.unwrap();
                        Database::memory(
                            schema.clone(),
                            vec![
                                ("two", json!({"id":"x"})),
                                ("items", json!({"id":"a",field:"x"})),
                            ],
                        )
                        .unwrap();
                        let null = Database::memory(
                            schema.clone(),
                            vec![("items", json!({"id":"a",field:null}))],
                        );
                        if required {
                            assert!(matches!(null, Err(Error::Document)));
                        } else {
                            null.unwrap();
                        }
                        assert!(matches!(
                            Database::memory(
                                schema,
                                vec![
                                    ("one", json!({"id":"x"})),
                                    ("items", json!({"id":"a",field:"x"}))
                                ]
                            ),
                            Err(Error::Reference)
                        ));
                    } else {
                        assert!(matches!(built, Err(Error::Schema)));
                    }
                }
            }
        }
    }

    assert!(matches!(
        DbSchema::from(&value_first)
            .version(2)
            .change_model("items", |m| m.make_optional("value").make_optional("value"))
            .build(),
        Err(Error::Schema)
    ));
    assert!(matches!(
        DbSchema::from(&value_first)
            .version(2)
            .rename_field("items", "value", "amount")
            .change_model("items", |m| m.make_optional("value"))
            .build(),
        Err(Error::Schema)
    ));
}

#[test]
fn nested_optionality_change_needs_a_callback() {
    let first = DbSchema::new(1)
        .add_model(
            Model::closed("items")
                .primary_key("id", Type::Text)
                .required(
                    "details",
                    Type::closed_object().required("note", Type::Text),
                ),
        )
        .build()
        .unwrap();
    let change = |m: json_vault::ModelChanges| {
        m.change_type(
            "details",
            Type::closed_object().optional("note", Type::Text),
        )
    };
    assert!(matches!(
        DbSchema::from(&first)
            .version(2)
            .change_model("items", change)
            .build(),
        Err(Error::Schema)
    ));
    let revised = DbSchema::from(&first)
        .version(2)
        .change_model("items", change)
        .change_rows("items", |_| Ok(()))
        .build()
        .unwrap();
    Database::memory(
        revised.clone(),
        vec![("items", json!({"id":"a","details":{"note":null}}))],
    )
    .unwrap();
    assert!(matches!(
        Database::memory(revised, vec![("items", json!({"id":"a","details":{}}))]),
        Err(Error::Document)
    ));
}

#[test]
fn object_defaults_follow_only_required_paths() {
    let first = DbSchema::new(1)
        .add_model(Model::closed("items").primary_key("id", Type::Text))
        .build()
        .unwrap();
    let optional_date = Type::closed_object().optional("date", Type::Date);
    let required_date = Type::closed_object().required("date", Type::Date);
    DbSchema::from(&first)
        .version(2)
        .change_model("items", |m| {
            m.required("details", optional_date)
                .optional("maybe", required_date)
                .required("dates", Type::array(Type::Date))
        })
        .build()
        .unwrap();
    assert!(matches!(
        DbSchema::from(&first)
            .version(2)
            .change_model("items", |m| m.required(
                "details",
                Type::closed_object().required("date", Type::Date)
            ))
            .build(),
        Err(Error::Schema)
    ));
}

#[test]
fn optional_reference_addition_needs_no_callback() {
    let first = DbSchema::new(1)
        .add_model(Model::closed("accounts").primary_key("id", Type::Text))
        .add_model(Model::closed("items").primary_key("id", Type::Text))
        .build()
        .unwrap();
    DbSchema::from(&first)
        .version(2)
        .change_model("items", |m| m.optional_reference("account", "accounts"))
        .build()
        .unwrap();
    assert!(matches!(
        DbSchema::from(&first)
            .version(2)
            .change_model("items", |m| m.required_reference("account", "accounts"))
            .build(),
        Err(Error::Schema)
    ));
}
