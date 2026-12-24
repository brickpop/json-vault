//! Synthetic caller. The harness reserves one fresh private directory for this
//! process through delivery and confirmation. No other writers or handoffs.
use json_vault::{
    Database, DbSchema, Edit, Limits, Model, Type,
    local_git::{
        EncryptedHead, EncryptedPlan, EncryptedReceipt, EncryptedResolution, GitError, LocalGit,
        Publisher,
    },
};
use json_vault_local_git::{LocalGit as Reader, Profile, ReadError, Selection, Storage};
use serde_json::{Value, json};
use std::path::Path;

const NAME: &str = "library.git";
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

fn round_trip(parent: &Path) {
    assert!(parent.read_dir().unwrap().next().is_none());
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
    let saved = {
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
        publish(&git, plan, vault, Some(&first))
    };
    assert!(saved != first);
    let after = download(&reader, vault);
    assert!(after.revision_id() != before.revision_id() && after.manifest() != before.manifest());
    assert!(after.collections().ne(before.collections()));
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
}

fn main() {
    let mut args = std::env::args_os().skip(1);
    let first = args.next().unwrap();
    if first == "--unsupported" {
        let path = args.next().unwrap();
        assert!(args.next().is_none());
        let parent = Path::new(&path);
        let reader = Reader::qualify(parent, NAME, Profile::Encrypted2);
        let client = LocalGit::qualify(parent);
        assert!(matches!(reader, Err(ReadError::UnsupportedStorage)));
        assert!(matches!(client, Err(GitError::UnsupportedStorage)));
        println!("desktop_unsupported");
    } else {
        assert!(args.next().is_none());
        round_trip(Path::new(&first));
        println!("desktop_round_trip");
    }
}
