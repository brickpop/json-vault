//! Synthetic Linux trial. A surviving supervisor holds evidence in memory.
//! Worker exit does not simulate power loss or loss of the supervisor.
#![cfg(all(target_os = "linux", feature = "client-codec", feature = "local-git"))]

#[path = "encrypted_git/channel.rs"]
mod channel;
#[path = "common/git.rs"]
mod git;
#[path = "encrypted_git/inspect.rs"]
mod inspect;
#[path = "encrypted_git/supervisor.rs"]
mod supervisor;

use channel::{Channel, Tag::*};
use json_vault::{
    Database, DbSchema, Document, Edit, Limits, Model, Type,
    local_git::{
        EncryptedError as Error, EncryptedPlan, EncryptedPublishError as PublishError,
        EncryptedReceipt as Receipt, EncryptedResolution as Resolution, GitError, LocalGit,
        Publisher,
    },
};
use serde_json::json;
use std::{
    env, fs,
    path::{Path, PathBuf},
    time::Duration,
};
use supervisor::{Fault, Supervisor, discovery};

const REPO: &str = "library.git";
const TIMEOUT: Duration = Duration::from_secs(60);
const AUTHORS: &str = "authorsPrivate81";
const BOOKS: &str = "booksPrivate92";
const LINK: &str = "authorPrivate27";
const TITLE: &str = "titlePrivate38";
const ADA: &str = "AdaPrivate61";
const DRAFT: &str = "DraftPrivate34";
const TIDES: &str = "TidesPrivate48";
const WAVES: &str = "WavesPrivate59";
const PASSWORD: &str = "SyntheticUnlockPrivate72";

#[test]
fn inspect_restore_encrypted() {
    discovery::restore_and_continue();
}

#[test]
fn create_save_reopen_encrypted() {
    let mut s = Supervisor::new();
    s.run(Create, Fault::None);
    let first = inspect::snapshot(&s.root);
    s.run(EditBook, Fault::LostReply);
    assert!(s.blocked());
    s.recover();
    let second = inspect::snapshot(&s.root);
    assert!(
        first.author == second.author
            && first.books[0] != second.books[0]
            && first.books[1] == second.books[1]
    );
    s.run(DeleteBook, Fault::None);
    let third = inspect::snapshot(&s.root);
    assert!(third.author == second.author && third.books == second.books[..1]);
    s.run(Read, Fault::None);
    inspect::tree(&s.root);
}

fn catalog() -> DbSchema {
    let authors = Model::closed(AUTHORS)
        .primary_key("id", Type::Text)
        .required("name", Type::Text);
    let books = Model::closed(BOOKS)
        .primary_key("id", Type::Text)
        .required_reference(LINK, AUTHORS)
        .index(LINK)
        .required(TITLE, Type::Text);
    DbSchema::new(1)
        .add_model(authors)
        .add_model(books)
        .build()
        .unwrap()
}

fn book(id: &str, title: &str) -> Document {
    json!({"id":id,(LINK):"a1",(TITLE):title})
}
fn initial() -> Database {
    Database::memory(
        catalog(),
        vec![
            (BOOKS, book("b2", WAVES)),
            (BOOKS, book("b1", DRAFT)),
            (AUTHORS, json!({"id":"a1","name":ADA})),
        ],
    )
    .unwrap()
}
fn approve(c: &str, id: &str) -> bool {
    matches!((c, id), (AUTHORS, "a1") | (BOOKS, "b1" | "b2"))
}
fn check(db: &Database, title: &str, sibling: bool) {
    let books = db.collection(BOOKS).unwrap();
    let mut expected = vec![book("b1", title)];
    if sibling {
        expected.push(book("b2", WAVES));
    }
    assert!(books.find().where_eq(LINK, "a1").collect().unwrap() == expected);
    assert!(books.get("b1").unwrap() == Some(book("b1", title)));
    assert!(
        db.collection(AUTHORS).unwrap().get("a1").unwrap() == Some(json!({"id":"a1","name":ADA}))
    );
}
fn change(db: &Database, title: &str) {
    assert_eq!(
        db.apply(
            db.view().revision(),
            vec![Edit::replace(BOOKS, "b1", book("b1", title))]
        )
        .unwrap()
        .changed,
        1
    );
}

fn receipt(bytes: &[u8]) -> Receipt {
    let r = Receipt::from_bytes(bytes).unwrap();
    assert!(r.to_bytes() == bytes);
    r
}

#[test]
#[ignore = "launched only by the supervisor over a private socket"]
fn encrypted_worker() {
    let (mut ch, role, start) = Channel::child();
    if role == Relay {
        ch.send(EchoReply, &start);
        return;
    }
    let root = env::current_dir().unwrap();
    let git = LocalGit::qualify(&root).unwrap();
    if matches!(role, Preview | Continue | Reopen | Restart) {
        discovery::worker(ch, role, start, &git);
        return;
    }
    if role == Create {
        assert!(start.is_empty());
        let db = initial();
        let plan = git
            .prepare_encrypted_create(REPO, &db.view(), PASSWORD.into(), approve)
            .unwrap();
        ch.send(Vault, &plan.vault_id());
        dispatch(&mut ch, plan);
        return;
    }
    let vault = start.as_slice().try_into().unwrap();
    let expected = receipt(&ch.expect(Prior));
    let (db, base) = git
        .open_encrypted(
            REPO,
            vault,
            &expected.target(),
            PASSWORD.into(),
            catalog(),
            Limits::default(),
        )
        .unwrap();
    let saved = db.view();
    assert!(saved.dirty_keys().is_empty());
    check(
        &db,
        if matches!(role, EditBook | UndoWhileSaving) {
            DRAFT
        } else {
            TIDES
        },
        role != Read,
    );
    let before = inspect::inventory(&root);
    assert!(
        base.prepare_save(saved.revision(), |_, _| panic!("no-op approval"))
            .unwrap()
            .is_none()
    );
    assert!(before == inspect::inventory(&root));
    if role == Read {
        ch.send(Done, &[]);
        return;
    }
    assert!(matches!(
        base.prepare_save(initial().view().revision(), |_, _| panic!(
            "foreign approval"
        )),
        Err(Error::Stale)
    ));
    if matches!(role, EditBook | UndoWhileSaving) {
        change(&db, TIDES);
        let denied = base.prepare_save(db.view().revision(), |c, id| approve(c, id) && id != "b2");
        assert!(matches!(denied, Err(Error::DisclosureDenied)));
        assert!(before == inspect::inventory(&root));
    } else if role == ReapplyUndo {
        change(&db, DRAFT);
    } else {
        assert!(role == DeleteBook);
        db.apply(saved.revision(), vec![Edit::delete(BOOKS, "b2")])
            .unwrap();
    }
    assert!(matches!(
        base.prepare_save(saved.revision(), |_, _| panic!("stale approval")),
        Err(Error::Stale)
    ));
    let submitted = db.view().revision();
    let plan = base
        .prepare_save(submitted.clone(), approve)
        .unwrap()
        .unwrap();
    if role == UndoWhileSaving {
        change(&db, DRAFT);
        assert!(db.view().dirty_keys().is_empty());
        assert_ne!(db.view().revision(), submitted);
        dispatch(&mut ch, plan);
        check(&db, DRAFT, true);
        assert!(matches!(
            base.prepare_save(db.view().revision(), approve),
            Err(Error::Storage(GitError::Conflict))
        ));
    } else {
        dispatch(&mut ch, plan);
        assert_eq!(db.view().revision(), submitted);
    }
}

fn dispatch(ch: &mut Channel, plan: EncryptedPlan<'_>) {
    let r = plan.receipt();
    let bytes = r.to_bytes();
    ch.send(Offer, &bytes);
    if !ch.matches(EchoRequest, &bytes) {
        ch.send(Refused, &[]);
        return;
    }
    ch.send(EchoReply, &bytes);
    if !ch.matches(Authorize, &bytes) {
        ch.send(Refused, &[]);
        return;
    }
    match plan.publish() {
        Ok(head) => {
            assert_eq!(head, r.target());
            if ch.delay {
                ch.send(Pause, &[]);
                std::thread::sleep(Duration::from_secs(5));
            }
            if ch.lose_reply {
                std::process::exit(42);
            }
            ch.send(Confirmed, &bytes);
        }
        Err(PublishError::Rejected(Error::Storage(GitError::Busy))) => ch.send(Busy, &bytes),
        _ => panic!("unexpected publication result"),
    }
}

#[test]
fn later_undo_requires_explicit_reapplication() {
    for fault in [Fault::None, Fault::FailedPromotion] {
        let mut s = Supervisor::new();
        s.run(Create, Fault::None);
        let (vault, a) = s.current();
        // The application retains the later undo independently of worker lifetime.
        let later = ReapplyUndo;
        s.run(UndoWhileSaving, fault);
        if fault == Fault::FailedPromotion {
            assert!(s.blocked());
            s.recover();
        }
        let (_, b) = s.current();
        let (db, _) = s
            .git()
            .open_encrypted(
                REPO,
                vault,
                &b.target(),
                PASSWORD.into(),
                catalog(),
                Limits::default(),
            )
            .unwrap();
        check(&db, TIDES, true);
        s.run(later, Fault::None);
        let (_, c) = s.current();
        assert_ne!(c.target(), a.target());
        assert_ne!(c.target(), b.target());
        let (db, _) = s
            .git()
            .open_encrypted(
                REPO,
                vault,
                &c.target(),
                PASSWORD.into(),
                catalog(),
                Limits::default(),
            )
            .unwrap();
        check(&db, DRAFT, true);
        assert!(db.view().dirty_keys().is_empty());
        assert!(matches!(
            s.git().resolve_encrypted(
                REPO,
                vault,
                PASSWORD.into(),
                catalog(),
                Limits::default(),
                &b,
                Publisher::Stopped
            ),
            Ok(Resolution::Unresolved)
        ));
    }
}

#[test]
fn verify_competing_head_before_reporting_conflict() {
    let mut s = Supervisor::new();
    s.run(Create, Fault::None);
    let (vault, a) = s.current();
    let git = LocalGit::qualify(&s.root).unwrap();
    let open = || {
        git.open_encrypted(
            REPO,
            vault,
            &a.target(),
            PASSWORD.into(),
            catalog(),
            Limits::default(),
        )
    };
    let (db, base) = open().unwrap();
    let old = db.view();
    s.run(EditBook, Fault::None);
    let (_, b) = s.current();
    let expected = Error::Storage(GitError::Conflict);
    assert!(matches!(open(),Err(e) if e==expected));
    assert!(matches!(base.prepare_save(old.revision(),approve),Err(e) if e==expected));
    assert!(matches!(
        git.open_encrypted(
            REPO,
            vault,
            &b.target(),
            "incorrect".into(),
            catalog(),
            Limits::default()
        ),
        Err(Error::UnlockFailed)
    ));
    assert!(matches!(
        git.open_encrypted(
            REPO,
            vault,
            &a.target(),
            PASSWORD.into(),
            catalog(),
            Limits::default().max_rows(2)
        ),
        Err(Error::LimitExceeded)
    ));
    assert!(git.open_plain(REPO, catalog(), Limits::default()).is_err());
    assert!(matches!(
        b.check_origin(REPO, vault, &catalog(), None),
        Err(Error::Binding)
    ));
    assert!(matches!(
        b.check_origin("other.git", vault, &catalog(), Some(&a.target())),
        Err(Error::Binding)
    ));
    assert!(json_vault::local_git::Receipt::from_bytes(&b.to_bytes()).is_err());
    // Damage only the selected loose commit. No CLI is used on this fixture.
    let repo = s.root.join(REPO);
    let id = fs::read_to_string(repo.join("refs/heads/vault")).unwrap();
    let id = id.trim_end();
    assert!(id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()));
    let file = repo.join("objects").join(&id[..2]).join(&id[2..]);
    let original = fs::read(&file).unwrap();
    fs::write(&file, b"invalid").unwrap();
    assert!(matches!(open(), Err(Error::Damaged)));
    assert!(matches!(
        base.prepare_save(old.revision(), approve),
        Err(Error::Damaged)
    ));
    fs::write(file, original).unwrap();
    check(&db, DRAFT, true);
    assert_eq!(db.view().revision(), old.revision());
}

#[test]
fn encrypted_publishers_from_one_head() {
    let mut s = Supervisor::new();
    s.run(Create, Fault::None);
    let (vault, a) = s.current();
    let git = LocalGit::qualify(&s.root).unwrap();
    let (db, base) = git
        .open_encrypted(
            REPO,
            vault,
            &a.target(),
            PASSWORD.into(),
            catalog(),
            Limits::default(),
        )
        .unwrap();
    change(&db, WAVES);
    let revision = db.view().revision();
    let stale = base
        .prepare_save(revision.clone(), approve)
        .unwrap()
        .unwrap();
    let retained = stale.receipt();
    retained
        .check_origin(REPO, vault, &catalog(), Some(&a.target()))
        .unwrap();

    // A worker prepared from A must report Busy while the supervisor holds
    // exclusion. Its replacement also prepares from A, then publishes B.
    s.run(EditBook, Fault::Contention);
    assert_eq!(s.current(), (vault, a));
    s.run(EditBook, Fault::None);
    let (_, b) = s.current();
    assert_ne!(retained.target(), b.target());
    let before = inspect::inventory(&s.root);
    assert!(matches!(
        stale.publish(),
        Err(PublishError::Rejected(Error::Storage(GitError::Conflict)))
    ));
    assert!(before == inspect::inventory(&s.root));
    assert_eq!(db.view().revision(), revision);
    check(&db, WAVES, true);
    let fresh = LocalGit::qualify(&s.root).unwrap();
    let (saved, _) = fresh
        .open_encrypted(
            REPO,
            vault,
            &b.target(),
            PASSWORD.into(),
            catalog(),
            Limits::default(),
        )
        .unwrap();
    check(&saved, TIDES, true);
    assert!(saved.view().dirty_keys().is_empty());
}
