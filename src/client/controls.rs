//! Synthetic corruption controls. Re-authenticate the enclosing layer to
//! distinguish a failed inner check from a stale manifest tag or file hash.
use super::*;
use crate::{Edit, Model, Type, bytes::MemoryStage};
use serde_json::json;

const PASSWORD: &str = "secret-canary-password";
const VALUE: &str = "secret-canary-private-value";
const FIELD: &str = "secret-canary-field";
const FIRST: &str = "secret-canary-first";
const LAST: &str = "secret-canary-last";
const PARENT: [u8; 32] = [7; 32];

fn schema() -> DbSchema {
    DbSchema::new(1)
        .add_model(
            Model::closed(FIRST)
                .primary_key("id", Type::Text)
                .required(FIELD, Type::Text),
        )
        .add_model(
            Model::closed(LAST)
                .primary_key("id", Type::Text)
                .required_reference("owner", FIRST),
        )
        .build()
        .unwrap()
}
fn data() -> Database {
    Database::memory(
        schema(),
        vec![
            (FIRST, json!({"id":"a",FIELD:VALUE})),
            (LAST, json!({"id":"b","owner":"a"})),
        ],
    )
    .unwrap()
}
fn approve(collection: &str, id: &str) -> bool {
    matches!((collection, id), (FIRST, "a") | (LAST, "b"))
}
fn clean(bytes: &[u8]) {
    for secret in [PASSWORD, FIELD, VALUE, FIRST, LAST] {
        assert!(!bytes.windows(secret.len()).any(|s| s == secret.as_bytes()));
    }
}
fn check_files(files: &MemoryFiles) {
    for bytes in std::iter::once(&files.manifest).chain(&files.blobs) {
        clean(bytes);
    }
}
fn copy(f: &MemoryFiles) -> MemoryFiles {
    MemoryFiles {
        manifest: f.manifest.clone(),
        blobs: f.blobs.clone(),
    }
}

struct Fixture {
    vault: [u8; 16],
    db: Database,
    base: VerifiedBase,
}
impl Fixture {
    fn new() -> Self {
        let keys = Genesis::new(PASSWORD.into()).unwrap();
        let vault = keys.id();
        let first = keys.encode(&data().view(), approve).unwrap();
        check_files(first.files());
        let (db, base) = open(
            vault,
            PASSWORD.into(),
            schema(),
            Limits::default(),
            Parent::Genesis,
            first.files(),
        )
        .unwrap();
        Self { vault, db, base }
    }
    fn reject(&self, files: &MemoryFiles, expected: Failure, derives: usize, decryptions: usize) {
        trace::reset();
        let result = open(
            self.vault,
            PASSWORD.into(),
            schema(),
            Limits::default(),
            Parent::Genesis,
            files,
        );
        let err = result.err().unwrap();
        assert_eq!(err, expected);
        clean(format!("{err:?}").as_bytes());
        assert_eq!(
            (trace::derivations(), trace::decryptions()),
            (derives, decryptions)
        );
    }
    fn modified(&self, change: impl FnOnce(&mut Manifest)) -> MemoryFiles {
        let mut files = copy(&self.base.files);
        let mut m = wire::inspect(&files, 2).unwrap();
        change(&mut m);
        files.manifest = wire::line(&m);
        files
    }
    fn resign(&self, index: usize, blob: Vec<u8>) -> MemoryFiles {
        let mut f = self.modified(|m| {
            m.files[index].1 = wire::digest(&blob);
            m.sign(&self.base.keys.key).unwrap();
        });
        f.blobs[index] = blob;
        f
    }
    fn row(&self, context: usize, id: &str, raw: &[u8]) -> Vec<u8> {
        let nonce = crypto::random::<24>().unwrap();
        let m = &self.base.manifest;
        let ciphertext =
            crypto::seal(&self.base.keys.key, &nonce, raw, &m.row_aad(context, id)).unwrap();
        wire::line(&(id, 1, &m.slots[0].0, nonce, ciphertext))
    }
}
fn flip(text: &mut String) {
    let replacement = if text.starts_with('A') { "B" } else { "A" };
    text.replace_range(..1, replacement);
}

#[test]
fn policy_credentials_and_profile_precede_derivation() {
    let f = Fixture::new();
    let mut invalid = copy(&f.base.files);
    invalid.manifest.clear();
    trace::reset();
    let attempt =
        |pw: String, l: Limits| open(f.vault, pw, schema(), l, Parent::Genesis, &invalid).err();
    assert_eq!(
        attempt(String::new(), Limits::default().max_rows(0)),
        Some(InvalidLimits)
    );
    for pw in [String::new(), "x".repeat(1025)] {
        assert_eq!(
            attempt(pw.clone(), Limits::default()),
            Some(InvalidCredential)
        );
        assert_eq!(Genesis::new(pw).err(), Some(InvalidCredential));
    }
    assert_eq!(attempt("x".repeat(1024), Limits::default()), Some(Damaged));
    assert_eq!(trace::derivations(), 0);
    for change in [
        |m: &mut Manifest| m.format = 1,
        |m: &mut Manifest| m.format = 3,
        |m: &mut Manifest| m.suite = 2,
        |m: &mut Manifest| m.slots[0].1 = 2,
    ] {
        f.reject(&f.modified(change), Unsupported, 0, 0);
    }
    for change in [
        |m: &mut Manifest| m.schema += 1,
        |m: &mut Manifest| m.binding = "0".repeat(64),
        |m: &mut Manifest| m.vault = "0".repeat(32),
    ] {
        f.reject(&f.modified(change), Binding, 0, 0);
    }
    let alternate = DbSchema::new(1)
        .add_model(Model::closed(FIRST).primary_key("id", Type::Text))
        .build()
        .unwrap();
    assert_eq!(
        open(
            f.vault,
            PASSWORD.into(),
            alternate,
            Limits::default(),
            Parent::Genesis,
            &f.base.files
        )
        .err(),
        Some(Binding)
    );
    assert_eq!(trace::derivations(), 0);
    let plain = crate::plain::write(&f.db.view(), MemoryStage::new()).unwrap();
    f.reject(&plain, Damaged, 0, 0);
    assert!(crate::plain::open(schema(), Limits::default(), &f.base.files).is_err());
    let mut bad = copy(&f.base.files);
    bad.manifest.pop();
    f.reject(&bad, Damaged, 0, 0);
    bad.manifest = br#"{"format":2,"format":!}"#.to_vec();
    bad.manifest.push(b'\n');
    f.reject(&bad, Damaged, 0, 0);
    for change in [
        |m: &mut Manifest| m.slots[0].4.push('='),
        |m: &mut Manifest| m.slots[0].2.clear(),
        |m: &mut Manifest| m.tag = None,
        |m: &mut Manifest| m.files.swap(0, 1),
    ] {
        f.reject(&f.modified(change), Damaged, 0, 0);
    }
}

#[test]
fn authentication_and_membership_precede_row_decryption() {
    let f = Fixture::new();
    let files = &f.base.files;
    let attempt = |pw: &str, expected: Parent| {
        open(
            f.vault,
            pw.to_owned(),
            schema(),
            Limits::default(),
            expected,
            files,
        )
        .err()
    };
    assert_eq!(attempt("wrong", Parent::Genesis), Some(UnlockFailed));
    f.reject(&f.modified(|m| flip(&mut m.slots[0].4)), UnlockFailed, 1, 0);
    f.reject(
        &f.modified(|m| flip(m.tag.as_mut().unwrap())),
        Damaged,
        1,
        0,
    );
    assert_eq!(attempt(PASSWORD, Parent::Evidence(PARENT)), Some(Damaged));
    let mut missing = copy(files);
    missing.blobs.pop();
    f.reject(&missing, Damaged, 1, 0);
    let mut extra = copy(files);
    extra.blobs.push(vec![]);
    f.reject(&extra, Damaged, 1, 0);
    let mut bad = copy(files);
    bad.blobs[1].pop();
    f.reject(&bad, Damaged, 0, 0);
    let mut row = wire::envelope(&files.blobs[1], &f.base.keys.slot.0).unwrap();
    flip(&mut row.4);
    bad.blobs[1] = wire::line(&row);
    f.reject(&bad, Damaged, 1, 0);
    f.reject(&f.resign(1, wire::line(&row)), Damaged, 1, 2);
    let mut row = wire::envelope(&files.blobs[1], &f.base.keys.slot.0).unwrap();
    row.2 = "0".repeat(32);
    f.reject(&f.resign(1, wire::line(&row)), Damaged, 0, 0);
    let mut row = wire::envelope(&files.blobs[1], &f.base.keys.slot.0).unwrap();
    row.1 = 2;
    f.reject(&f.resign(1, wire::line(&row)), Unsupported, 0, 0);
}

#[test]
fn authenticated_records_still_require_the_right_context_and_links() {
    let f = Fixture::new();
    let old = copy(&f.base.files);
    let good = br#"{"id":"b","owner":"a"}"#;
    let mut row = wire::envelope(&old.blobs[1], &f.base.keys.slot.0).unwrap();
    row.0 = "c".into();
    f.reject(&f.resign(1, wire::line(&row)), Damaged, 1, 2);
    f.reject(&f.resign(1, f.row(0, "b", good)), Damaged, 1, 2);
    for payload in [
        br#"{"id":"other","owner":"a"}"#.as_slice(),
        br#"{"id":"b","owner":"missing"}"#,
        br#"{"id":"b","\u0069d":"b","owner":"a"}"#,
        br#"{"owner":"a","id":"b"}"#,
        br#"{"id":"b","owner":42}"#,
    ] {
        f.reject(&f.resign(1, f.row(1, "b", payload)), Damaged, 1, 2);
    }
    let repeated = old.blobs[1].repeat(2);
    f.reject(&f.resign(1, repeated), Damaged, 1, 2);
    let revision = f.db.view().revision();
    f.db.apply(revision, vec![Edit::delete(LAST, "b")]).unwrap();
    let child = f
        .base
        .encode(f.db.view().revision(), PARENT, approve)
        .unwrap()
        .unwrap();
    check_files(child.files());
    for parent in [Parent::Genesis, Parent::Evidence([8; 32])] {
        assert_eq!(
            open(
                f.vault,
                PASSWORD.into(),
                schema(),
                Limits::default(),
                parent,
                child.files()
            )
            .err(),
            Some(Damaged)
        );
    }
    open(
        f.vault,
        PASSWORD.into(),
        schema(),
        Limits::default(),
        Parent::Evidence(PARENT),
        child.files(),
    )
    .unwrap();
    assert!(old.manifest == f.base.files.manifest && old.blobs == f.base.files.blobs);
}

#[test]
fn bounded_manifest_arrays() {
    let f = Fixture::new();
    let at_limit = f.modified(|m| {
        m.parents = vec![hex(PARENT)];
        m.files = (0..SLOTS)
            .map(|i| (wire::ordinal(i), "1".repeat(64)))
            .collect();
    });
    trace::reset();
    let mut m = wire::inspect(&at_limit, 2).unwrap();
    assert_eq!((m.parents.len(), m.files.len()), (1, 256));
    assert_eq!(trace::derivations(), 0);
    for failure in [LimitExceeded, Damaged] {
        let mut files = copy(&at_limit);
        if failure == LimitExceeded {
            m.files.push((wire::ordinal(256), "1".repeat(64)));
        } else {
            m.files.pop();
            m.parents.push(hex(PARENT));
        }
        files.manifest = wire::line(&m);
        f.reject(&files, failure, 0, 0);
        // Bad syntax after the first excess entry must never take precedence.
        let end = files.manifest.len() - 2;
        files.manifest[end] = b'!';
        if failure == Damaged {
            let error = serde_json::from_slice::<Manifest>(&files.manifest)
                .err()
                .unwrap();
            assert!(error.to_string().starts_with("extra parent"));
        }
        f.reject(&files, failure, 0, 0);
    }
}

#[test]
fn entropy_failure_preserves_base_for_retry() {
    trace::unavailable(|| assert_eq!(Genesis::new(PASSWORD.into()).err(), Some(RandomUnavailable)));
    let f = Fixture::new();
    let foreign = Genesis::new(PASSWORD.into()).unwrap();
    trace::reset();
    assert_eq!(
        open(
            foreign.id(),
            PASSWORD.into(),
            schema(),
            Limits::default(),
            Parent::Genesis,
            &f.base.files
        )
        .err(),
        Some(Binding)
    );
    assert_eq!(trace::derivations(), 0);
    trace::unavailable(|| {
        assert_eq!(
            foreign.encode(&f.db.view(), approve).err(),
            Some(RandomUnavailable)
        )
    });
    f.db.apply(
        f.db.view().revision(),
        vec![Edit::put(FIRST, json!({"id":"a",FIELD:"changed"}))],
    )
    .unwrap();
    let save = || f.base.encode(f.db.view().revision(), PARENT, approve);
    trace::unavailable(|| assert_eq!(save().err(), Some(RandomUnavailable)));
    let a = save().unwrap().unwrap();
    let b = save().unwrap().unwrap();
    assert!(a.files().blobs[0] != b.files().blobs[0]);
    assert!(a.files().manifest != b.files().manifest);
    check_files(a.files());
}

#[test]
fn wire_budgets_before_derivation() {
    let f = Fixture::new();
    trace::reset();
    assert_eq!(
        open(
            f.vault,
            PASSWORD.into(),
            schema(),
            Limits::default().max_rows(1),
            Parent::Genesis,
            &f.base.files
        )
        .err(),
        Some(LimitExceeded)
    );
    assert_eq!((trace::derivations(), trace::decryptions()), (0, 0));
    let mut files = copy(&f.base.files);
    files.manifest.resize(MANIFEST, b' ');
    f.reject(&files, Damaged, 0, 0);
    files.manifest.push(b' ');
    f.reject(&files, LimitExceeded, 0, 0);
    let mut files = copy(&f.base.files);
    files.blobs.resize(SLOTS, vec![]);
    wire::inspect(&files, 2).unwrap();
    files.blobs.push(vec![]);
    f.reject(&files, LimitExceeded, 0, 0);
    let line = &f.base.files.blobs[0];
    files.blobs = vec![line.repeat(100_000)];
    wire::inspect(&files, 200_000).unwrap();
    files.blobs[0].extend_from_slice(line);
    trace::reset();
    assert_eq!(
        open(
            f.vault,
            PASSWORD.into(),
            schema(),
            Limits::default().max_rows(200_000),
            Parent::Genesis,
            &files
        )
        .err(),
        Some(LimitExceeded)
    );
    assert_eq!((trace::derivations(), trace::decryptions()), (0, 0));
    let mut e = wire::envelope(line, &f.base.keys.slot.0).unwrap();
    e.0 = "\n".repeat(256);
    files.blobs = vec![wire::line(&e)];
    wire::inspect(&files, 1).unwrap();
    e.0.push('a');
    files.blobs[0] = wire::line(&e);
    f.reject(&files, LimitExceeded, 0, 0);
}

#[test]
fn expanded_line_and_total_include_lf() {
    let f = Fixture::new();
    // Equal canonical payload sizes. Only the public ID grows by a byte.
    let large = |id: &str| {
        let mut row = json!({"id":id,FIELD:""});
        let padding = 786_343 - serde_json::to_vec(&row).unwrap().len();
        row[FIELD] = json!("x".repeat(padding));
        Database::memory(schema(), vec![(FIRST, row)]).unwrap()
    };
    let encode = |id: &str| {
        Genesis::new(PASSWORD.into())
            .unwrap()
            .encode(&large(id).view(), |name, key| name == FIRST && key == id)
    };
    let mut files = encode("a").unwrap().0;
    assert_eq!(files.blobs[0].len(), MIB);
    wire::inspect(&files, 1).unwrap();
    trace::reset();
    assert_eq!(encode("aa").err(), Some(LimitExceeded));
    assert_eq!((trace::seals(), trace::outputs()), (0, 0));
    files.blobs[0].push(b'x');
    files.blobs[0].swap(MIB - 1, MIB);
    f.reject(&files, LimitExceeded, 0, 0);
    files.blobs[0].remove(MIB - 1);
    files.blobs.truncate(1);
    files.blobs.resize(64, files.blobs[0].clone());
    wire::inspect(&files, 64).unwrap();
    files.blobs.push(vec![b'\n']);
    f.reject(&files, LimitExceeded, 0, 0);
}

#[test]
fn verify_current_borrows_key_and_checks_slot_and_links() {
    let f = Fixture::new();
    let verify = |files: &MemoryFiles| {
        f.base.verify_current(Source {
            parent: Parent::Genesis,
            files,
            repository: None,
        })
    };
    trace::reset();
    verify(&f.base.files).unwrap();
    assert_eq!(trace::decryptions(), 2);
    let other_slot = f.modified(|m| flip(&mut m.slots[0].4));
    assert_eq!(verify(&other_slot), Err(Binding));
    assert_eq!(trace::decryptions(), 2);
    let invalid = f.resign(1, f.row(1, "b", br#"{"id":"b","owner":"missing"}"#));
    assert_eq!(verify(&invalid), Err(Damaged));
    assert_eq!(trace::decryptions(), 4);
    assert_eq!(trace::derivations(), 0);
}

// Keep the manifest authentic so a reader must reach row authentication.
#[cfg(all(feature = "local-git", target_os = "linux"))]
impl VerifiedBase {
    pub(crate) fn damaged_row(mut self) -> MemoryFiles {
        let mut row = wire::envelope(&self.files.blobs[0], &self.keys.slot.0).unwrap();
        flip(&mut row.4);
        self.files.blobs[0] = wire::line(&row);
        self.manifest.files[0].1 = wire::digest(&self.files.blobs[0]);
        self.manifest.sign(&self.keys.key).unwrap();
        self.files.manifest = wire::line(&self.manifest);
        self.files
    }
}
