//! Run with just test. Only synthetic plaintext passes through these in-memory
//! adapters. The SHA-256 checks detect inconsistency, not a replaced file set.
use super::*;
use crate::bytes::Result as ByteResult;
use crate::{Edit, Model, Type, edit::WORK};
use std::cell::{Cell, RefCell};
use std::io;
use std::rc::Rc;

#[derive(Default)]
struct Fixture {
    manifest: Vec<u8>,
    files: Vec<Vec<u8>>,
    collection_requests: Cell<usize>,
    reads: RefCell<Vec<(usize, usize)>>,
    chunk: usize,
    fail: Option<usize>,
    stop: Option<&'static str>,
    finishes: Rc<Cell<usize>>,
}
impl Fixture {
    fn check(&self, phase: &str) -> ByteResult<()> {
        if self.stop == Some(phase) && self.files.len() == 2 {
            Err(Fault::Source)
        } else {
            Ok(())
        }
    }
    fn replace(&mut self, slot: usize, data: Vec<u8>, rows: usize) {
        let mut m: Value = serde_json::from_slice(&self.manifest).unwrap();
        let f = &mut m["files"][slot];
        f["rows"] = json!(rows);
        f["bytes"] = json!(data.len());
        f["sha256"] = json!(hex(Sha256::digest(&data)));
        self.manifest = encode(m);
        self.files[slot] = data;
    }
}
impl Stage for Fixture {
    type Files = Self;
    fn begin(&mut self, slot: u16) -> ByteResult<()> {
        assert_eq!(slot as usize, self.files.len());
        self.files.push(vec![]);
        self.check("begin")
    }
    fn push(&mut self, bytes: &[u8]) -> ByteResult<()> {
        self.check("push")?;
        self.files.last_mut().unwrap().extend(bytes);
        Ok(())
    }
    fn end(&mut self) -> ByteResult<()> {
        self.check("end")
    }
    fn finish(mut self, m: Vec<u8>) -> ByteResult<Self> {
        self.finishes.set(self.finishes.get() + 1);
        self.check("finish")?;
        self.manifest = m;
        Ok(self)
    }
}
struct Probe<'a> {
    data: &'a [u8],
    source: &'a Fixture,
    pos: usize,
    part: Part,
}
impl Read for Probe<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let s = self.source;
        if self.part == Part::Collection(1) && s.fail == Some(self.pos) {
            return Err(io::ErrorKind::Other.into());
        }
        let mut n = out.len().min(self.data.len());
        if s.chunk != 0 {
            n = n.min(s.chunk)
        }
        s.reads.borrow_mut().push((out.len(), n));
        out[..n].copy_from_slice(&self.data[..n]);
        self.data = &self.data[n..];
        self.pos += n;
        Ok(n)
    }
}
impl Files for Fixture {
    fn count(&self) -> ByteResult<usize> {
        Ok(self.files.len())
    }
    fn reader(&self, part: Part) -> ByteResult<impl Read + '_> {
        if matches!(part, Part::Collection(_)) {
            self.collection_requests
                .set(self.collection_requests.get() + 1);
        }
        let data = match part {
            Part::Manifest => &self.manifest,
            Part::Collection(i) => self.files.get(i as usize).ok_or(Fault::Source)?,
        };
        Ok(Probe {
            data,
            source: self,
            pos: 0,
            part,
        })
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
fn fixture() -> Fixture {
    write(&db().view(), Fixture::default()).unwrap()
}
fn load(f: &Fixture) -> Result<Database> {
    open(schema(), Limits::default(), f)
}
#[test]
fn short_reads_and_interrupted_staging() {
    let db = db();
    db.apply(
        db.view().revision(),
        vec![Edit::put("z", json!({"id":"2"}))],
    )
    .unwrap();
    let v = db.view();
    for phase in ["begin", "push", "end", "finish"] {
        let stage = Fixture {
            stop: Some(phase),
            ..Default::default()
        };
        let calls = stage.finishes.clone();
        assert!(matches!(write(&v, stage), Err(Source)));
        assert_eq!(calls.get(), usize::from(phase == "finish"));
        assert!(db.view().revision() == v.revision() && db.view().dirty_keys() == v.dirty_keys());
        assert!(db.collection("z").unwrap().get("2").unwrap() == Some(json!({"id":"2"})));
        assert!(
            db.collection("a")
                .unwrap()
                .find()
                .where_eq("z", "1")
                .collect()
                .unwrap()
                == [json!({"key":"é","z":"1"})]
        );
        let mut files = write(&v, Fixture::default()).unwrap();
        files.chunk = 1;
        WORK.take();
        assert!(load(&files).is_ok());
        assert_eq!(WORK.take().validations, 3);
    }
}
#[test]
fn framing_and_file_integrity() {
    let mut f = fixture();
    let last = f.files[1].clone();
    f.files.pop();
    assert!(matches!(load(&f), Err(Integrity)));
    f.files.extend([last.clone(), vec![]]);
    assert!(matches!(load(&f), Err(Integrity)));
    f.files.pop();
    f.files[1][7] = b'2';
    assert!(matches!(load(&f), Err(Integrity)));
    f.files[1] = last.clone();
    f.files[1].pop();
    assert!(matches!(load(&f), Err(Integrity)));
    f.files[1] = last.clone();
    f.files[1].push(0);
    assert!(matches!(load(&f), Err(Integrity)));
    f.files[1] = last;
    f.chunk = 1;
    for pos in [2, f.files[1].len()] {
        f.fail = Some(pos);
        assert!(matches!(load(&f), Err(Source)));
    }
    f.fail = None;
    f.replace(1, b"{\"id\":\"2\"}\n".to_vec(), 1);
    assert!(matches!(load(&f), Err(Validation(Error::Reference))));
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
        assert!(matches!(load(&f), Err(Malformed)));
    }
    for n in [MANIFEST, MANIFEST + 1] {
        f.manifest = vec![0; n];
        f.reads.borrow_mut().clear();
        assert_eq!(
            read_manifest(f.reader(Part::Manifest).unwrap()).is_ok(),
            n == MANIFEST
        );
        let reads = f.reads.borrow();
        assert_eq!(reads.len(), 33);
        assert!(
            reads[..32]
                .iter()
                .all(|&(req, got)| req == 16384 && got == req)
        );
        assert_eq!(reads.last().unwrap().0, 1);
    }
}
fn simple() -> DbSchema {
    DbSchema::new(1)
        .add_model(Model::closed("m").primary_key("id", Type::Text))
        .build()
        .unwrap()
}
fn empty() -> Fixture {
    write(
        &Database::memory(simple(), vec![]).unwrap().view(),
        Fixture::default(),
    )
    .unwrap()
}
#[test]
fn stop_at_declared_rows_and_probe_empty() {
    let mut f = empty();
    let data: Vec<_> = (0..100_000)
        .flat_map(|i| format!("{{\"id\":\"{i:06}\"}}\n").into_bytes())
        .collect();
    f.files[0] = data.clone();
    WORK.take();
    assert!(matches!(
        open(simple(), Limits::default(), &f),
        Err(Integrity)
    ));
    assert_eq!(WORK.take().validations, 0);
    assert_eq!(f.reads.borrow().last(), Some(&(1, 1)));
    f.replace(0, data, 1);
    f.reads.borrow_mut().clear();
    assert!(matches!(
        open(simple(), Limits::default(), &f),
        Err(Integrity)
    ));
    assert!(WORK.take().validations <= 1);
    assert_eq!(f.reads.borrow().last(), Some(&(16384, 16384)));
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
            Err(Malformed)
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
        Err(Malformed)
    ));
}
#[test]
fn maximum_models_and_descriptor_cap() {
    let schema = || {
        let mut b = DbSchema::new(1);
        for i in 0..256 {
            b = b.add_model(
                Model::closed(&format!("{i:03}{}", "\u{1}".repeat(253)))
                    .primary_key("id", Type::Text),
            );
        }
        b.build().unwrap()
    };
    let files = write(
        &Database::memory(schema(), vec![]).unwrap().view(),
        Fixture::default(),
    )
    .unwrap();
    assert_eq!(files.files.len(), 256);
    assert!(files.files.iter().all(Vec::is_empty));
    assert!(open(schema(), Limits::default(), &files).is_ok());
    let data = encode(
        json!({"files":vec![json!({"bytes":0,"collection":"a","rows":0,"sha256":"0".repeat(64)});257]}),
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
    let mut f = write(
        &Database::memory(schema(), vec![]).unwrap().view(),
        Fixture::default(),
    )
    .unwrap();
    for key in ["a", r"\u0061"] {
        f.replace(
            0,
            format!("{{\"id\":\"1\",\"nested\":[{{\"a\":1,\"{key}\":1}}]}}\n").into_bytes(),
            1,
        );
        assert!(matches!(
            open(schema(), Limits::default(), &f),
            Err(Malformed)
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
            Err(Malformed)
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
    let mut f = write(&db.view(), Fixture::default()).unwrap();
    assert_eq!(f.files[0].len(), MIB + 1);
    assert!(open(schema(), Limits::default(), &f).is_ok());
    let mut bytes = f.files[0].clone();
    bytes.insert(MIB - 2, b'x');
    f.replace(0, bytes, 1);
    assert!(matches!(
        open(schema(), Limits::default(), &f),
        Err(LimitExceeded)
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
    let f = write(&db.view(), Fixture::default()).unwrap();
    WORK.take();
    assert!(matches!(
        open(binding("b", "a"), Limits::default(), &f),
        Err(Binding)
    ));
    assert_eq!(WORK.take().validations, 0);
    let mut f = fixture();
    WORK.take();
    assert!(matches!(
        open(schema(), Limits::default().max_rows(1), &f),
        Err(LimitExceeded)
    ));
    assert_eq!(WORK.take().validations, 0);
    let m: Value = serde_json::from_slice(&f.manifest).unwrap();
    for (field, value, error) in [
        ("mode", json!("encrypted"), Unsupported),
        ("format", json!(2), Unsupported),
        ("schema", json!(2), Binding),
    ] {
        let mut bad = m.clone();
        bad[field] = value;
        f.manifest = encode(bad);
        assert!(matches!(load(&f),Err(e) if e==error));
    }
    let state = State::start(schema(), Limits::default(), 0).unwrap();
    let mut bad = m.clone();
    bad["files"][0]["bytes"] =
        json!((64 * MIB) as u64 + 2 - number(&bad["files"][1]["bytes"]).unwrap());
    assert!(descriptors(&bad, &state, 2).is_ok());
    for bytes in [bad["files"][0]["bytes"].as_u64().unwrap() + 1, u64::MAX] {
        bad["files"][0]["bytes"] = json!(bytes);
        f.manifest = encode(bad.clone());
        assert!(matches!(load(&f), Err(LimitExceeded)));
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
    let f = write(&db.view(), Fixture::default()).unwrap();
    let expected = concat!(
        r#"{"key":"é","str":"\u0001\n\"\\雪","values":[9223372036854775807,-9223372036854775808]}"#,
        "\n"
    );
    assert!(f.files[0] == expected.as_bytes());
    let fresh = open(schema(), Limits::default(), &f).unwrap();
    assert!(fresh.collection("m").unwrap().get("é").unwrap() == Some(row));
}

#[test]
fn read_ranges_and_probe_failures() {
    let mut f = fixture();
    f.chunk = 3;
    load(&f).unwrap();
    let mut calls = f.reads.borrow().clone().into_iter();
    let mut remaining = f.manifest.len();
    while remaining > 0 {
        let n = remaining.min(3);
        assert_eq!(calls.next(), Some((CHUNK, n)));
        remaining -= n;
    }
    assert_eq!(calls.next(), Some((CHUNK, 0)));
    for file in &f.files {
        let mut left = file.len();
        while left > 0 {
            assert_eq!(calls.next(), Some((left, left.min(3))));
            left -= left.min(3);
        }
        assert_eq!(calls.next(), Some((1, 0)));
    }
    assert!(calls.next().is_none());
    let mut e = write(
        &Database::memory(schema(), vec![]).unwrap().view(),
        Fixture::default(),
    )
    .unwrap();
    e.fail = Some(0);
    assert!(matches!(load(&e), Err(Source)));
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
    assert!(matches!(load(&f), Err(Integrity)));
    let mut repeated = m.clone();
    repeated["files"][1] = m["files"][0].clone();
    f.manifest = encode(repeated);
    assert!(matches!(load(&f), Err(Integrity)));
    let mut bad = m.clone();
    bad["files"][1]["sha256"] = json!("A".repeat(64));
    f.manifest = encode(bad);
    assert!(matches!(load(&f), Err(Malformed)));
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
        (wrong_schema, Binding),
        (inconsistent, Integrity),
        (oversized, LimitExceeded),
    ] {
        files.manifest = encode(manifest);
        assert!(matches!(load(&files),Err(e) if e==expected));
        assert_eq!(files.collection_requests.get(), 0);
    }

    let max_schema = || {
        DbSchema::new(u32::MAX)
            .add_model(Model::closed("m").primary_key("id", Type::Text))
            .build()
            .unwrap()
    };
    let db = Database::memory(max_schema(), vec![("m", json!({"id":"1"}))]).unwrap();
    let valid = write(&db.view(), Fixture::default()).unwrap();
    let manifest: Value = serde_json::from_slice(&valid.manifest).unwrap();
    assert_eq!(manifest["schema"].as_u64(), Some(u64::from(u32::MAX)));
    assert!(open(max_schema(), Limits::default(), &valid).is_ok());
    assert_eq!(valid.collection_requests.get(), 1);
}
