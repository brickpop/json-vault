//! Synthetic caller for both snapshot profiles. The harness supplies a private
//! parent and cooperating publishers.
mod fixture;
use json_vault::{
    Database, DbSchema, Edit, Limits, Model, Type,
    local_git::{
        EncryptedHead, EncryptedPlan, EncryptedReceipt, EncryptedResolution, LocalGit, Publisher,
        Receipt, Resolution,
    },
};
use json_vault_local_git::{LocalGit as Reader, Profile, Selection, Storage};
use serde_json::{Value, json};
use std::{path::Path, process::Command};

const NAME: &str = "library.git";
const PLAIN: &str = "plain.git";
const PASSWORD: &str = "desktop-fixture-only";

fn schema() -> DbSchema {
    DbSchema::new(1)
        .add_model(
            Model::closed("books")
                .primary_key("id", Type::Text)
                .required("title", Type::Text),
        )
        .build()
        .unwrap()
}
fn book(title: &str) -> Value {
    json!({"id":"b1","title":title})
}
fn approve(collection: &str, id: &str) -> bool {
    collection == "books" && id == "b1"
}

fn publish(
    git: &LocalGit,
    plan: EncryptedPlan<'_>,
    vault: [u8; 16],
    prior: Option<&EncryptedHead>,
) -> EncryptedHead {
    assert!(plan.vault_id() == vault);
    let bytes = plan.receipt().to_bytes();
    let pending = EncryptedReceipt::from_bytes(&bytes).unwrap();
    pending.check_origin(NAME, vault, &schema(), prior).unwrap();
    // A single synchronous publisher has stopped when publish returns.
    let result = plan.publish();
    let resolution = git
        .resolve_encrypted(
            NAME,
            vault,
            PASSWORD.into(),
            schema(),
            Limits::default(),
            &pending,
            Publisher::Stopped,
        )
        .unwrap();
    assert!(resolution == EncryptedResolution::Confirmed(pending.target()));
    let head = result.unwrap();
    assert!(head == pending.target());
    head
}

fn download(source: &impl Storage, vault: [u8; 16]) -> json_vault_local_git::Snapshot {
    let selection = source.observe(vault).unwrap();
    let marker = selection.revision_id().to_vec();
    let copy = selection.fetch().unwrap();
    assert!(copy.revision_id() == marker && copy.vault_id() == vault);
    assert!(copy.profile() == Profile::Encrypted2 && !copy.manifest().is_empty());
    assert!(copy.collections().len() == 1 && copy.collections().all(|file| !file.is_empty()));
    copy
}

fn round_trip(parent: &Path) -> Vec<u8> {
    let git = LocalGit::qualify(parent).unwrap();
    let initial = Database::memory(schema(), vec![("books", book("First"))]).unwrap();
    let create = git
        .prepare_encrypted_create(NAME, &initial.view(), PASSWORD.into(), approve)
        .unwrap();
    let vault = create.vault_id();
    let first = publish(&git, create, vault, None);
    let reader = Reader::qualify(parent, NAME, Profile::Encrypted2).unwrap();
    let before = download(&reader, vault);
    // Authenticate independently against confirmed evidence, never the download.
    let (saved, evidence) = {
        let (db, base) = git
            .open_encrypted(
                NAME,
                vault,
                &first,
                PASSWORD.into(),
                schema(),
                Limits::default(),
            )
            .unwrap();
        assert!(db.collection("books").unwrap().get("b1").unwrap() == Some(book("First")));
        assert!(
            base.prepare_save(db.view().revision(), |_, _| panic!("unexpected approval"))
                .unwrap()
                .is_none()
        );
        assert!(reader.observe(vault).unwrap().revision_id() == before.revision_id());
        let edit = db
            .apply(
                db.view().revision(),
                vec![Edit::replace("books", "b1", book("Second"))],
            )
            .unwrap();
        assert_eq!(edit.changed, 1);
        let plan = base.prepare_save(edit.revision, approve).unwrap().unwrap();
        let evidence = plan.receipt().to_bytes();
        let saved = publish(&git, plan, vault, Some(&first));
        (saved, evidence)
    };
    assert!(saved != first);
    let after = download(&reader, vault);
    assert!(after.revision_id() != before.revision_id() && after.manifest() != before.manifest());
    assert!(after.collections().ne(before.collections()));
    drop(reader);
    drop(git);
    let reopened = LocalGit::qualify(parent).unwrap();
    let (db, _) = reopened
        .open_encrypted(
            NAME,
            vault,
            &saved,
            PASSWORD.into(),
            schema(),
            Limits::default(),
        )
        .unwrap();
    assert!(db.collection("books").unwrap().get("b1").unwrap() == Some(book("Second")));
    assert!(db.view().dirty_keys().is_empty());
    evidence
}

fn plain_round_trip(parent: &Path) -> Vec<u8> {
    let git = LocalGit::qualify(parent).unwrap();
    let initial = Database::memory(schema(), vec![("books", book("First"))]).unwrap();
    let create = git.prepare_plain_create(PLAIN, &initial.view()).unwrap();
    let pending = Receipt::from_bytes(&create.receipt().to_bytes()).unwrap();
    let first = create.publish().unwrap();
    assert!(first == pending.target());
    let reader = Reader::qualify(parent, PLAIN, Profile::Plain1).unwrap();
    let selected = reader.observe(first.vault_id()).unwrap();
    let first_revision = selected.revision_id().to_vec();
    let before = selected.fetch().unwrap();
    assert!(before.profile() == Profile::Plain1);
    let (db, base) = git.open_plain(PLAIN, schema(), Limits::default()).unwrap();
    assert!(base == first);
    assert!(db.collection("books").unwrap().get("b1").unwrap() == Some(book("First")));
    db.apply(
        db.view().revision(),
        vec![Edit::replace("books", "b1", book("Second"))],
    )
    .unwrap();
    let plan = git.prepare_plain_save(&base, &db.view()).unwrap();
    let receipt = Receipt::from_bytes(&plan.receipt().to_bytes()).unwrap();
    assert!(receipt.target().vault_id() == first.vault_id());
    let saved = plan.publish().unwrap();
    assert!(saved == receipt.target() && saved != first);
    assert!(
        git.resolve_plain(
            PLAIN,
            schema(),
            Limits::default(),
            &receipt,
            Publisher::Stopped
        )
        .unwrap()
            == Resolution::Confirmed(saved.clone())
    );
    let after = reader.observe(first.vault_id()).unwrap().fetch().unwrap();
    assert!(after.revision_id() != first_revision && after.manifest() != before.manifest());
    assert!(after.collections().ne(before.collections()));
    drop(reader);
    drop(git);
    let reopened = LocalGit::qualify(parent).unwrap();
    let (db, head) = reopened
        .open_plain(PLAIN, schema(), Limits::default())
        .unwrap();
    assert!(head == saved);
    assert!(db.collection("books").unwrap().get("b1").unwrap() == Some(book("Second")));
    assert!(db.view().dirty_keys().is_empty());
    receipt.to_bytes()
}

fn encode(evidence: &[u8]) -> String {
    evidence.iter().map(|b| format!("{b:02x}")).collect()
}

fn reopen(profile: &str, parent: &Path, evidence: &[u8]) {
    let encoded = encode(evidence);
    let result = Command::new(std::env::current_exe().unwrap())
        .arg("--reopen")
        .arg(profile)
        .arg(parent)
        .arg(encoded)
        .output()
        .unwrap();
    assert!(result.status.success() && result.stdout == b"desktop_reopen ok\n");
}

fn decode(raw: &str) -> Vec<u8> {
    assert!(raw.len().is_multiple_of(2));
    (0..raw.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&raw[i..i + 2], 16).unwrap())
        .collect()
}

fn check_reopen(profile: &str, parent: &Path, evidence: &[u8]) {
    let git = LocalGit::qualify(parent).unwrap();
    let db = match profile {
        "plain" => {
            let receipt = Receipt::from_bytes(evidence).unwrap();
            let (db, head) = git.open_plain(PLAIN, schema(), Limits::default()).unwrap();
            assert!(head == receipt.target());
            db
        }
        "encrypted" => {
            let receipt = EncryptedReceipt::from_bytes(evidence).unwrap();
            let head = receipt.target();
            let (db, _) = git
                .open_encrypted(
                    NAME,
                    head.vault_id(),
                    &head,
                    PASSWORD.into(),
                    schema(),
                    Limits::default(),
                )
                .unwrap();
            db
        }
        _ => panic!("profile"),
    };
    assert!(db.collection("books").unwrap().get("b1").unwrap() == Some(book("Second")));
    assert!(db.view().dirty_keys().is_empty());
}

fn main() {
    let mut args = std::env::args_os().skip(1);
    let first = args.next().expect("private parent or --reopen");
    if first == "--write" {
        let parent = args.next().expect("parent");
        let reader = args.next().expect("reader");
        assert!(args.next().is_none());
        let parent = Path::new(&parent);
        let plain = plain_round_trip(parent);
        let encrypted = round_trip(parent);
        fixture::invoke(parent, Path::new(&reader));
        println!("{}", encode(&plain));
        println!("{}", encode(&encrypted));
        return;
    }
    if first == "--reopen" {
        let profile = args.next().expect("profile").into_string().unwrap();
        let parent = args.next().expect("parent");
        let evidence = args.next().expect("evidence").into_string().unwrap();
        assert!(args.next().is_none());
        check_reopen(&profile, Path::new(&parent), &decode(&evidence));
        println!("desktop_reopen ok");
        return;
    }
    let reader = args.next().expect("absolute reader binary");
    assert!(args.next().is_none());
    let reader = Path::new(&reader);
    assert!(reader.is_absolute());
    let parent = Path::new(&first);
    assert!(parent.read_dir().unwrap().next().is_none());
    let output = Command::new(std::env::current_exe().unwrap())
        .arg("--write")
        .arg(parent)
        .arg(reader)
        .output()
        .unwrap();
    assert!(output.status.success(), "writer failed");
    let evidence = String::from_utf8(output.stdout).unwrap();
    let mut lines = evidence.lines();
    let plain = decode(lines.next().expect("plain receipt"));
    let encrypted = decode(lines.next().expect("encrypted receipt"));
    assert!(lines.next().is_none());
    reopen("plain", parent, &plain);
    reopen("encrypted", parent, &encrypted);
    println!("desktop_round_trip");
}
