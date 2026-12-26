use super::facade::*;
use std::sync::{Arc, Mutex, MutexGuard};

/// One installation, with no disk or network persistence.
pub struct SnapshotStore {
    registration: Registration,
    scope: [u8; 16],
    current: Arc<Mutex<Option<Write>>>,
}
impl SnapshotStore {
    pub fn new() -> Result<Self, StoreError> {
        let mut scope = [0; 16];
        getrandom::fill(&mut scope).map_err(|_| StoreError::RandomUnavailable)?;
        Ok(Self {
            scope,
            registration: Registration::default(),
            current: Arc::default(),
        })
    }
}
pub struct Write {
    proof: Attempt,
    payload: Arc<Payload>,
    prepared: std::sync::Weak<Payload>,
    parent: Option<[u8; 32]>,
}
impl Bound for Write {
    fn attempt(&self) -> &Attempt {
        &self.proof
    }
}
pub struct Guard<'a> {
    scope: [u8; 16],
    current: MutexGuard<'a, Option<Write>>,
}
impl Store for SnapshotStore {
    type Condition = Position;
    type Plan = Write;
    type Receipt = Attempt;
    type Guard<'a> = Guard<'a>;
    fn registration(&self) -> &Registration {
        &self.registration
    }
    fn scope(&self) -> [u8; 16] {
        self.scope
    }
    fn with_exclusive<R>(&self, f: impl FnOnce(&mut Guard<'_>) -> R) -> Result<R, StoreError> {
        let current = self.current.try_lock().map_err(|_| StoreError::Busy)?;
        Ok(f(&mut Guard {
            scope: self.scope,
            current,
        }))
    }
}
impl Guard<'_> {
    fn check(&self, base: ExpectedCurrent) -> Result<(), StoreError> {
        let prior = self.current.as_ref();
        if self.scope != base.scope()
            || prior.map(|w| w.proof.position()) != base.prior()
            || prior.map(|w| w.payload.fingerprint()) != base.parent()
        {
            return Err(StoreError::Conflict);
        }
        Ok(())
    }
}
impl VerificationGuard for Guard<'_> {
    type Condition = Position;
    type Plan = Write;
    type Receipt = Attempt;
    fn select(&mut self) -> Result<Selection<Position>, StoreError> {
        Ok(match self.current.as_ref() {
            None => Selection::absent(self.scope),
            Some(w) => Selection::present(
                self.scope,
                w.proof.position(),
                w.proof.vault_id(),
                w.parent,
                w.payload.clone(),
            ),
        })
    }
    fn prepare(
        &mut self,
        candidate: OpaqueCandidate,
        base: ExpectedCurrent,
    ) -> Result<(Write, Attempt), StoreError> {
        self.check(base)?;
        let proof = candidate.bind(Position::Snapshot(candidate.operation()));
        if proof.expected() != base {
            return Err(StoreError::Binding);
        }
        let parent = self.current.as_ref().map(|w| w.payload.fingerprint());
        let payload = candidate.into_payload();
        Ok((
            Write {
                proof: proof.clone(),
                prepared: Arc::downgrade(&payload),
                payload,
                parent,
            },
            proof,
        ))
    }
    fn publish(
        &mut self,
        write: Write,
        base: ExpectedCurrent,
        verify: &mut Verify<'_, Position>,
    ) -> Result<PublishReply<Attempt>, PublishError> {
        use PublishError::Rejected;
        self.check(base).map_err(Rejected)?;
        // A weak pin prevents both in-place mutation and allocation reuse.
        if !write.prepared.ptr_eq(&Arc::downgrade(&write.payload))
            || write.proof.expected() != base
            || write.parent != base.parent()
        {
            return Err(Rejected(StoreError::Binding));
        }
        let receipt = write.proof.clone();
        verify(&self.select().map_err(Rejected)?).map_err(|_| Rejected(StoreError::Damaged))?;
        #[cfg(test)]
        if STOP.take() {
            return Err(PublishError::Unknown);
        }
        *self.current = Some(write);
        Ok(PublishReply::Switched(receipt))
    }
    fn observe(&mut self, _: &Attempt) -> Result<Selection<Position>, StoreError> {
        self.select()
    }
}

#[cfg(test)]
thread_local! {static STOP:std::cell::Cell<bool>=const{std::cell::Cell::new(false)};}
