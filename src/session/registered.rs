use super::*;
use crate::store::{
    self, Client, ClientError, Head, Observation, Plan, Prepared, Retained, Store, VerifiedBase,
};

/// Borrows the original client until this session ends. Drafts are volatile.
pub struct Registered<'a, S: Store> {
    store: &'a S,
    client: &'a mut Client,
    base: VerifiedBase,
    operation: Option<Operation<S>>,
}
struct Operation<S: Store> {
    target: Head,
    plan: Option<Plan<S>>,
    retained: Retained<S>,
    verified: Option<(Snapshot, Box<VerifiedBase>)>,
}
impl From<ClientError> for SessionError {
    fn from(e: ClientError) -> Self {
        Self::Store(e)
    }
}
impl Session {
    /// Authenticate this exact head before accepting edits.
    pub fn open_store<'a, S: Store>(
        store: &'a S,
        client: &'a mut Client,
        head: &Head,
        schema: DbSchema,
        limits: Limits,
    ) -> Result<Session<Registered<'a, S>>, SessionError> {
        let (saved, base) = client.open_ready(store, head, schema, limits)?;
        Ok(Session::start(
            saved,
            Registered {
                store,
                client,
                base,
                operation: None,
            },
        ))
    }
}
impl<S: Store> Session<Registered<'_, S>> {
    /// Last locally installed head. Another writer may already have advanced it.
    pub fn confirmed_head(&self) -> Head {
        self.binding
            .base
            .prior()
            .expect("authenticated base")
            .clone()
    }
    pub fn target(&self, id: SaveId) -> Result<Head, SessionError> {
        match &self.editor.save {
            Save::Active(a) if a.target.id == id => {
                Ok(self.binding.operation.as_ref().unwrap().target.clone())
            }
            Save::Idle(Some((last, _))) if *last == id => Err(Busy),
            _ => Err(Binding),
        }
    }
    pub fn prepare_store_save(
        &mut self,
        revision: Revision,
        approve: impl Fn(&str, &str) -> bool,
    ) -> Result<Option<SaveId>, SessionError> {
        let Some(a) = self.freeze(revision)? else {
            return Ok(None);
        };
        let b = &mut self.binding;
        let submitted = View(a.target.rows.clone());
        let Prepared::Change { plan, receipt } =
            b.client
                .prepare(b.store, &b.base, submitted.revision(), &submitted, approve)?
        else {
            return Err(ClientError::Binding.into());
        };
        let target = receipt.target();
        let retained = b
            .client
            .retain_attempt(b.store, receipt, &b.base, &submitted)?;
        #[cfg(test)]
        self.controls.check(Stop::BeforePrepare)?;
        b.operation = Some(Operation {
            plan: Some(plan),
            target,
            retained,
            verified: None,
        });
        self.install(a)
    }
}
impl<S: Store> Destination for Registered<'_, S> {
    fn publish(&mut self, a: &mut Attempt) -> Result<(), SessionError> {
        if !self.base.matches(self.store) {
            return Err(ClientError::Binding.into());
        }
        let op = self.operation.as_mut().unwrap();
        op.retained.mark_dispatch_possible()?;
        a.phase = Phase::Pending;
        let plan = op.plan.take().unwrap();
        let result = self
            .client
            .publish(self.store, plan, &mut op.retained)
            .map_err(SessionError::from);
        if op.retained.closed_before_dispatch() {
            a.phase = Phase::Recorded(Err(result.err().unwrap_or(Binding)));
            return Ok(());
        }
        result
    }
    fn observe(&mut self, a: &Attempt) -> Settlement {
        let op = self.operation.as_mut().unwrap();
        let rows = &a.target.rows;
        match self
            .client
            .observe_verified(self.store, &mut op.retained, rows.schema(), rows.limits)
        {
            Ok(Observation::Confirmed(saved, base)) => {
                op.verified = Some((saved, base));
                Settlement::Confirmed
            }
            Ok(Observation::Unchanged) => Settlement::Unchanged,
            _ => Settlement::Unresolved,
        }
    }
    fn stage(
        &self,
        editor: &Editor,
        _: &Attempt,
        log: &[Batch],
        bytes: usize,
    ) -> Result<(Snapshot, Snapshot), SessionError> {
        let (saved, _) = self
            .operation
            .as_ref()
            .unwrap()
            .verified
            .as_ref()
            .ok_or(HandoverIncomplete)?;
        let live = if log.is_empty() {
            saved.clone()
        } else {
            crate::journal::replay(saved, log.iter(), bytes).map_err(|_| HandoverIncomplete)?
        };
        store::identical(&View(live.clone()), &View(editor.live.clone()))
            .map_err(|_| HandoverIncomplete)?;
        Ok((saved.clone(), live))
    }
    fn promote(&mut self) -> Result<(), SessionError> {
        let op = self.operation.as_mut().unwrap();
        let (_, next) = op.verified.as_mut().ok_or(HandoverIncomplete)?;
        op.retained
            .consume_confirmation()
            .map_err(|_| HandoverIncomplete)?;
        std::mem::swap(&mut self.base, next.as_mut());
        Ok(())
    }
    fn retire(&mut self) {
        drop(self.operation.take())
    }
}
