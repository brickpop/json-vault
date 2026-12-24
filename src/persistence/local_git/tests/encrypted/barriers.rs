use super::*;

#[test]
fn refusal_or_unknown_at_each_publication_barrier() {
    let _scope = hooks::scope();
    for (save, before, after) in [(false, 26, 1), (true, 24, 7)] {
        for fault in 1..=before + after {
            let s = Scratch::new();
            let g = LocalGit::qualify(&s.0).unwrap();
            let p = create(&g);
            let v = p.vault_id();
            let base;
            let p = if save {
                let (db, opened) = open(&g, v, &p.publish().unwrap());
                base = opened;
                base.prepare_save(add(&db, "b"), approve).unwrap().unwrap()
            } else {
                p
            };
            let receipt = p.receipt();
            inject(fault);
            let outcome = p.publish();
            assert_eq!(syncs().len(), fault);
            inject(0);
            let expected = if fault <= before {
                assert_eq!(outcome, Err(P::Rejected(E::Storage(Io))));
                R::Unchanged
            } else {
                assert_eq!(outcome, Err(P::Unknown));
                R::Confirmed(receipt.target())
            };
            assert_eq!(resolve(&g, v, &receipt), Ok(expected));
        }
    }
}

#[test]
fn exact_evidence_survives_every_recovery_barrier_failure() {
    let _scope = hooks::scope();
    let s = Scratch::new();
    let g = LocalGit::qualify(&s.0).unwrap();
    let plan = create(&g);
    let v = plan.vault_id();
    let r = plan.receipt();
    inject(1);
    assert_eq!(plan.publish(), Err(P::Rejected(E::Storage(Io))));
    inject(1);
    assert_eq!(resolve(&g, v, &r), Err(E::Storage(Io)));
    inject(0);
    assert_eq!(resolve(&g, v, &r), Ok(R::Unchanged));
    let p = create(&g);
    let v = p.vault_id();
    let a = p.publish().unwrap();
    let (db, base) = open(&g, v, &a);
    let revision = add(&db, "b");
    for installed in [false, true] {
        let p = base
            .prepare_save(revision.clone(), approve)
            .unwrap()
            .unwrap();
        let r = p.receipt();
        let expected = if installed {
            R::Confirmed(p.publish().unwrap())
        } else {
            inject(1);
            assert_eq!(p.publish(), Err(P::Rejected(E::Storage(Io))));
            R::Unchanged
        };
        for fault in 1..=20 {
            inject(fault);
            assert_eq!(resolve(&g, v, &r), Err(E::Storage(Io)));
            assert_eq!(syncs().len(), fault);
        }
        inject(0);
        assert_eq!(resolve(&g, v, &r), Ok(expected));
    }
}
