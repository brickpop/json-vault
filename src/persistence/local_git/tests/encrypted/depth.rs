use super::*;
use std::os::unix::fs::MetadataExt;

#[test]
fn pinned_open_survives_a_competing_publish() {
    let s = Scratch::new();
    let g = std::rc::Rc::new(LocalGit::qualify(&s.0).unwrap());
    let p = create(&g);
    let v = p.vault_id();
    let a = p.publish().unwrap();
    let other = g.clone();
    let head = a.clone();
    publication::ON_PIN.set(Some(Box::new(move || {
        let (db, base) = open(&other, v, &head);
        base.prepare_save(add(&db, "b"), approve)
            .unwrap()
            .unwrap()
            .publish()
            .unwrap();
    })));
    let (db, base) = open(&g, v, &a);
    assert!(db.collection("items").unwrap().get("b").unwrap().is_none());
    assert_eq!(
        base.prepare_save(db.view().revision(), approve)
            .unwrap_err(),
        E::Storage(Conflict)
    );
}

#[test]
fn only_current_and_candidate_objects_are_read_or_synced() {
    use crate::client::trace;
    let s = Scratch::new();
    let g = LocalGit::qualify(&s.0).unwrap();
    let p = create(&g);
    let v = p.vault_id();
    let mut head = p.publish().unwrap();
    let root = s.0.join(NAME);
    let mut current = g.parent.dir(NAME).unwrap().layout().unwrap().1;
    let genesis = path(&root, &current.to_string());
    let inode = |p: PathBuf| fs::metadata(p).unwrap().ino();
    for depth in 1..=64 {
        if depth == 64 {
            fs::remove_file(&genesis).unwrap();
        }
        let (objects, id) = g.parent.dir(NAME).unwrap().layout().unwrap();
        let members = graph::load(objects, id).unwrap().members;
        assert_eq!(members.len(), 4);
        assert_eq!(members[0], current);
        inject(0);
        REQUESTS.take();
        trace::reset();
        if matches!(depth, 1 | 64) {
            exposure::reset();
            for trust in [
                InspectionTrust::Unidentified,
                InspectionTrust::Vault(v),
                InspectionTrust::Known(&head),
            ] {
                let (_, observed) = g
                    .inspect_encrypted(NAME, trust, password(), schema(), Limits::default())
                    .unwrap();
                assert_eq!(observed, head);
                assert_eq!(REQUESTS.take(), members);
            }
            assert_eq!(trace::bases(), 0);
            assert_eq!(exposure::writes(), 0);
            assert!(SYNCS.take().is_empty());
            trace::reset();
        }
        let (db, base) = open(&g, v, &head);
        assert_eq!(REQUESTS.take(), members);
        assert_eq!(trace::derivations(), 1);
        assert!(SYNCS.take().is_empty());
        trace::reset();
        exposure::reset();
        let before = inode(root.join("refs/heads/vault"));
        assert!(
            base.prepare_save(db.view().revision(), |_, _| panic!())
                .unwrap()
                .is_none()
        );
        assert_eq!(REQUESTS.take(), members);
        assert!(SYNCS.take().is_empty());
        assert_eq!(trace::decryptions(), 1 + usize::from(depth % 2 == 0));
        assert_eq!(exposure::writes(), 0);
        assert_eq!((trace::seals(), trace::outputs()), (0, 0));
        let edit = if depth % 2 == 1 {
            Edit::put("items", json!({"id":"b"}))
        } else {
            Edit::delete("items", "b")
        };
        let revision = db.apply(db.view().revision(), vec![edit]).unwrap().revision;
        let p = base.prepare_save(revision, approve).unwrap().unwrap();
        assert!(REQUESTS.take().is_empty());
        head = p.publish().unwrap();
        assert_eq!(trace::derivations(), 0);
        let work = REQUESTS.take();
        let (objects, id) = g.parent.dir(NAME).unwrap().layout().unwrap();
        let next = graph::load(objects, id).unwrap().members;
        current = id;
        assert_eq!(&work[..4], members);
        assert_eq!(&work[4..], &[next[3], next[2], next[1], next[0]]);
        let files = work[4..]
            .iter()
            .map(|id| inode(path(&root, &id.to_string())))
            .collect::<Vec<_>>();
        // Deleting b restores the original encrypted line for a. That blob
        // already exists, so only its readback barrier remains.
        let reused = usize::from(depth % 2 == 0);
        let mut expected = files[reused..].to_vec();
        expected.extend(files);
        let after = inode(root.join("refs/heads/vault"));
        expected.extend([
            inode(root.join("config")),
            inode(root.join("HEAD")),
            before,
            after,
            after,
        ]);
        assert_eq!(FILE_SYNCS.take(), expected);
        assert_eq!(SYNCS.take().len(), 31 - reused);
    }
}
