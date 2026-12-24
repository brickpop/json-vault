use super::*;
use crate::client::trace;
use InspectionTrust::*;

#[test]
fn head_decoder_refuses_both_receipt_formats() {
    let _scope = hooks::scope();
    let s = Scratch::new();
    let g = LocalGit::qualify(&s.0).unwrap();
    for r in [
        create(&g).receipt().to_bytes(),
        g.prepare_plain_create(NAME, &db().view())
            .unwrap()
            .receipt()
            .to_bytes(),
    ] {
        assert_eq!(EncryptedHead::from_bytes(&r), Err(E::InvalidInput));
    }
}

#[test]
fn foreign_vault_never_derives_even_with_matching_password() {
    let _scope = hooks::scope();
    let s = Scratch::new();
    let g = LocalGit::qualify(&s.0).unwrap();
    let p = create(&g);
    let v = p.vault_id();
    let a = p.publish().unwrap();
    let mut other = v;
    other[0] ^= 1;
    let read = |trust, pw| g.inspect_encrypted(NAME, trust, pw, schema(), Limits::default());
    hooks::reset_writes();
    trace::reset();
    for pw in [password(), "other".to_string()] {
        assert_eq!(read(Vault(other), pw).err(), Some(E::Binding));
    }
    assert_eq!(trace::derivations(), 0);
    assert_eq!(read(Vault(v), "wrong".into()).err(), Some(E::UnlockFailed));
    for trust in [Unidentified, Vault(v), Known(&a)] {
        let (preview, observed) = read(trust, password()).unwrap();
        assert_eq!(observed, a);
        assert_eq!(observed.vault_id(), v);
        assert_eq!(EncryptedHead::from_bytes(&observed.to_bytes()).unwrap(), a);
        assert!(
            preview
                .collection("items")
                .unwrap()
                .get("a")
                .unwrap()
                .is_some()
        );
    }
    assert_eq!(hooks::writes(), 0);
    assert_eq!(trace::bases(), 0);
    drop(open(&g, v, &a));
    assert_eq!(trace::bases(), 1);
}

#[test]
fn preview_and_observed_head_come_from_the_same_pin() {
    let _scope = hooks::scope();
    let s = Scratch::new();
    let g = std::rc::Rc::new(LocalGit::qualify(&s.0).unwrap());
    let p = create(&g);
    let v = p.vault_id();
    let a = p.publish().unwrap();
    let remembered = a.to_bytes();
    let writer = g.clone();
    let prior = a.clone();
    let next = std::rc::Rc::new(std::cell::OnceCell::new());
    let installed = next.clone();
    hooks::on_pin(move || {
        let (db, base) = open(&writer, v, &prior);
        let b = base
            .prepare_save(add(&db, "b"), approve)
            .unwrap()
            .unwrap()
            .publish()
            .unwrap();
        installed.set(b).unwrap();
        hooks::reset_writes();
    });
    let inspect = || {
        g.inspect_encrypted(NAME, Known(&a), password(), schema(), Limits::default())
            .unwrap()
    };
    let (preview, observed) = inspect();
    assert_eq!(observed, a);
    let rows = preview.collection("items").unwrap();
    assert!(rows.get("a").unwrap().is_some() && rows.get("b").unwrap().is_none());
    trace::reset();
    assert_eq!(
        g.open_encrypted(NAME, v, &observed, password(), schema(), Limits::default())
            .err(),
        Some(E::Storage(Conflict))
    );
    assert_eq!(
        g.inspect_encrypted(NAME, Known(&a), "wrong".into(), schema(), Limits::default())
            .err(),
        Some(E::UnlockFailed)
    );
    assert_eq!(
        g.inspect_encrypted(
            NAME,
            Known(&a),
            password(),
            schema(),
            Limits::default().max_rows(1)
        )
        .err(),
        Some(E::LimitExceeded)
    );
    let (current, head) = inspect();
    assert_eq!(&head, next.get().unwrap());
    assert_ne!(head, a);
    assert!(
        current
            .collection("items")
            .unwrap()
            .get("b")
            .unwrap()
            .is_some()
    );
    assert!(rows.get("b").unwrap().is_none());
    assert!(a.to_bytes() == remembered);
    assert_eq!(trace::bases(), 0);
    assert_eq!(hooks::writes(), 0);
}

#[test]
fn trusted_arguments_precede_access_and_damage_precedes_mismatch() {
    let _scope = hooks::scope();
    let s = Scratch::new();
    let g = LocalGit::qualify(&s.0).unwrap();
    let p = create(&g);
    let v = p.vault_id();
    let a = p.publish().unwrap();
    let before = a.to_bytes();
    let limits = Limits::default();
    let other = || {
        DbSchema::new(1)
            .add_model(Model::closed("other").primary_key("id", Type::Text))
            .build()
            .unwrap()
    };
    requests();
    trace::reset();
    hooks::reset_writes();
    let check = |name: &str, pw, model, policy| {
        g.inspect_encrypted(name, Known(&a), pw, model, policy)
            .err()
    };
    assert_eq!(
        check("/", String::new(), other(), limits.max_rows(0)),
        Some(E::InvalidLimits)
    );
    assert_eq!(
        check("/", String::new(), other(), limits),
        Some(E::InvalidCredential)
    );
    assert_eq!(
        check("/", password(), other(), limits),
        Some(E::InvalidInput)
    );
    assert_eq!(
        check("elsewhere.git", password(), schema(), limits),
        Some(E::Binding)
    );
    assert_eq!(check(NAME, password(), other(), limits), Some(E::Binding));
    assert!(requests().is_empty());
    assert_eq!(trace::derivations(), 0);
    assert_eq!(hooks::writes(), 0);
    let id = super::refusal::rebuild(&g, &s.0.join(NAME), |_, files| {
        let (_, base) = crate::client::open(
            v,
            password(),
            schema(),
            limits,
            crate::client::Parent::Genesis,
            files,
        )
        .unwrap();
        *files = base.damaged_row();
    });
    trace::reset();
    hooks::reset_writes();
    requests();
    assert_eq!(check(NAME, password(), schema(), limits), Some(E::Damaged));
    assert_eq!(requests()[0], id);
    assert_eq!(trace::decryptions(), 1);
    assert_eq!(trace::bases(), 0);
    assert_eq!(hooks::writes(), 0);
    assert!(before == a.to_bytes());
}
