//! Private interruption controls and independent stored-byte checks.
use super::{
    common::rows,
    exact_keys,
    journey::{approve, change, expect, password, schema},
};
use crate::proof::{
    self as store, Error, PublishError, Publisher, Resolution, Store,
    control::{Image, Phase, candidate, counts, image, interrupt, substitute},
    create, open, resolve,
};
use crate::{Database, Limits, View};

use sha2::{Digest, Sha256};

fn check_rows(view: &View, moved: bool) {
    expect(view, moved);
    assert!(exact_keys(view, moved));
}

type Key = [u8; 32];

fn matches_parent(side: Option<Key>, listed: &serde_json::Value, expected: Option<Key>) -> bool {
    let parents = expected.map(|p| {
        p.iter().fold(String::new(), |mut s, b| {
            use std::fmt::Write;
            write!(s, "{b:02x}").unwrap();
            s
        })
    });
    side == expected && *listed == serde_json::json!(parents.into_iter().collect::<Vec<_>>())
}

fn verify(package: &Image, fingerprint: Key, expected: Option<Key>) {
    let manifest = package.manifest();
    let files = package.files();
    assert!(package.fingerprint() == fingerprint);
    assert!(manifest.ends_with(b"\n"));
    assert!(Sha256::digest(manifest)[..] == fingerprint);
    let meta: serde_json::Value = serde_json::from_slice(manifest).expect("manifest");
    assert!(meta["format"] == 2);
    assert!(matches_parent(package.parent(), &meta["parents"], expected));
    if let Some(mut wrong) = expected {
        wrong[0] ^= 1;
        // The two fields agree with each other but disagree with this independent key.
        assert!(!matches_parent(
            package.parent(),
            &meta["parents"],
            Some(wrong)
        ));
    }
    let listed = meta["files"].as_array().unwrap();
    assert!(files.len() == 2 && listed.len() == 2);
    for (i, (entry, bytes)) in listed.iter().zip(files).enumerate() {
        let digest = format!("{:x}", Sha256::digest(bytes));
        assert!(*entry == serde_json::json!([format!("{i:032x}"), digest]));
    }
}

fn manifest_key(a: &Image) -> Key {
    Sha256::digest(a.manifest()).into()
}

#[test]
fn git_interruptions() {
    for phase in [Phase::First, Phase::Before, Phase::After] {
        store::with_git(|s| interrupted(s, phase, true, |git, _| store::control::parent_key(git)));
        store::with_git(|s| interrupted(s, phase, false, |git, _| store::control::parent_key(git)));
    }
}

#[test]
fn snapshot_interruptions() {
    for phase in [Phase::First, Phase::Before, Phase::After] {
        store::with_snapshot(|s| interrupted(s, phase, true, |_, a| manifest_key(a)));
        store::with_snapshot(|s| interrupted(s, phase, false, |_, a| manifest_key(a)));
    }
}

fn interrupted<S: Store>(s: &S, phase: Phase, creating: bool, key: impl FnOnce(&S, &Image) -> Key) {
    let genesis = Database::memory(schema(), rows().into()).unwrap().view();
    let create = create(s, &genesis, password(), approve).unwrap();
    let vault = create.vault_id();
    create
        .check_submission(s, vault, &schema(), None, &genesis)
        .unwrap();
    let before;
    let parent;
    let prior;
    let base;
    let submitted;
    let plan = if creating {
        prior = None;
        before = image(s).unwrap();
        assert!(before.is_none());
        parent = None;
        submitted = genesis;
        create
    } else {
        let a = create.publish().unwrap();
        let old = image(s).unwrap().unwrap();
        verify(&old, a.fingerprint(), None);
        parent = Some(key(s, &old));
        before = Some(old);
        let db;
        (db, base) = open(s, &a, password(), schema(), Limits::default()).unwrap();
        submitted = change(&db, true);
        prior = Some(a);
        base.prepare_save(submitted.revision(), approve)
            .unwrap()
            .unwrap()
    };
    plan.check_submission(s, vault, &schema(), prior.as_ref(), &submitted)
        .unwrap();
    let pending = plan.receipt();
    let target = pending.target();
    let frozen = candidate(&plan);
    verify(&frozen, target.fingerprint(), parent);
    assert!(frozen.parent().is_none() == creating);
    if let Some(old) = &before {
        assert!(old.files().iter().zip(frozen.files()).all(|(a, b)| a != b));
    }
    let (stages, switches) = counts(s);
    // The controller returns only after positive worker termination.
    assert_eq!(interrupt(plan, phase), (phase, 1));
    let switched = phase == Phase::After;
    assert_eq!(counts(s), (stages + 1, switches + usize::from(switched)));
    let current = image(s).unwrap();
    assert_eq!(
        current.as_ref(),
        if switched {
            Some(&frozen)
        } else {
            before.as_ref()
        }
    );
    let head = if switched {
        Some(&target)
    } else {
        prior.as_ref()
    };
    if let Some(head) = head {
        verify(
            current.as_ref().unwrap(),
            head.fingerprint(),
            if switched { parent } else { None },
        );
        let (db, _) = open(s, head, password(), schema(), Limits::default()).unwrap();
        check_rows(&db.view(), switched && !creating);
        assert!(db.view().dirty_keys().is_empty());
    }
    let result = resolve(
        s,
        &pending,
        password(),
        schema(),
        Limits::default(),
        Publisher::Stopped,
    )
    .unwrap();
    if switched {
        assert!(matches!(result,Resolution::Confirmed(h) if h==target));
    } else {
        assert!(matches!(result, Resolution::Unchanged));
    }
    check_rows(&submitted, !creating);
    assert_eq!(image(s).unwrap(), current);
    assert_eq!(counts(s), (stages + 1, switches + usize::from(switched)));
}

#[test]
fn snapshot_substitution() {
    for same_parent in [false, true] {
        store::with_snapshot(|s| {
            let genesis = Database::memory(schema(), rows().into()).unwrap().view();
            let create = create(s, &genesis, password(), approve).unwrap();
            let vault = create.vault_id();
            create
                .check_submission(s, vault, &schema(), None, &genesis)
                .unwrap();
            let a = create.publish().unwrap();
            let original = image(s).unwrap().unwrap();
            verify(&original, a.fingerprint(), None);
            let predecessor = manifest_key(&original);
            let (db, base) = open(s, &a, password(), schema(), Limits::default()).unwrap();
            check_rows(&db.view(), false);
            let submitted = change(&db, true);
            let prepare = || {
                base.prepare_save(submitted.revision(), approve)
                    .unwrap()
                    .unwrap()
            };
            let alternate = prepare();
            alternate
                .check_submission(s, vault, &schema(), Some(&a), &submitted)
                .unwrap();
            let alternate_target = alternate.receipt().target();
            let alternative = candidate(&alternate);
            verify(
                &alternative,
                alternate_target.fingerprint(),
                Some(predecessor),
            );
            let verified =
                store::control::open_candidate(&alternate, password(), schema(), Limits::default())
                    .unwrap();
            check_rows(&verified.view(), true);
            assert!(verified.view().dirty_keys().is_empty());
            assert_eq!(image(s).unwrap().as_ref(), Some(&original));
            let plan = prepare();
            plan.check_submission(s, vault, &schema(), Some(&a), &submitted)
                .unwrap();
            let ab = plan.receipt();
            let b = ab.target();
            assert_eq!(interrupt(plan, Phase::After), (Phase::After, 1));
            let accepted = image(s).unwrap().unwrap();
            verify(&accepted, b.fingerprint(), Some(predecessor));
            assert!(accepted.parent() == Some(a.fingerprint()));
            let wrong = if same_parent { alternative } else { original };
            assert!(wrong.fingerprint() != b.fingerprint());
            assert!((wrong.parent() == accepted.parent()) == same_parent);

            let load = || open(s, &b, password(), schema(), Limits::default()).unwrap();
            let (idle, clean) = load();
            let (editor, writer) = load();
            let draft = change(&editor, false);
            let prepare_inverse = || {
                let plan = writer
                    .prepare_save(draft.revision(), approve)
                    .unwrap()
                    .unwrap();
                plan.check_submission(s, vault, &schema(), Some(&b), &draft)
                    .unwrap();
                plan
            };
            let interrupted = prepare_inverse();
            let bc = interrupted.receipt();
            let changed = prepare_inverse();
            assert_eq!(interrupt(interrupted, Phase::Before), (Phase::Before, 1));
            assert_eq!(image(s).unwrap(), Some(accepted.clone()));
            // Keep B's live condition while replacing only the authenticated package.
            substitute(s, &wrong);
            let installed = image(s).unwrap().unwrap();
            assert!(
                installed.files() == wrong.files()
                    && installed.manifest() == wrong.manifest()
                    && installed.parent() == wrong.parent()
            );
            let previous = counts(s);
            assert!(matches!(
                clean.prepare_save(idle.view().revision(), approve),
                Err(Error::Damaged)
            ));
            assert!(matches!(
                changed.publish(),
                Err(PublishError::Rejected(Error::Damaged))
            ));
            for receipt in [&ab, &bc] {
                assert!(matches!(
                    resolve(
                        s,
                        receipt,
                        password(),
                        schema(),
                        Limits::default(),
                        Publisher::Stopped
                    ),
                    Err(Error::Damaged)
                ));
            }
            assert_eq!(counts(s), previous);
            assert_eq!(image(s).unwrap(), Some(installed));
            // Restore only the test corruption and retry the exact retained evidence.
            substitute(s, &accepted);
            let settle = |receipt| {
                resolve(
                    s,
                    receipt,
                    password(),
                    schema(),
                    Limits::default(),
                    Publisher::Stopped,
                )
                .unwrap()
            };
            assert!(matches!(settle(&ab), Resolution::Confirmed(head) if head==b));
            assert!(matches!(settle(&bc), Resolution::Unchanged));
            assert_eq!(counts(s), previous);
            check_rows(&submitted, true);
            check_rows(&draft, false);
            assert!(editor.view().revision() == draft.revision());
        });
    }
}
