//! One ordinary caller drives both receiver backends. Setup is outside journey.
#![cfg(all(target_os = "linux", feature = "experimental"))]
#[path = "caller/fixture.rs"]
mod fixture;

use fixture::{Fixture, NAME, VAULT};
use json_vault::{Database, DbSchema, Edit, Model, Type, View};
use json_vault_protocol::{Binding, Change, Error, Head, Outcome, Package, Save, Snapshot};
use json_vault_receiver::Receiver;
use serde_json::json;
use std::fs;

const GRANT: [u8; 32] = [0x55; 32];
fn binding() -> Binding {
    Binding {
        service: [0x11; 16],
        installation: [0x22; 16],
        vault: VAULT,
    }
}
fn local() -> Database {
    let schema = DbSchema::new(1)
        .add_model(
            Model::closed("books")
                .primary_key("id", Type::Text)
                .required("title", Type::Text),
        )
        .build()
        .unwrap();
    Database::memory(
        schema,
        vec![
            ("books", json!({"id":"b1","title":"Draft"})),
            ("books", json!({"id":"b2","title":"Waves"})),
        ],
    )
    .unwrap()
}
fn saved(outcome: Outcome) -> Head {
    match outcome {
        Outcome::Accepted(head) => head,
        _ => panic!("expected accepted save"),
    }
}
fn prepare(view: &View, initial: &Snapshot, nonce: u8) -> Option<(Save, Package)> {
    if view.dirty_keys().is_empty() {
        return None;
    }
    assert_eq!(view.dirty_keys(), vec![("books".into(), "b1".into())]);
    assert_eq!(
        view.collection("books").unwrap().get("b1").unwrap(),
        Some(json!({"id":"b1","title":"Tides"}))
    );
    let child = fixture::child(initial.head.successor, nonce);
    let save = Save {
        binding: binding(),
        expected: initial.head.revision.clone(),
        attempt: [0x33; 16],
        parent: initial.head.successor,
        manifest: child.manifest.clone(),
        changes: vec![Change {
            collection: 1,
            id: "b1".into(),
            line: Some(fixture::changed_line()),
        }],
        fingerprint: child.fingerprint(),
    };
    Some((save, child))
}
fn journey(rx: &Receiver, initial: &Snapshot, nonce: u8, verify: fn(&Head, &Head, &Package)) {
    let binding = binding();
    assert!(rx.read(&GRANT, &binding).unwrap() == *initial);
    let local = local();
    let mut submissions = 0;
    if let Some((save, _)) = prepare(&local.view(), initial, nonce) {
        submissions += 1;
        drop(rx.save(&GRANT, &save));
    }
    assert_eq!(submissions, 0);
    assert!(rx.read(&GRANT, &binding).unwrap() == *initial);
    local
        .apply(
            local.view().revision(),
            vec![Edit::replace(
                "books",
                "b1",
                json!({"id":"b1","title":"Tides"}),
            )],
        )
        .unwrap();
    let frozen = local.view();
    let (save, child) = prepare(&frozen, initial, nonce).unwrap();
    let evidence = save.evidence().unwrap();
    // The device keeps editing after the frozen submission is formed.
    local
        .apply(
            local.view().revision(),
            vec![Edit::replace(
                "books",
                "b2",
                json!({"id":"b2","title":"Later"}),
            )],
        )
        .unwrap();
    assert!(
        frozen.collection("books").unwrap().get("b2").unwrap()
            == Some(json!({"id":"b2","title":"Waves"}))
    );
    assert!(
        local.collection("books").unwrap().get("b2").unwrap()
            == Some(json!({"id":"b2","title":"Later"}))
    );
    // A reply may be lost after the server has published. Resolve the same ID.
    submissions += 1;
    drop(rx.save(&GRANT, &save).unwrap());
    assert_eq!(submissions, 1);
    let b = saved(rx.resolve(&GRANT, &evidence).unwrap());
    verify(&initial.head, &b, &child);
    assert!(rx.resolve(&GRANT, &evidence).unwrap() == Outcome::Accepted(b.clone()));
    let observed = rx.read(&GRANT, &binding).unwrap();
    assert!(observed.head == b && observed.package == child);
    assert!(observed.package.files[0] == initial.package.files[0]);
    let old_second = initial.package.files[1]
        .split_inclusive(|&byte| byte == b'\n')
        .nth(1)
        .unwrap();
    let new_second = observed.package.files[1]
        .split_inclusive(|&byte| byte == b'\n')
        .nth(1)
        .unwrap();
    assert_eq!(new_second, old_second, "untouched ciphertext changed");
    assert!(
        local.collection("books").unwrap().get("b2").unwrap()
            == Some(json!({"id":"b2","title":"Later"}))
    );
    assert_eq!(local.view().dirty_keys().len(), 2);
    assert!(
        local
            .view()
            .dirty_keys()
            .contains(&("books".into(), "b2".into()))
    );

    let mut different = save.clone();
    different.expected = b"other-version".to_vec();
    assert!(matches!(rx.save(&GRANT, &different), Err(Error::Mismatch)));
    let mut wrong_evidence = evidence.clone();
    wrong_evidence.digest[0] ^= 1;
    assert!(matches!(
        rx.resolve(&GRANT, &wrong_evidence),
        Err(Error::Mismatch)
    ));
    let mut stale = save.clone();
    stale.attempt = [0x44; 16];
    assert!(matches!(
        rx.save(&GRANT, &stale),
        Ok(Outcome::Refused(Error::Conflict))
    ));
    assert!(matches!(
        rx.save(&GRANT, &stale),
        Ok(Outcome::Refused(Error::Conflict))
    ));
    assert!(rx.read(&GRANT, &binding).unwrap().head == b);
    let deleted = fixture::deletion(b.successor, nonce + 2);
    let remove = Save {
        binding,
        expected: b.revision.clone(),
        attempt: [0x66; 16],
        parent: b.successor,
        manifest: deleted.manifest.clone(),
        changes: vec![Change {
            collection: 1,
            id: "b2".into(),
            line: None,
        }],
        fingerprint: deleted.fingerprint(),
    };
    let remove_evidence = remove.evidence().unwrap();
    let bad_grant = [0; 32];
    let wrong_binding = Binding {
        installation: [0x99; 16],
        ..binding
    };
    assert!(matches!(rx.read(&bad_grant, &binding), Err(Error::Denied)));
    assert!(matches!(rx.save(&bad_grant, &remove), Err(Error::Denied)));
    assert!(matches!(
        rx.resolve(&bad_grant, &remove_evidence),
        Err(Error::Denied)
    ));
    assert!(matches!(
        rx.read(&GRANT, &wrong_binding),
        Err(Error::Denied)
    ));
    let mut wrong_save = remove.clone();
    wrong_save.binding = wrong_binding;
    assert!(matches!(rx.save(&GRANT, &wrong_save), Err(Error::Denied)));
    let wrong_evidence = wrong_save.evidence().unwrap();
    assert!(matches!(
        rx.resolve(&GRANT, &wrong_evidence),
        Err(Error::Denied)
    ));
    assert!(rx.read(&GRANT, &binding).unwrap().head == b);
    let c = saved(rx.save(&GRANT, &remove).unwrap());
    verify(&b, &c, &deleted);
    let final_read = rx.read(&GRANT, &binding).unwrap();
    assert!(final_read.head == c && final_read.package == deleted);
    assert!(final_read.package.files[0] == initial.package.files[0]);
    assert!(final_read.package.files[1] == fixture::changed_line());
    assert!(matches!(rx.save(&bad_grant, &save), Err(Error::Denied)));
    assert!(matches!(
        rx.resolve(&bad_grant, &evidence),
        Err(Error::Denied)
    ));
    assert!(rx.resolve(&GRANT, &evidence).unwrap() == Outcome::Accepted(b));
    assert!(rx.read(&GRANT, &binding).unwrap().head == c);
    assert!(
        local.collection("books").unwrap().get("b2").unwrap()
            == Some(json!({"id":"b2","title":"Later"}))
    );
}

#[test]
fn git_round_trip() {
    let fixture = Fixture::git();
    let rx = Receiver::git(
        binding(),
        GRANT,
        &fixture.root,
        NAME,
        fixture.initial.head.clone(),
    )
    .unwrap();
    let ref_path = fixture.root.join(NAME).join("refs/heads/vault");
    let ref_before = fs::read(&ref_path).unwrap();
    let lock = fs::File::open(&fixture.root).unwrap();
    lock.try_lock().unwrap();
    let package = fixture::child(fixture.initial.head.successor, 0x0c);
    let blocked = Save {
        binding: binding(),
        expected: fixture.initial.head.revision.clone(),
        attempt: [0x77; 16],
        parent: fixture.initial.head.successor,
        manifest: package.manifest.clone(),
        changes: vec![Change {
            collection: 1,
            id: "b1".into(),
            line: Some(fixture::changed_line()),
        }],
        fingerprint: package.fingerprint(),
    };
    assert!(matches!(rx.save(&GRANT, &blocked), Err(Error::Busy)));
    let local = local();
    local
        .apply(
            local.view().revision(),
            vec![Edit::replace(
                "books",
                "b1",
                json!({"id":"b1","title":"Local"}),
            )],
        )
        .unwrap();
    assert!(
        local.collection("books").unwrap().get("b1").unwrap()
            == Some(json!({"id":"b1","title":"Local"}))
    );
    lock.unlock().unwrap();
    assert!(fs::read(&ref_path).unwrap() == ref_before);
    assert!(rx.read(&GRANT, &binding()).unwrap() == fixture.initial);
    journey(&rx, &fixture.initial, 0x0c, fixture::verify_git_head);
}

#[test]
fn opaque_round_trip() {
    let fixture = Fixture::opaque();
    let rx = Receiver::opaque(binding(), GRANT, fixture.initial.clone()).unwrap();
    journey(&rx, &fixture.initial, 0x0d, fixture::verify_opaque_head);
}
