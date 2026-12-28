use super::*;
use crate::Error;
use crate::{Model, Type, edit::WORK};
use std::sync::Arc;
impl Image {
    fn replace(&mut self, slot: usize, data: Vec<u8>, rows: usize) {
        let mut m: Value = serde_json::from_slice(&self.manifest).unwrap();
        let f = &mut m["files"][slot];
        f["rows"] = json!(rows);
        f["bytes"] = json!(data.len());
        f["sha256"] = json!(digest(&data));
        self.manifest = encode(m);
        self.blobs[slot] = data.into();
    }
}
fn schema() -> DbSchema {
    DbSchema::new(1)
        .add_model(
            Model::closed("a")
                .primary_key("key", Type::Text)
                .required_reference("z", "z")
                .index("z"),
        )
        .add_model(Model::closed("z").primary_key("id", Type::Text))
        .build()
        .unwrap()
}
fn db() -> Database {
    Database::memory(
        schema(),
        vec![("a", json!({"key":"é","z":"1"})), ("z", json!({"id":"1"}))],
    )
    .unwrap()
}
fn fixture() -> Image {
    write(&db().view()).unwrap()
}
fn load(f: &Image) -> Result<Database> {
    open(schema(), Limits::default(), f)
}
#[test]
fn framing_and_file_integrity() {
    let mut f = fixture();
    let last = f.blobs[1].clone();
    f.blobs.pop();
    assert!(matches!(load(&f), Err(Damaged)));
    f.blobs.extend([last.clone(), vec![].into()]);
    assert!(matches!(load(&f), Err(Damaged)));
    f.blobs.pop();
    Arc::make_mut(&mut f.blobs[1])[7] = b'2';
    assert!(matches!(load(&f), Err(Damaged)));
    f.blobs[1] = last.clone();
    Arc::make_mut(&mut f.blobs[1]).pop();
    assert!(matches!(load(&f), Err(Damaged)));
    f.blobs[1] = last.clone();
    Arc::make_mut(&mut f.blobs[1]).push(0);
    assert!(matches!(load(&f), Err(Damaged)));
    f.blobs[1] = last;
    f.replace(1, b"{\"id\":\"2\"}\n".to_vec(), 1);
    assert!(matches!(load(&f), Err(Schema(Error::Reference))));
}
#[test]
fn manifest_canonical_and_bounded() {
    let mut f = fixture();
    let m = String::from_utf8(f.manifest.clone()).unwrap();
    for bad in [
        format!("{m}\n"),
        format!(" {m}"),
        m.replace("plain", r"pla\u0069n"),
        m.replace("\"schema\":1", "\"schema\":1.0"),
        m.replace(
            "\"mode\":\"plain\",\"schema\":1",
            "\"schema\":1,\"mode\":\"plain\"",
        ),
    ] {
        f.manifest = bad.into_bytes();
        assert!(matches!(load(&f), Err(Damaged)));
    }
    f.manifest = vec![0; MANIFEST];
    assert!(matches!(load(&f), Err(Damaged)));
    f.manifest.push(0);
    assert!(matches!(load(&f), Err(VaultError::Limits)));
}
fn simple() -> DbSchema {
    DbSchema::new(1)
        .add_model(Model::closed("m").primary_key("id", Type::Text))
        .build()
        .unwrap()
}
fn empty() -> Image {
    write(&Database::memory(simple(), vec![]).unwrap().view()).unwrap()
}
#[test]
fn stop_at_declared_rows() {
    let mut f = empty();
    let data: Vec<_> = (0..100_000)
        .flat_map(|i| format!("{{\"id\":\"{i:06}\"}}\n").into_bytes())
        .collect();
    f.blobs[0] = data.clone().into();
    WORK.take();
    assert!(matches!(
        open(simple(), Limits::default(), &f),
        Err(Damaged)
    ));
    assert_eq!(WORK.take().validations, 0);
    f.replace(0, data, 1);
    assert!(matches!(
        open(simple(), Limits::default(), &f),
        Err(Damaged)
    ));
    assert!(WORK.take().validations <= 1);
}
#[test]
fn ordering_and_line_syntax() {
    let mut f = empty();
    let rows = vec![("m", json!({"id":"b"})), ("m", json!({"id":"a"}))];
    assert!(Database::memory_with_limits(simple(), rows, Limits::default()).is_ok());
    for data in [
        b"{\"id\":\"b\"}\n{\"id\":\"a\"}\n".as_slice(),
        b"{\"id\":\"a\"}\n{\"id\":\"a\"}\n",
    ] {
        f.replace(0, data.to_vec(), 2);
        assert!(matches!(
            open(simple(), Limits::default(), &f),
            Err(Damaged)
        ));
    }
    for data in [
        "\n",
        "{\"id\":\"a\"}",
        "{\"id\":\"a\"}\r\n",
        " {\"id\":\"a\"}\n",
        "\u{feff}{\"id\":\"a\"}\n",
        "{\"id\":\"a\"}{}\n",
        "{\"id\":\"a\",\"id\":\"a\"}\n",
        "{\"id\":\"\\u0061\"}\n",
    ] {
        f.replace(0, data.as_bytes().to_vec(), 1);
        assert!(open(simple(), Limits::default(), &f).is_err());
    }
    f.replace(0, vec![255, 10], 1);
    assert!(matches!(
        open(simple(), Limits::default(), &f),
        Err(Damaged)
    ));
}
#[test]
fn maximum_models_and_descriptor_cap() {
    let schema = || {
        let mut b = DbSchema::new(1);
        for i in 0..2048 {
            b = b.add_model(Model::closed(&format!("c{i:063}")).primary_key("id", Type::Text));
        }
        b.build().unwrap()
    };
    let files = write(&Database::memory(schema(), vec![]).unwrap().view()).unwrap();
    assert_eq!(files.blobs.len(), 2048);
    assert!(files.blobs.iter().all(|b| b.is_empty()));
    assert!(open(schema(), Limits::default(), &files).is_ok());
    let data = encode(
        json!({"files":vec![json!({"bytes":0,"collection":"a","rows":0,"sha256":"0".repeat(64)});2049]}),
    );
    assert!(matches!(
        parse::decode(&data, true, None),
        Err(parse::Fault::Limit)
    ));
}

#[test]
fn duplicates_stop_before_the_second_value() {
    for (prefix, suffix, manifest) in [
        (r#"{"a":1,"#, "}", true),
        (r#"{"files":[{"a":1,"#, "}]}", true),
        (r#"{"nested":[{"a":1,"#, "}]}", false),
    ] {
        for key in ["a", r"\u0061"] {
            // The invalid second value would cause Syntax if consumed.
            for value in ["1", "!"] {
                let input = format!(r#"{prefix}"{key}":{value}{suffix}"#);
                assert!(matches!(
                    parse::decode(input.as_bytes(), manifest, None),
                    Err(parse::Fault::Duplicate)
                ));
            }
        }
    }
    let schema = || {
        DbSchema::new(1)
            .add_model(Model::closed("m").primary_key("id", Type::Text).required(
                "nested",
                Type::array(Type::closed_object().required("a", Type::Integer)),
            ))
            .build()
            .unwrap()
    };
    let mut f = write(&Database::memory(schema(), vec![]).unwrap().view()).unwrap();
    for key in ["a", r"\u0061"] {
        f.replace(
            0,
            format!("{{\"id\":\"1\",\"nested\":[{{\"a\":1,\"{key}\":1}}]}}\n").into_bytes(),
            1,
        );
        assert!(matches!(
            open(schema(), Limits::default(), &f),
            Err(Damaged)
        ));
    }
    f.replace(
        0,
        b"{\"id\":\"1\",\"nested\":[{\"a\":1},{\"a\":1}]}\n".to_vec(),
        1,
    );
    assert!(open(schema(), Limits::default(), &f).is_ok());
    let original = String::from_utf8(f.manifest.clone()).unwrap();
    for (field, alias) in [("rows", r"\u0072ows"), ("schema", r"\u0073chema")] {
        let token = format!(r#""{field}":1"#);
        f.manifest = original
            .replace(&token, &format!(r#"{token},"{alias}":1"#))
            .into_bytes();
        assert!(matches!(
            open(schema(), Limits::default(), &f),
            Err(Damaged)
        ));
    }
}

#[test]
fn exact_line_and_parser_limits() {
    let schema = || {
        DbSchema::new(1)
            .add_model(
                Model::closed("m")
                    .primary_key("id", Type::Text)
                    .required("note", Type::Text),
            )
            .build()
            .unwrap()
    };
    let mut row = json!({"id":"1","note":""});
    row["note"] = Value::String("x".repeat(MIB - row.to_string().len()));
    let db = Database::memory(schema(), vec![("m", row)]).unwrap();
    let mut f = write(&db.view()).unwrap();
    assert_eq!(f.blobs[0].len(), MIB + 1);
    assert!(open(schema(), Limits::default(), &f).is_ok());
    let mut bytes = (*f.blobs[0]).clone();
    bytes.insert(MIB - 2, b'x');
    f.replace(0, bytes, 1);
    assert!(matches!(
        open(schema(), Limits::default(), &f),
        Err(VaultError::Limits)
    ));
    for (manifest, max) in [(true, 4), (false, 8)] {
        for depth in [max, max + 1] {
            let nested = format!("{}1{}", "[".repeat(depth - 1), "]".repeat(depth - 1));
            assert_eq!(
                parse::decode(nested.as_bytes(), manifest, None).is_ok(),
                depth == max
            );
        }
    }
    for n in [65535, 65536] {
        let input = encode(json!(vec![1; n]));
        assert_eq!(parse::decode(&input, false, None).is_ok(), n == 65535);
    }
}

#[test]
fn trusted_policy_and_binding() {
    let binding = |primary: &str, other: &str| {
        DbSchema::new(1)
            .add_model(
                Model::closed("m")
                    .primary_key(primary, Type::Text)
                    .required(other, Type::Text),
            )
            .build()
            .unwrap()
    };
    let db = Database::memory(binding("a", "b"), vec![("m", json!({"a":"x","b":"y"}))]).unwrap();
    let f = write(&db.view()).unwrap();
    WORK.take();
    assert!(matches!(
        open(binding("b", "a"), Limits::default(), &f),
        Err(Schema(Error::Schema))
    ));
    assert_eq!(WORK.take().validations, 0);
    let mut f = fixture();
    WORK.take();
    assert!(matches!(
        open(schema(), Limits::default().max_rows(1), &f),
        Err(VaultError::Limits)
    ));
    assert_eq!(WORK.take().validations, 0);
    let m: Value = serde_json::from_slice(&f.manifest).unwrap();
    for (field, value, error) in [
        ("mode", json!("encrypted"), Unsupported),
        ("format", json!(2), Unsupported),
        ("schema", json!(2), NewerVault),
    ] {
        let mut bad = m.clone();
        bad[field] = value;
        f.manifest = encode(bad);
        assert!(matches!(load(&f),Err(e) if e==error));
    }

    let mut bad = m.clone();
    bad["files"][0]["bytes"] =
        json!(DATABASE_BYTES as u64 + 2 - number(&bad["files"][1]["bytes"]).unwrap());
    assert!(descriptors(&bad, Limits::default(), 2).is_ok());
    for bytes in [bad["files"][0]["bytes"].as_u64().unwrap() + 1, u64::MAX] {
        bad["files"][0]["bytes"] = json!(bytes);
        f.manifest = encode(bad.clone());
        assert!(matches!(load(&f), Err(VaultError::Limits)));
    }
}

#[test]
fn golden_escapes_and_signed_endpoints() {
    let schema = || {
        DbSchema::new(1)
            .add_model(
                Model::closed("m")
                    .primary_key("key", Type::Text)
                    .required("values", Type::array(Type::Integer))
                    .required("str", Type::Text),
            )
            .build()
            .unwrap()
    };
    let row = json!({"values":[i64::MAX,i64::MIN],"key":"é","str":"\u{1}\n\"\\雪"});
    let db = Database::memory(schema(), vec![("m", row.clone())]).unwrap();
    let f = write(&db.view()).unwrap();
    let expected = concat!(
        r#"{"key":"é","str":"\u0001\n\"\\雪","values":[9223372036854775807,-9223372036854775808]}"#,
        "\n"
    );
    assert!(f.blobs[0].as_slice() == expected.as_bytes());
    let fresh = open(schema(), Limits::default(), &f).unwrap();
    assert!(fresh.collection("m").unwrap().get("é").unwrap() == Some(row));
}

#[test]
fn unknown_field_rejected_before_value_and_descriptor_order_bound() {
    let root = &simple().models["m"].root;
    assert!(matches!(
        parse::decode(br#"{"id":"a","unknown":!}"#, false, Some(root)),
        Err(parse::Fault::Field)
    ));
    let mut f = fixture();
    let m: Value = serde_json::from_slice(&f.manifest).unwrap();
    let mut swapped = m.clone();
    swapped["files"].as_array_mut().unwrap().reverse();
    f.manifest = encode(swapped);
    assert!(matches!(load(&f), Err(Damaged)));
    let mut repeated = m.clone();
    repeated["files"][1] = m["files"][0].clone();
    f.manifest = encode(repeated);
    assert!(matches!(load(&f), Err(Damaged)));
    let mut bad = m.clone();
    bad["files"][1]["sha256"] = json!("A".repeat(64));
    f.manifest = encode(bad);
    assert!(matches!(load(&f), Err(Damaged)));
}

#[test]
fn metadata_errors_are_independent_of_pointer_width() {
    let mut files = fixture();
    let original: Value = serde_json::from_slice(&files.manifest).unwrap();
    let mut wrong_schema = original.clone();
    wrong_schema["schema"] = json!(1u64 << 32);
    let mut inconsistent = original.clone();
    inconsistent["files"][0]["bytes"] = json!(1u64 << 32);
    inconsistent["files"][0]["rows"] = json!(0);
    let mut oversized = original;
    oversized["files"][0]["bytes"] = json!(1u64 << 32);
    for (manifest, expected) in [
        (wrong_schema, Damaged),
        (inconsistent, Damaged),
        (oversized, VaultError::Limits),
    ] {
        files.manifest = encode(manifest);
        assert!(matches!(load(&files),Err(e) if e==expected));
    }

    let max_schema = || {
        DbSchema::new(u32::MAX)
            .add_model(Model::closed("m").primary_key("id", Type::Text))
            .build()
            .unwrap()
    };
    let db = Database::memory(max_schema(), vec![("m", json!({"id":"1"}))]).unwrap();
    let valid = write(&db.view()).unwrap();
    let manifest: Value = serde_json::from_slice(&valid.manifest).unwrap();
    assert_eq!(manifest["schema"].as_u64(), Some(u64::from(u32::MAX)));
    assert!(open(max_schema(), Limits::default(), &valid).is_ok());
}

#[test]
fn invalid_stored_collection_name_is_damaged() {
    let mut image = fixture();
    let mut manifest: Value = serde_json::from_slice(&image.manifest).unwrap();
    manifest["files"][0]["collection"] = json!("aux");
    image.manifest = encode(manifest);
    let next = schema();
    assert!(matches!(
        open(next, Limits::default(), &image),
        Err(Damaged)
    ));
}
