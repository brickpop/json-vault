use super::*;
use crate::client::trace;
use graph::Profile;

fn replace(bytes: &[u8], old: &str, new: &str) -> Vec<u8> {
    let i = bytes
        .windows(old.len())
        .position(|w| w == old.as_bytes())
        .unwrap();
    [&bytes[..i], new.as_bytes(), &bytes[i + old.len()..]].concat()
}
#[test]
fn receipt_profiles_are_mandatory() {
    let s = Scratch::new();
    let g = LocalGit::qualify(&s.0).unwrap();
    let raw = create(&g).receipt().to_bytes();
    assert_eq!(
        EncryptedReceipt::from_bytes(&replace(&raw, "jv-encrypted-2", "jv-plain-1")),
        Err(E::InvalidInput)
    );
    let raw = g
        .prepare_plain_create(NAME, &db().view())
        .unwrap()
        .receipt()
        .to_bytes();
    assert_eq!(
        Receipt::from_bytes(&replace(&raw, "jv-plain-1", "jv-encrypted-2")),
        Err(InvalidInput)
    );
}

// Rebuild every enclosing Git object so the refusal reaches the client.
pub(super) fn rebuild(
    g: &LocalGit,
    root: &Path,
    change: impl FnOnce(&mut graph::Commit, &mut MemoryFiles),
) -> ObjectId {
    let (objects, id) = g.parent.dir(NAME).unwrap().layout().unwrap();
    let mut snapshot = graph::load(objects, id).unwrap();
    change(&mut snapshot.meta, &mut snapshot.files);
    let mut tree = vec![];
    let install = |kind: Kind, bytes: &[u8]| {
        let id = gix_object::compute_hash(SHA256, kind, bytes).unwrap();
        if !path(root, &id.to_string()).exists() {
            assert_eq!(
                object(root, std::str::from_utf8(kind.as_bytes()).unwrap(), bytes),
                id.to_string()
            );
        }
        id
    };
    for (name, data) in [
        ("000", &snapshot.files.blobs[0]),
        ("manifest", &snapshot.files.manifest),
    ] {
        tree.extend(format!("100644 {name}\0").as_bytes());
        tree.extend(install(Kind::Blob, data).as_bytes());
    }
    snapshot.meta.tree = install(Kind::Tree, &tree);
    let id = install(Kind::Commit, &snapshot.meta.encode());
    fs::write(root.join("refs/heads/vault"), format!("{id}\n")).unwrap();
    id
}

#[derive(Clone, Copy, Debug)]
enum Fault {
    MissingLf,
    Line,
    ExtraRow,
    Foreign,
    WrongProfile,
    Slot,
    Tag,
    Parent,
}

fn competing(fault: Fault, expected: E) {
    let s = Scratch::new();
    let g = LocalGit::qualify(&s.0).unwrap();
    let p = create(&g);
    let v = p.vault_id();
    let receipt = p.receipt();
    let a = p.publish().unwrap();
    let limits = Limits::default().max_rows(2);
    let read = || g.open_encrypted(NAME, v, &a, password(), schema(), limits);
    let (db, base) = read().unwrap();
    let (other, writer) = read().unwrap();
    let plan = writer
        .prepare_save(add(&other, "b"), approve)
        .unwrap()
        .unwrap();
    let root = s.0.join(NAME);
    let prior = g.parent.dir(NAME).unwrap().layout().unwrap().1;
    let id = rebuild(&g, &root, |meta, files| {
        if matches!(
            fault,
            Fault::MissingLf | Fault::Line | Fault::ExtraRow | Fault::Foreign | Fault::WrongProfile
        ) {
            meta.repository = hex_foreign(v);
        }
        match fault {
            Fault::MissingLf => {
                files.manifest.pop();
            }
            Fault::Line => files.blobs[0] = vec![b'x'; crate::validation::MIB + 1],
            Fault::ExtraRow => files.blobs[0] = files.blobs[0].repeat(3),
            Fault::Foreign => (),
            Fault::WrongProfile => {
                meta.profile = Profile::Plain;
                files.manifest.clear();
            }
            Fault::Parent => meta.parent = Some(ObjectId::Sha256([9; 32])),
            Fault::Slot | Fault::Tag => {
                let field = if matches!(fault, Fault::Slot) {
                    b"\"slots\":[[\"".as_slice()
                } else {
                    b"\"tag\":\""
                };
                let i = files
                    .manifest
                    .windows(field.len())
                    .position(|w| w == field)
                    .unwrap()
                    + field.len();
                // For the slot, change only the wrapped ciphertext, retaining the row slot ID.
                let i = if matches!(fault, Fault::Slot) {
                    let end = files.manifest[i..]
                        .windows(3)
                        .position(|w| w == b"\"]]")
                        .unwrap()
                        + i;
                    end - 64
                } else {
                    i
                };
                files.manifest[i] = if files.manifest[i] == b'A' {
                    b'B'
                } else {
                    b'A'
                };
            }
        }
    });
    let exact = EncryptedReceipt::from_bytes(&replace(
        &receipt.to_bytes(),
        &prior.to_string(),
        &id.to_string(),
    ))
    .unwrap();
    let early = !matches!(fault, Fault::Parent | Fault::Tag);
    trace::reset();
    inject(0);
    exposure::reset();
    let baseline = a.to_bytes();
    assert_eq!(
        g.inspect_encrypted(
            NAME,
            InspectionTrust::Known(&a),
            password(),
            schema(),
            limits
        )
        .err(),
        Some(expected),
        "{fault:?}"
    );
    assert_eq!(trace::derivations(), usize::from(!early));
    assert_eq!(trace::bases(), 0);
    assert!(baseline == a.to_bytes());
    trace::reset();
    assert_eq!(read().err(), Some(expected), "{fault:?}");
    assert_eq!(
        base.prepare_save(db.view().revision(), approve)
            .unwrap_err(),
        expected,
        "{fault:?}"
    );
    assert_eq!(plan.publish(), Err(P::Rejected(expected)), "{fault:?}");
    assert_eq!(
        g.resolve_encrypted(
            NAME,
            v,
            password(),
            schema(),
            limits,
            &exact,
            Publisher::Stopped
        ),
        Err(expected),
        "{fault:?}"
    );
    assert_eq!(trace::derivations(), if early { 0 } else { 2 });
    assert_eq!(trace::decryptions(), 0);
    assert_eq!(exposure::writes(), 0);
    assert!(SYNCS.take().is_empty());
    assert_eq!(g.parent.dir(NAME).unwrap().layout().unwrap().1, id);
    REQUESTS.take();
    assert_eq!(resolve(&g, v, &receipt), Ok(R::Unresolved));
    assert!(REQUESTS.take().is_empty());
}
fn hex_foreign(mut vault: [u8; 16]) -> String {
    vault[0] ^= 1;
    crate::serialization::hex(vault)
}
#[test]
fn public_framing_precedes_foreign_vault() {
    competing(Fault::MissingLf, E::Damaged);
    competing(Fault::Line, E::LimitExceeded);
    competing(Fault::ExtraRow, E::LimitExceeded);
    competing(Fault::Foreign, E::Binding);
}
#[test]
fn wrong_profile_slot_tag_and_actual_parent() {
    competing(Fault::WrongProfile, E::Unsupported);
    competing(Fault::Slot, E::Binding);
    competing(Fault::Tag, E::Damaged);
    competing(Fault::Parent, E::Damaged);
}

#[test]
fn damaged_prior_blob_cannot_be_reused_on_delete() {
    let s = Scratch::new();
    let g = LocalGit::qualify(&s.0).unwrap();
    let p = create(&g);
    let v = p.vault_id();
    let a = p.publish().unwrap();
    let (objects, id) = g.parent.dir(NAME).unwrap().layout().unwrap();
    let blob = graph::load(objects, id).unwrap().members[3];
    let (db, base) = open(&g, v, &a);
    let b = base
        .prepare_save(add(&db, "b"), approve)
        .unwrap()
        .unwrap()
        .publish()
        .unwrap();
    let (db, base) = open(&g, v, &b);
    let rev = db
        .apply(db.view().revision(), vec![Edit::delete("items", "b")])
        .unwrap()
        .revision;
    let pending = base.prepare_save(rev, approve).unwrap().unwrap();
    fs::write(path(&s.0.join(NAME), &blob.to_string()), b"broken").unwrap();
    assert_eq!(pending.publish(), Err(P::Rejected(E::Damaged)));
    open(&g, v, &b);
}

#[test]
fn arguments_and_failed_unlock_keep_the_confirmed_target() {
    let s = Scratch::new();
    let g = LocalGit::qualify(&s.0).unwrap();
    let p = create(&g);
    let v = p.vault_id();
    let r = p.receipt();
    let a = p.publish().unwrap();
    let mut other = v;
    other[0] ^= 1;
    let limits = Limits::default();
    let wrong = || {
        DbSchema::new(1)
            .add_model(Model::closed("other").primary_key("id", Type::Text))
            .build()
            .unwrap()
    };
    REQUESTS.take();
    trace::reset();
    assert_eq!(
        g.open_encrypted("/", other, &a, String::new(), wrong(), limits.max_rows(0))
            .err(),
        Some(E::InvalidLimits)
    );
    assert_eq!(
        g.open_encrypted("/", other, &a, String::new(), wrong(), limits)
            .err(),
        Some(E::InvalidCredential)
    );
    assert_eq!(
        g.open_encrypted("/", other, &a, password(), wrong(), limits)
            .err(),
        Some(E::InvalidInput)
    );
    assert_eq!(
        g.open_encrypted(NAME, v, &a, password(), wrong(), limits)
            .err(),
        Some(E::Binding)
    );
    assert_eq!(
        g.open_encrypted(NAME, other, &a, password(), schema(), limits)
            .err(),
        Some(E::Binding)
    );
    assert_eq!(resolve(&g, other, &r), Err(E::Binding));
    assert_eq!(
        g.resolve_encrypted(NAME, v, password(), wrong(), limits, &r, Publisher::Stopped),
        Err(E::Binding)
    );
    assert!(REQUESTS.take().is_empty());
    assert_eq!(trace::derivations(), 0);
    assert_eq!(
        g.open_encrypted(NAME, v, &a, "wrong".into(), schema(), limits)
            .err(),
        Some(E::UnlockFailed)
    );
    assert_eq!(
        g.resolve_encrypted(
            NAME,
            v,
            "wrong".into(),
            schema(),
            limits,
            &r,
            Publisher::Stopped
        ),
        Err(E::UnlockFailed)
    );
    assert_eq!(resolve(&g, v, &r), Ok(R::Confirmed(a)));
}

#[test]
fn valid_competitor_conflicts_only_after_limit_checks() {
    let s = Scratch::new();
    let g = LocalGit::qualify(&s.0).unwrap();
    let p = create(&g);
    let v = p.vault_id();
    let a = p.publish().unwrap();
    let limited = Limits::default().max_rows(1);
    let read = || g.open_encrypted(NAME, v, &a, password(), schema(), limited);
    let (db, base) = read().unwrap();
    let rev = db
        .apply(db.view().revision(), vec![Edit::delete("items", "a")])
        .unwrap()
        .revision;
    let small = base.prepare_save(rev, approve).unwrap().unwrap();
    let (clean, unchanged) = read().unwrap();
    let (other, loser) = open(&g, v, &a);
    let competing = loser
        .prepare_save(add(&other, "c"), approve)
        .unwrap()
        .unwrap();
    let (current, winner) = open(&g, v, &a);
    let b = winner
        .prepare_save(add(&current, "b"), approve)
        .unwrap()
        .unwrap()
        .publish()
        .unwrap();
    exposure::reset();
    assert_eq!(read().err(), Some(E::LimitExceeded));
    assert_eq!(
        unchanged
            .prepare_save(clean.view().revision(), approve)
            .unwrap_err(),
        E::LimitExceeded
    );
    assert_eq!(small.publish(), Err(P::Rejected(E::LimitExceeded)));
    assert_eq!(competing.publish(), Err(P::Rejected(E::Storage(Conflict))));
    assert_eq!(exposure::writes(), 0);
    open(&g, v, &b);
}
