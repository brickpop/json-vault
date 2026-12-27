use super::*;

/// Describes the observation. Constructing a label cannot authorize promotion.
/// Only the client can mark the retained attempt as confirmed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerifiedResolution {
    Confirmed,
    Unchanged,
    Unresolved,
}

pub(crate) enum Observation {
    Confirmed(crate::Snapshot, Box<VerifiedBase>),
    Unchanged,
    Unresolved,
}

#[derive(PartialEq)]
enum Check {
    Unchecked,
    Passed,
    Invalid,
}

#[derive(PartialEq)]
enum Phase {
    Retained,
    Armed,
    Running,
    Stopped,
    Confirmed,
    Closed,
}

/// The caller keeps this value even when it discards the entire publish reply.
/// Dropping a possibly dispatched attempt leaves this client blocked.
pub struct Retained<S: Store> {
    receipt: Receipt<S>,
    phase: Phase,
    check: Check,
}
impl<S: Store> Retained<S> {
    pub fn mark_dispatch_possible(&mut self) -> Result<()> {
        require(self.phase == Phase::Retained)?;
        self.phase = Phase::Armed;
        Ok(())
    }
    pub(crate) fn closed_before_dispatch(&self) -> bool {
        self.phase == Phase::Closed
    }
    fn close(&mut self) {
        self.phase = Phase::Closed;
        self.receipt.record.owner.store(false, Ordering::Release);
    }
    pub fn promote_submitted_once(&mut self) -> Result<Head> {
        self.consume_confirmation()?;
        Ok(self.receipt.target())
    }
    pub(crate) fn consume_confirmation(&mut self) -> Result<()> {
        require(self.phase == Phase::Confirmed)?;
        #[cfg(all(test, feature = "local-git"))]
        controls::session::PROMOTIONS.set(controls::session::PROMOTIONS.get() + 1);
        self.close();
        Ok(())
    }
}
impl<S: Store> Drop for Retained<S> {
    fn drop(&mut self) {
        if self.phase == Phase::Retained {
            self.close();
        }
    }
}

impl Record {
    fn verify_prior<C: Copy + Into<Position>>(
        &self,
        client: &Client,
        selection: &Selection<C>,
    ) -> Result<()> {
        match &self.prior {
            None => check_absence(self.target.scope, selection),
            Some(head) => client
                .authenticate(
                    selection,
                    head,
                    self.submitted.0.schema(),
                    self.submitted.0.limits,
                )
                .map(drop),
        }
    }
}

impl Client {
    pub fn retain_attempt<S: Store>(
        &self,
        store: &S,
        receipt: Receipt<S>,
        base: &VerifiedBase,
        submitted: &View,
    ) -> Result<Retained<S>> {
        let record = &receipt.record;
        require(
            Arc::ptr_eq(&self.pending, &record.owner)
                && Arc::ptr_eq(&self.pending, &base.owner)
                && Arc::ptr_eq(&record.registration, &base.registration)
                && registered(store, &record.registration, base.scope)
                && record.prior.as_ref() == base.prior()
                && record.attempt.expected() == base.expected()
                && receipt.raw.attempt() == &record.attempt
                && Arc::ptr_eq(&record.submitted.0, &submitted.0),
        )?;
        self.pending
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| Busy)?;
        Ok(Retained {
            receipt,
            phase: Phase::Retained,
            check: Check::Unchecked,
        })
    }

    /// The return value reports dispatch only. Use resolve_and_verify even
    /// after a successful return. A plan is consumed at most once.
    pub fn publish<S: Store>(
        &self,
        store: &S,
        plan: Plan<S>,
        pending: &mut Retained<S>,
    ) -> Result<()> {
        let r = &pending.receipt.record;
        require(
            pending.phase == Phase::Armed
                && Arc::ptr_eq(r, &plan.record)
                && Arc::ptr_eq(&self.pending, &r.owner)
                && registered(store, &r.registration, r.target.scope)
                && plan.raw.attempt() == &r.attempt
                && pending.receipt.raw.attempt() == &r.attempt,
        )?;
        let matches = || registered(store, &r.registration, r.target.scope);
        let result = store.with_exclusive(|guard| {
            require(matches())?;
            let selected = guard.select()?;
            #[cfg(all(test, feature = "local-git"))]
            let selected = controls::inspect(controls::Event::Preflight, &selected);
            r.verify_prior(self, &selected)?;
            drop(selected);
            require(matches())?;
            pending.phase = Phase::Running;
            let mut verify = |current: &Selection<S::Condition>| {
                let first = pending.check == Check::Unchecked;
                pending.check = Check::Invalid;
                require(first && matches())?;
                #[cfg(all(test, feature = "local-git"))]
                let current = &controls::inspect(controls::Event::Final, current);
                r.verify_prior(self, current)?;
                require(matches())?;
                pending.check = Check::Passed;
                Ok(CurrentCheck(()))
            };
            #[cfg(all(test, feature = "local-git"))]
            controls::event(controls::Event::Dispatch);
            let reply = guard.publish(plan.raw, r.attempt.expected(), &mut verify);
            #[cfg(all(test, feature = "local-git"))]
            if reply.is_ok() {
                controls::event(controls::Event::Returned);
            }
            match reply {
                Ok(PublishReply::Switched(raw))
                    if raw.attempt() == &r.attempt
                        && pending.check == Check::Passed
                        && matches() =>
                {
                    Ok(())
                }
                _ => Err(Unknown),
            }
        });
        if pending.phase == Phase::Running {
            pending.phase = Phase::Stopped;
            if !matches() {
                return Err(Unknown);
            }
        } else {
            pending.close();
        }
        result?
    }

    /// Read and authenticate the installed package under fresh exclusion.
    /// No publication is retried and an unverified outcome cannot promote.
    pub fn resolve_and_verify<S: Store>(
        &self,
        store: &S,
        pending: &mut Retained<S>,
        schema: DbSchema,
        limits: Limits,
    ) -> Result<VerifiedResolution> {
        Ok(
            match self.observe_verified(store, pending, schema, limits)? {
                Observation::Confirmed(..) => VerifiedResolution::Confirmed,
                Observation::Unchanged => VerifiedResolution::Unchanged,
                Observation::Unresolved => VerifiedResolution::Unresolved,
            },
        )
    }

    pub(crate) fn observe_verified<S: Store>(
        &self,
        store: &S,
        pending: &mut Retained<S>,
        schema: DbSchema,
        limits: Limits,
    ) -> Result<Observation> {
        use Observation::*;
        let r = &pending.receipt.record;
        require(Arc::ptr_eq(&self.pending, &r.owner))?;
        if pending.phase != Phase::Stopped
            || !registered(store, &r.registration, r.target.scope)
            || pending.receipt.raw.attempt() != &r.attempt
        {
            return Ok(Unresolved);
        }
        let result = guarded(store, &r.registration, r.target.scope, |guard| {
            let selected = guard.observe(&pending.receipt.raw)?;
            #[cfg(all(test, feature = "local-git"))]
            let selected = controls::inspect(controls::Event::Observe, &selected);
            if pending.check != Check::Passed || selected.scope() != r.target.scope {
                return Ok(Unresolved);
            }
            if let Selection::Present(p) = &selected
                && p.condition.into() == r.target.position
            {
                let verified = self.authenticate(&selected, &r.target, schema, limits)?;
                let (db, base) = self.opened(verified, &r.target, &r.registration);
                identical(&db.view(), &r.submitted)?;
                #[cfg(all(test, feature = "local-git"))]
                controls::session::VERIFIED.set(controls::session::VERIFIED.get() + 1);
                return Ok(Confirmed(db.0.base.clone(), Box::new(base)));
            }
            if let Some(head) = &r.prior {
                self.authenticate(&selected, head, schema, limits)?;
            } else {
                check_absence(r.target.scope, &selected)?;
            }
            Ok::<_, ClientError>(Unchanged)
        });
        let outcome = result.unwrap_or(Unresolved);
        match outcome {
            Confirmed(..) => pending.phase = Phase::Confirmed,
            Unchanged => pending.close(),
            Unresolved => {}
        }
        Ok(outcome)
    }
}
