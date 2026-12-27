use super::*;
use crate::{Edit, Revision};
use EncryptedError as E;
use EncryptedResolution as R;
use serde_json::json;
const NAME: &str = "library.git";
fn password() -> String {
    "password-canary-secret".into()
}
fn approve(c: &str, id: &str) -> bool {
    c == "items" && matches!(id, "a" | "b" | "c")
}
fn db() -> Database {
    Database::memory(schema(), vec![("items", json!({"id":"a"}))]).unwrap()
}
fn add(db: &Database, id: &str) -> Revision {
    db.apply(
        db.view().revision(),
        vec![Edit::put("items", json!({"id":id}))],
    )
    .unwrap()
    .revision
}
fn create(g: &LocalGit) -> EncryptedPlan<'_> {
    g.prepare_encrypted_create(NAME, &db().view(), password(), approve)
        .unwrap()
}

#[test]
fn retained_evidence_and_destination_checks() {
    let _scope = hooks::scope();
    let s = Scratch::new();
    let g = LocalGit::qualify(&s.0).unwrap();
    let p = create(&g);
    let v = p.vault_id();
    let r = p.receipt();
    let bytes = r.to_bytes();
    assert_eq!(EncryptedReceipt::from_bytes(&bytes), Ok(r.clone()));
    assert_eq!(Receipt::from_bytes(&bytes), Err(InvalidInput));
    let plain = g
        .prepare_plain_create(NAME, &db().view())
        .unwrap()
        .receipt();
    assert_eq!(
        EncryptedReceipt::from_bytes(&plain.to_bytes()),
        Err(E::InvalidInput)
    );
    for n in 0..bytes.len() {
        assert_eq!(
            EncryptedReceipt::from_bytes(&bytes[..n]),
            Err(E::InvalidInput)
        );
    }
    r.check_origin(NAME, v, &schema(), None).unwrap();
    assert_eq!(
        r.check_origin(NAME, v, &schema(), Some(&r.target())),
        Err(E::Binding)
    );
    assert_eq!(r.check_origin("other", v, &schema(), None), Err(E::Binding));
    let a = p.publish().unwrap();
    assert_eq!(a, r.target());
    assert!(matches!(
        g.open_plain(NAME, schema(), Limits::default()),
        Err(Damaged)
    ));
    let (db, base) = g
        .open_encrypted(NAME, v, &a, password(), schema(), Limits::default())
        .unwrap();
    let old = db.view().revision();
    let lock = g.parent.lock().unwrap();
    assert_eq!(
        base.prepare_save(old.clone(), approve).unwrap_err(),
        E::Storage(Busy)
    );
    drop(lock);
    assert!(
        base.prepare_save(old.clone(), |_, _| panic!())
            .unwrap()
            .is_none()
    );
    let rev = add(&db, "b");
    assert_eq!(base.prepare_save(old, approve).unwrap_err(), E::Stale);
    let p = base.prepare_save(rev, approve).unwrap().unwrap();
    let r = p.receipt();
    r.check_origin(NAME, v, &schema(), Some(&a)).unwrap();
    let b = p.publish().unwrap();
    assert_eq!(b, r.target());
    assert_eq!(
        g.resolve_encrypted(
            NAME,
            v,
            password(),
            schema(),
            Limits::default(),
            &r,
            Publisher::Stopped
        ),
        Ok(R::Confirmed(b))
    );
}

mod barriers;
mod depth;
pub(in crate::persistence::local_git) mod exposure;
mod refusal;
use EncryptedPublishError as P;
use hooks::{file_syncs, inject, syncs};

fn open<'a>(g: &'a LocalGit, v: [u8; 16], head: &EncryptedHead) -> (Database, EncryptedBase<'a>) {
    g.open_encrypted(NAME, v, head, password(), schema(), Limits::default())
        .unwrap()
}
fn resolve(g: &LocalGit, v: [u8; 16], r: &EncryptedReceipt) -> std::result::Result<R, E> {
    let before = hooks::publications();
    let result = g.resolve_encrypted(
        NAME,
        v,
        password(),
        schema(),
        Limits::default(),
        r,
        Publisher::Stopped,
    );
    assert_eq!(hooks::publications(), before);
    result
}
mod exits;
mod inspection;
