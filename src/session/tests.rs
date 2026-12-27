use super::*;
use crate::{Model, Type, validation::MIB};
use serde_json::json;

fn start() -> Session {
    let schema = DbSchema::new(1)
        .add_model(
            Model::closed("m")
                .primary_key("id", Type::Text)
                .required("note", Type::Text)
                .index("note"),
        )
        .build()
        .unwrap();
    Session::memory(
        schema,
        vec![("m", json!({"id":"0","note":"a"}))],
        Limits::default(),
    )
    .unwrap()
}
fn change(s: &mut Session, n: &str) -> Result<Outcome, SessionError> {
    s.apply(
        s.view().revision(),
        vec![Edit::put("m", json!({"id":"0","note":n}))],
    )
}
fn prepare(s: &mut Session) -> SaveId {
    s.prepare_save(s.view().revision()).unwrap().unwrap()
}
fn read(v: &View, n: &str) {
    let c = v.collection("m").unwrap();
    let doc = json!({"id":"0","note":n});
    assert_eq!(c.get("0").unwrap(), Some(doc.clone()));
    assert_eq!(c.find().where_eq("note", n).collect().unwrap(), [doc]);
}
fn replay(s: &Session) {
    let w = &s.editor;
    let rebuilt = crate::journal::replay(&w.saved, w.log.iter(), w.bytes).unwrap();
    assert_eq!(rebuilt.dirty, w.live.dirty);
    assert_eq!(
        rebuilt.tables["m"].rows["0"].document,
        w.live.tables["m"].rows["0"].document
    );
}
fn interrupt(f: impl FnOnce() -> Result<(), SessionError>) {
    #[cfg(panic = "unwind")]
    {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        assert_eq!(
            result.unwrap_err().downcast_ref::<&str>(),
            Some(&"session interruption")
        );
    }
    #[cfg(not(panic = "unwind"))]
    assert_eq!(f(), Err(HandoverIncomplete));
}
#[test]
fn recover_terminal() {
    for terminal in [Terminal::Confirmed, Terminal::Unchanged, Terminal::Refused] {
        for note in ["a", "c"] {
            let mut s = start();
            change(&mut s, "b").unwrap();
            let submitted = s.view();
            let old_keys = submitted.dirty_keys();
            drop(prepare(&mut s));
            let SaveState::Prepared(id) = s.status().save else {
                panic!()
            };
            change(&mut s, note).unwrap();
            let live = s.view();
            let before = (s.editor.log.len(), s.editor.bytes);
            s.controls.stop = Some(Stop::Recorded);
            if terminal == Terminal::Refused {
                s.controls.refuse = true;
                interrupt(|| s.publish_once(id));
            } else {
                s.controls.skip = terminal == Terminal::Unchanged;
                s.publish_once(id).unwrap();
                let SaveState::Pending(id) = s.status().save else {
                    panic!()
                };
                interrupt(|| s.resolve(id).map(drop));
            }
            let SaveState::Finishing(id, t) = s.status().save else {
                panic!()
            };
            assert_eq!(t, terminal);
            assert_eq!(s.status().last, None);
            assert_eq!(s.status().dirty, note != "a");
            let foreign = SaveId::new();
            assert_eq!(s.resolve(foreign), Err(Binding));
            assert_eq!(s.cancel_save(id.clone()), Err(Busy));
            assert_eq!(s.publish_once(id.clone()), Err(Busy));
            assert_eq!(s.prepare_save(live.revision()), Err(Busy));
            assert_eq!(s.discard(live.revision()), Err(Busy));
            assert!(matches!(change(&mut s, "x"), Err(Busy)));
            let q = live.collection("m").unwrap().find().where_eq("note", note);
            assert!(matches!(s.update_many(q, |_| panic!()), Err(Busy)));
            let confirmed = terminal == Terminal::Confirmed;
            if confirmed {
                s.controls.failures = 2;
                for _ in 0..2 {
                    assert_eq!(s.resolve(id.clone()), Err(HandoverIncomplete));
                    assert_eq!(s.status().save, SaveState::Finishing(id.clone(), terminal));
                    assert_eq!(s.view().revision(), live.revision());
                    assert_eq!((s.editor.log.len(), s.editor.bytes), before);
                    read(&s.saved(), "a");
                }
            }
            s.controls.stop = Some(Stop::Installed);
            interrupt(|| s.resolve(id).map(drop));
            let status = s.status();
            assert_eq!(status.save, SaveState::Idle);
            assert_eq!(status.protection, Protection::MemoryOnly);
            let id = status.last.unwrap();
            let now = s.view();
            assert_eq!(now.revision() != live.revision(), confirmed);
            assert_eq!(submitted.dirty_keys(), old_keys);
            assert!(!old_keys.is_empty());
            assert!(s.saved().dirty_keys().is_empty());
            assert_eq!(s.status().dirty, confirmed || note != "a");
            read(&s.saved(), if confirmed { "b" } else { "a" });
            let saved = s.saved();
            assert_ne!(saved.revision(), submitted.revision());
            read(&now, note);
            replay(&s);
            if !confirmed {
                assert_eq!((s.editor.log.len(), s.editor.bytes), before);
            }
            let expected = match terminal {
                Terminal::Confirmed => Ok(Settlement::Confirmed),
                Terminal::Unchanged => Ok(Settlement::Unchanged),
                Terminal::Refused => Err(Refused),
            };
            for _ in 0..2 {
                assert_eq!(s.resolve(id.clone()), expected);
                assert_eq!(s.view().revision(), now.revision());
                assert_eq!(s.saved().revision(), saved.revision());
            }
            let n = usize::from(terminal != Terminal::Refused);
            assert_eq!((s.controls.sent, s.controls.observed), (n, n));
        }
    }
    passed::check(|| {});
}
#[test]
fn lost_handles() {
    let mut s = start();
    change(&mut s, "b").unwrap();
    let held = s.view();
    let keys = held.dirty_keys();
    let a = prepare(&mut s);
    s.publish_once(a.clone()).unwrap();
    s.controls.unavailable = true;
    assert_eq!(s.resolve(a.clone()), Ok(Settlement::Unresolved));
    let winner = s.binding.slot.clone();
    s.binding.slot.id = SaveId::new();
    assert_eq!(s.resolve(a.clone()), Ok(Settlement::Unresolved));
    s.binding.slot = winner;
    assert_eq!(s.resolve(a.clone()), Ok(Settlement::Confirmed));
    let saved = s.saved();
    assert_ne!(saved.revision(), held.revision());
    assert_eq!(saved.revision(), s.view().revision());
    assert!(!keys.is_empty());
    assert_eq!(held.dirty_keys(), keys);
    assert!(saved.dirty_keys().is_empty());
    assert_eq!(s.resolve(a.clone()), Ok(Settlement::Confirmed));
    assert_eq!(saved.revision(), s.saved().revision());
    assert_eq!(saved.revision(), s.view().revision());
    change(&mut s, "c").unwrap();
    for point in [Stop::BeforePrepare, Stop::Prepared] {
        s.controls.stop = Some(point);
        interrupt(|| s.prepare_save(s.view().revision()).map(drop));
        if point == Stop::BeforePrepare {
            assert_eq!(s.status().last, Some(a.clone()));
            assert_eq!(s.resolve(a.clone()), Ok(Settlement::Confirmed));
        }
    }
    let SaveState::Prepared(id) = s.status().save else {
        panic!()
    };
    assert_eq!(s.status().last, None);
    assert_eq!(s.resolve(a), Err(Binding));
    s.cancel_save(id.clone()).unwrap();
    assert_eq!(s.resolve(id), Err(Binding));
    let id = prepare(&mut s);
    s.controls.refuse = true;
    assert_eq!(s.publish_once(id.clone()), Err(Refused));
    assert_eq!(s.resolve(id), Err(Refused));
    assert_eq!((s.controls.sent, s.controls.observed), (1, 3));
    passed::check(|| {});
}

#[test]
fn suffix_limits() {
    for (count, size) in [
        (1024, 1),
        (
            128,
            MIB - 26 - json!({"id":"0","note":""}).to_string().len(),
        ),
    ] {
        let mut s = start();
        let x = "x".repeat(size);
        let y = "y".repeat(size);
        change(&mut s, &x).unwrap();
        let b = s.view();
        let charge = s.editor.bytes;
        let id = prepare(&mut s);
        let prefix = s.editor.log[0].ops.clone();
        for n in 1..count {
            change(&mut s, if n % 2 == 1 { &y } else { &x }).unwrap();
        }
        let c = s.view();
        let suffix = s.editor.log[1].ops.clone();
        assert_eq!(s.editor.bytes, charge * count);
        if count == 128 {
            assert_eq!(s.editor.bytes, 128 * MIB)
        }
        assert!(matches!(
            change(&mut s, &x),
            Err(Core(Error::LimitExceeded))
        ));
        assert_eq!(s.view().revision(), c.revision());
        s.publish_once(id.clone()).unwrap();
        assert_eq!(s.resolve(id), Ok(Settlement::Confirmed));
        assert_eq!(
            (s.editor.log.len(), s.editor.bytes),
            (count - 1, charge * (count - 1))
        );
        assert!(Arc::ptr_eq(&suffix, &s.editor.log[0].ops));
        assert_eq!(Arc::strong_count(&prefix), 1);
        replay(&s);
        let z = "z".repeat(size);
        change(&mut s, &z).unwrap();
        assert_eq!(s.editor.bytes, charge * count);
        assert_eq!(s.editor.log.last().unwrap().sequence, count as u64);
        assert!(matches!(
            change(&mut s, &y),
            Err(Core(Error::LimitExceeded))
        ));
        replay(&s);
        let next = prepare(&mut s);
        s.publish_once(next.clone()).unwrap();
        assert_eq!(s.resolve(next), Ok(Settlement::Confirmed));
        assert!(s.editor.log.is_empty());
        assert_eq!(s.editor.bytes, 0);
        read(&b, &x);
        read(&c, &y);
        read(&s.saved(), &z);
        assert_eq!((s.controls.sent, s.controls.observed), (2, 2));
        let base = s.saved();
        for _ in 0..count / 2 {
            change(&mut s, &x).unwrap();
            change(&mut s, &z).unwrap();
        }
        let held = s.view();
        assert!(!s.status().dirty);
        assert_eq!(s.prepare_save(held.revision()), Ok(None));
        let query = || {
            held.collection("m")
                .unwrap()
                .find()
                .where_eq("note", z.as_str())
        };
        let edit = |doc: &mut Document| {
            doc["note"] = x.as_str().into();
            Ok(())
        };
        assert!(matches!(
            s.update_many(query(), edit),
            Err(Core(Error::LimitExceeded))
        ));
        assert_eq!(s.status().save, SaveState::Idle);
        assert_eq!(s.view().revision(), held.revision());
        assert_eq!(s.saved().revision(), base.revision());
        read(&s.view(), &z);
        read(&s.saved(), &z);
        assert!(
            s.view()
                .collection("m")
                .unwrap()
                .find()
                .where_eq("note", x.as_str())
                .collect()
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            (s.editor.log.len(), s.editor.bytes),
            (count, count * charge)
        );
        s.discard(held.revision()).unwrap();
        assert_eq!((s.editor.log.len(), s.editor.bytes), (0, 0));
        assert_ne!(s.view().revision(), held.revision());
        let fresh = s
            .view()
            .collection("m")
            .unwrap()
            .find()
            .where_eq("note", z.as_str());
        assert_eq!(s.update_many(fresh, edit).unwrap().changed, 1);
        assert_eq!(s.editor.log[0].sequence, 1);
        assert_eq!(s.editor.bytes, charge);
        read(&held, &z);
        read(&base, &z);
        read(&s.view(), &x);
        replay(&s);
    }
    passed::check(|| {});
}

#[test]
fn filtered_batch() {
    let mut s = start();
    s.apply(
        s.view().revision(),
        vec![Edit::put("m", json!({"id":"1","note":"a"}))],
    )
    .unwrap();
    let pin = s.view();
    let before = (s.editor.log.len(), s.editor.bytes);
    let query = |v: &View| v.collection("m").unwrap().find().where_eq("note", "a");
    #[cfg(panic = "unwind")]
    {
        let saved = s.saved();
        let mut calls = 0;
        interrupt(|| {
            s.update_many(query(&pin), |doc| {
                calls += 1;
                if calls == 2 {
                    panic!("session interruption")
                }
                doc["note"] = "b".into();
                Ok(())
            })
            .map(drop)
        });
        assert_eq!(calls, 2);
        assert_eq!(s.status().save, SaveState::Idle);
        assert_eq!(s.view().revision(), pin.revision());
        assert_eq!(s.saved().revision(), saved.revision());
        read(&s.saved(), "a");
        assert_eq!(
            query(&s.view()).collect().unwrap(),
            [json!({"id":"0","note":"a"}), json!({"id":"1","note":"a"})]
        );
        assert!(
            s.view()
                .collection("m")
                .unwrap()
                .find()
                .where_eq("note", "b")
                .collect()
                .unwrap()
                .is_empty()
        );
        assert_eq!((s.editor.log.len(), s.editor.bytes), before);
    }
    let mut calls = 0;
    let result = s.update_many(query(&pin), |doc| {
        calls += 1;
        doc["note"] = "b".into();
        if calls == 2 {
            return Err(Error::Callback("stop"));
        }
        Ok(())
    });
    assert_eq!(calls, 2);
    assert!(matches!(result, Err(Core(Error::Callback("stop")))));
    assert_eq!(s.view().revision(), pin.revision());
    assert_eq!(s.update_many(query(&pin), |_| Ok(())).unwrap().changed, 0);
    assert_eq!((s.editor.log.len(), s.editor.bytes), before);
    let result = s
        .update_many(query(&pin), |doc| {
            doc["note"] = "b".into();
            Ok(())
        })
        .unwrap();
    assert_eq!(result.changed, 2);
    assert_eq!(s.editor.log.len(), before.0 + 1);
    assert_eq!(s.editor.log.last().unwrap().ops.len(), 2);
    let bytes = s.editor.bytes;
    for stale in [query(&pin), query(&start().view())] {
        assert!(matches!(
            s.update_many(stale, |_| panic!()),
            Err(Core(Error::Stale))
        ));
        assert_eq!((s.editor.log.len(), s.editor.bytes), (before.0 + 1, bytes));
    }
    replay(&s);
    passed::check(|| {});
}
