//! A switchable registration over two real handles to the same installation.
use super::*;
use Point::*;
use std::cell::Cell;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Point {
    Enter,
    Select,
    PreparePlan,
    Publish,
    Verify,
    ReadReceipt,
    Exit,
}

#[derive(Default)]
struct Route {
    at: Cell<Option<Point>>,
    other: Cell<bool>,
    entries: Cell<usize>,
    calls: RefCell<Vec<(bool, Point)>>,
}
impl Route {
    fn hit(&self, p: Point) {
        if self.at.get() == Some(p) {
            self.other.set(true);
        }
    }
    fn call(&self, p: Point) {
        self.calls.borrow_mut().push((self.other.get(), p));
    }
    fn arm(&self, p: Option<Point>) {
        self.other.set(false);
        self.at.set(p);
        self.entries.set(0);
        self.calls.borrow_mut().clear();
    }
    fn expect(&self, points: &[Point]) {
        assert_eq!(
            *self.calls.borrow(),
            points.iter().map(|&p| (false, p)).collect::<Vec<_>>()
        );
        self.arm(None);
    }
}
struct Router<S> {
    first: S,
    second: S,
    route: Route,
}
struct Watch<'a, G: Store> {
    route: &'a Route,
    guard: &'a mut dyn VerificationGuard<Condition = G::Condition, Plan = G::Plan, Receipt = G::Receipt>,
}
impl<S: Store> Router<S> {
    fn current(&self) -> &S {
        if self.route.other.get() {
            &self.second
        } else {
            &self.first
        }
    }
}
impl<S: Store + 'static> Store for Router<S> {
    type Condition = S::Condition;
    type Plan = S::Plan;
    type Receipt = S::Receipt;
    type Guard<'a>
        = Watch<'a, S>
    where
        Self: 'a;
    fn registration(&self) -> &Registration {
        self.current().registration()
    }
    fn scope(&self) -> Id {
        self.current().scope()
    }
    fn with_exclusive<R>(
        &self,
        f: impl FnOnce(&mut Self::Guard<'_>) -> R,
    ) -> Result<R, StoreError> {
        self.route.entries.set(self.route.entries.get() + 1);
        self.route.hit(Enter);
        let result = self.current().with_exclusive(|guard| {
            f(&mut Watch {
                route: &self.route,
                guard,
            })
        });
        self.route.hit(Exit);
        result
    }
}
impl<G: Store> VerificationGuard for Watch<'_, G> {
    type Condition = G::Condition;
    type Plan = G::Plan;
    type Receipt = G::Receipt;
    fn select(&mut self) -> Result<Selection<Self::Condition>, StoreError> {
        self.route.call(Select);
        let r = self.guard.select();
        self.route.hit(Select);
        r
    }
    fn prepare(
        &mut self,
        c: OpaqueCandidate,
        b: ExpectedCurrent,
    ) -> Result<(Self::Plan, Self::Receipt), StoreError> {
        self.route.call(PreparePlan);
        let r = self.guard.prepare(c, b);
        self.route.hit(PreparePlan);
        r
    }
    fn publish(
        &mut self,
        p: Self::Plan,
        b: ExpectedCurrent,
        verify: &mut super::super::Verify<'_, Self::Condition>,
    ) -> Result<PublishReply<Self::Receipt>, PublishError> {
        self.route.call(Publish);
        self.guard.publish(p, b, &mut |selection| {
            self.route.hit(Verify);
            verify(selection)
        })
    }
    fn observe(&mut self, r: &Self::Receipt) -> Result<Selection<Self::Condition>, StoreError> {
        self.route.call(ReadReceipt);
        let result = self.guard.observe(r);
        self.route.hit(ReadReceipt);
        result
    }
}
fn exercise<S: Store + 'static>(first: S, second: S) {
    assert_eq!(first.scope(), second.scope());
    assert!(!Arc::ptr_eq(
        &first.registration().0,
        &second.registration().0
    ));
    let s = Router {
        first,
        second,
        route: Route::default(),
    };
    let mut prior = None;
    for _ in 0..2 {
        let c = client();
        let open = || match &prior {
            None => c.trusted_absence(&s).map(|base| {
                (
                    Database::memory(schema(), common::rows().into()).unwrap(),
                    base,
                )
            }),
            Some(h) => c.open(&s, h, schema(), Limits::default()),
        };
        let (db, base) = open().unwrap();
        let v = if prior.is_some() {
            edit(&db, 12)
        } else {
            db.view()
        };
        s.route.arm(None);
        let result = c.prepare(&s, &base, v.revision(), &v, |_, _| {
            s.route.other.set(true);
            true
        });
        assert!(s.route.other.get());
        assert_eq!(s.route.entries.get(), 0);
        s.route.expect(&[]);
        assert!(matches!(result, Err(ClientError::Binding)));
        for point in [Enter, Select, Exit] {
            s.route.arm(Some(point));
            assert!(matches!(open(), Err(ClientError::Binding)));
            s.route.expect(if point == Enter { &[] } else { &[Select] });
        }
        for point in [Enter, Select, PreparePlan, Exit] {
            s.route.arm(Some(point));
            assert!(matches!(
                c.prepare(&s, &base, v.revision(), &v, |_, _| true),
                Err(ClientError::Binding)
            ));
            s.route.expect(match point {
                Enter => &[],
                Select => &[Select],
                _ => &[Select, PreparePlan],
            });
        }
        for point in [Enter, Select] {
            let (plan, mut retained) = prepare(&c, &s, &base, &v);
            s.route.arm(Some(point));
            let result = c.publish(&s, plan, &mut retained);
            assert_eq!(result, Err(ClientError::Binding));
            s.route.expect(if point == Enter { &[] } else { &[Select] });
            assert!(c.ready().is_ok());
        }
        let (plan, mut retained) = prepare(&c, &s, &base, &v);
        let target = plan.record.target.clone();
        s.route.arm(Some(Exit));
        assert_eq!(
            c.publish(&s, plan, &mut retained),
            Err(ClientError::Unknown)
        );
        s.route.expect(&[Select, Publish]);
        for point in [Enter, ReadReceipt, Exit] {
            s.route.arm(Some(point));
            assert_eq!(
                settle(&c, &s, &mut retained),
                VerifiedResolution::Unresolved
            );
            s.route
                .expect(if point == Enter { &[] } else { &[ReadReceipt] });
            assert!(retained.promote_submitted_once().is_err());
            assert_eq!(c.ready(), Err(ClientError::Busy));
        }
        assert_eq!(settle(&c, &s, &mut retained), VerifiedResolution::Confirmed);
        s.route.expect(&[ReadReceipt]);
        assert_eq!(retained.promote_submitted_once().unwrap(), target);
        prior = Some(target);
    }
}
// A failed final check leaves a stranded attempt. Use a fresh installation per case.
fn final_check<S: Store + 'static>(first: S, second: S, existing: bool) {
    let s = Router {
        first,
        second,
        route: Route::default(),
    };
    let c = client();
    let prior = existing.then(|| genesis(&s));
    let (pin, base) = match &prior {
        Some(h) => {
            let (db, b) = open(&c, &s, h);
            (edit(&db, 12), b)
        }
        None => (
            Database::memory(schema(), common::rows().into())
                .unwrap()
                .view(),
            c.trusted_absence(&s).unwrap(),
        ),
    };
    let (plan, mut retained) = prepare(&c, &s, &base, &pin);
    s.route.arm(Some(Verify));
    assert_eq!(
        c.publish(&s, plan, &mut retained),
        Err(ClientError::Unknown)
    );
    assert!(s.route.other.get());
    s.route.expect(&[Select, Publish]);
    assert_eq!(
        settle(&c, &s, &mut retained),
        VerifiedResolution::Unresolved
    );
    assert!(retained.promote_submitted_once().is_err());
    assert_eq!(c.ready(), Err(ClientError::Busy));
    if let Some(h) = prior {
        stock(&open(&client(), &s, &h).0.view(), 3);
    } else {
        client().trusted_absence(&s).unwrap();
    }
}
#[test]
fn git_registration() {
    git_at(|s, path| exercise(git::contender(s, path), git::contender(s, path)));
    for existing in [false, true] {
        git_at(|s, path| final_check(git::contender(s, path), git::contender(s, path), existing));
    }
}
#[test]
fn snapshot_registration() {
    with_snapshot(|s| exercise(memory::contender(s), memory::contender(s)));
    for existing in [false, true] {
        with_snapshot(|s| final_check(memory::contender(s), memory::contender(s), existing));
    }
}
