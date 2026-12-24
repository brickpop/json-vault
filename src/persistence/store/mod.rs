//! Private Linux proof. The client owns the pinned submission and secrets.
//! The store sees a complete opaque image and public comparison evidence.
use crate::{
    Database, DbSchema, Limits, Revision, View,
    bytes::MemoryFiles,
    client::{self, VerifiedBase},
    serialization,
};
use std::{cell::Cell, sync::Arc};
use zeroize::Zeroizing;
pub(crate) mod control;
mod snapshot;
pub(crate) use crate::local_git::trial::with_git;
pub(crate) use snapshot::with_snapshot;
mod error;
use Error::*;
pub(crate) use error::{Error, PublishError};
type Result<T> = std::result::Result<T, Error>;
pub(crate) type Id = [u8; 16];
pub(crate) type Hash = [u8; 32];
pub(crate) fn random() -> Result<Id> {
    let mut id = [0; 16];
    getrandom::fill(&mut id).map_err(|_| RandomUnavailable)?;
    Ok(id)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Condition {
    Attempt(Id),
    Commit(Hash),
}
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Identity {
    pub scope: Id,
    pub vault: Id,
    pub binding: String,
    pub slot: String,
}
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Head {
    pub identity: Identity,
    pub condition: Condition,
    pub fingerprint: Hash,
    pub parent: Option<Hash>,
}
impl Head {
    pub fn fingerprint(&self) -> Hash {
        self.fingerprint
    }
    fn successor_parent(&self) -> Hash {
        match self.condition {
            Condition::Commit(id) => id,
            Condition::Attempt(_) => self.fingerprint,
        }
    }
}
#[derive(Clone)]
pub(crate) struct Image {
    pub files: Arc<MemoryFiles>,
    pub parent: Option<Hash>,
}
impl Image {
    pub fn fingerprint(&self) -> Hash {
        client::fingerprint(&self.files.manifest)
    }
}
pub(crate) struct Current {
    pub condition: Condition,
    pub image: Image,
    pub repository: String,
}
impl Current {
    fn source(&self) -> client::Source<'_> {
        client::Source {
            files: &self.image.files,
            repository: Some(&self.repository),
            parent: self
                .image
                .parent
                .map_or(client::Parent::Genesis, client::Parent::Evidence),
        }
    }
    // Always authenticate first, even if a different condition appears current.
    fn compare(&self, expected: &Head) -> Result<()> {
        if self.condition != expected.condition {
            return Err(Conflict);
        }
        if self.image.parent != expected.parent || self.image.fingerprint() != expected.fingerprint
        {
            return Err(Damaged);
        }
        Ok(())
    }
}
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Proof {
    Attempt(Id),
    Encoded(Vec<u8>),
}
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Evidence {
    pub prior: Option<Head>,
    pub target: Head,
    pub proof: Proof,
    pub operation: Id,
}
#[derive(Clone, PartialEq, Eq)]
struct Record {
    evidence: Evidence,
    revision: Revision,
}
#[derive(Clone)]
pub(crate) struct Receipt {
    retained: Arc<Record>,
    returned: Record,
}
impl Receipt {
    pub fn target(&self) -> Head {
        self.retained.evidence.target.clone()
    }
    fn checked(&self) -> Result<&Record> {
        if self.returned != *self.retained {
            return Err(Damaged);
        }
        Ok(&self.retained)
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Publisher {
    Unknown,
    Stopped,
}
#[derive(PartialEq, Eq)]
pub(crate) enum Resolution {
    Confirmed(Head),
    Unchanged,
    Unresolved,
}
pub(crate) trait Store: Sync {
    type Write: Send;
    fn scope(&self) -> Id;
    fn events(&self) -> &Arc<control::Events>;
    fn validate(&self, evidence: &Evidence, write: Option<(&Self::Write, &Image)>) -> Result<()>;
    fn select(&self) -> Result<Option<Current>>;
    fn select_for_edit(&self) -> Result<Option<Current>> {
        self.select()
    }
    fn plan(
        &self,
        operation: Id,
        identity: &Identity,
        prior: Option<&Head>,
        image: &Image,
    ) -> Result<(Self::Write, Condition, Proof)>;
    fn check(&self, verify: impl FnOnce(&Current) -> Result<()>) -> Result<()>;
    fn publish(
        &self,
        write: Self::Write,
        verify: impl FnOnce(&Current) -> Result<()>,
    ) -> std::result::Result<(), PublishError>;
    fn resolve(
        &self,
        record: &Evidence,
        verify: impl FnOnce(&Current) -> Result<()>,
    ) -> Result<Resolution>;
}
pub(crate) struct Base<'a, S> {
    store: &'a S,
    head: Head,
    verified: VerifiedBase,
}
pub(crate) struct Plan<'a, S: Store> {
    store: &'a S,
    write: S::Write,
    base: Option<&'a VerifiedBase>,
    image: Image,
    receipt: Receipt,
    approved: Cell<bool>,
}
fn schema_id(schema: &DbSchema) -> String {
    serialization::fingerprint(schema._version, schema.models.iter())
}
fn preflight<S: Store>(
    store: &S,
    head: &Head,
    password: &str,
    schema: &DbSchema,
    limits: Limits,
) -> Result<()> {
    limits.validate().map_err(|_| InvalidLimits)?;
    client::credential(password)?;
    if store.scope() != head.identity.scope || schema_id(schema) != head.identity.binding {
        return Err(Binding);
    }
    Ok(())
}
fn freeze<'a, S: Store>(
    store: &'a S,
    identity: Identity,
    base: Option<(&'a VerifiedBase, &Head)>,
    revision: Revision,
    files: MemoryFiles,
) -> Result<Plan<'a, S>> {
    let prior = base.map(|(_, h)| h);
    let image = Image {
        files: Arc::new(files),
        parent: prior.map(Head::successor_parent),
    };
    let fingerprint = image.fingerprint();
    let operation = random()?;
    let (write, condition, mut proof) = store.plan(operation, &identity, prior, &image)?;
    if let Some(change) = control::CHANGE.take() {
        change(&mut proof);
    }
    let target = Head {
        identity,
        condition,
        fingerprint,
        parent: image.parent,
    };
    let returned = Record {
        evidence: Evidence {
            prior: prior.cloned(),
            target,
            proof,
            operation,
        },
        revision,
    };
    store.validate(&returned.evidence, Some((&write, &image)))?;
    let receipt = Receipt {
        retained: Arc::new(returned.clone()),
        returned,
    };
    Ok(Plan {
        store,
        write,
        base: base.map(|(b, _)| b),
        receipt,
        image,
        approved: Cell::new(false),
    })
}
pub(crate) fn create<'a, S: Store>(
    store: &'a S,
    view: &View,
    password: String,
    approve: impl Fn(&str, &str) -> bool,
) -> Result<Plan<'a, S>> {
    let revision = view.revision();
    let keys = client::Genesis::new(password)?;
    let identity = Identity {
        scope: store.scope(),
        vault: keys.id(),
        binding: serialization::binding(&view.0),
        slot: keys.slot_digest(),
    };
    let files = keys.encode(view, approve)?.into_files();
    freeze(store, identity, None, revision, files)
}
pub(crate) fn open<'a, S: Store>(
    store: &'a S,
    head: &Head,
    password: String,
    schema: DbSchema,
    limits: Limits,
) -> Result<(Database, Base<'a, S>)> {
    let (db, verified) = read_verified(
        store,
        head,
        password,
        schema,
        limits,
        Store::select_for_edit,
    )?;
    Ok((
        db,
        Base {
            store,
            verified,
            head: head.clone(),
        },
    ))
}

fn inspect<S: Store>(
    store: &S,
    head: &Head,
    password: String,
    schema: DbSchema,
    limits: Limits,
) -> Result<View> {
    let (db, _) = read_verified(store, head, password, schema, limits, Store::select)?;
    Ok(db.view())
}

fn read_verified<S: Store>(
    store: &S,
    head: &Head,
    password: String,
    schema: DbSchema,
    limits: Limits,
    select: impl FnOnce(&S) -> Result<Option<Current>>,
) -> Result<(Database, VerifiedBase)> {
    let password = Zeroizing::new(password);
    preflight(store, head, &password, &schema, limits)?;
    let current = select(store)?.ok_or(Damaged)?;
    let auth = client::authenticate(
        head.identity.vault,
        password,
        schema,
        limits,
        current.source(),
        Some(&head.identity.slot),
    )?;
    current.compare(head)?;
    Ok(auth.into_open())
}
impl<S: Store> Base<'_, S> {
    pub fn prepare_save(
        &self,
        revision: Revision,
        approve: impl Fn(&str, &str) -> bool,
    ) -> Result<Option<Plan<'_, S>>> {
        let Some(candidate) =
            self.verified
                .encode(revision.clone(), self.head.successor_parent(), approve)?
        else {
            self.store.check(|current| {
                self.verified.verify_current(current.source())?;
                current.compare(&self.head)
            })?;
            return Ok(None);
        };
        freeze(
            self.store,
            self.head.identity.clone(),
            Some((&self.verified, &self.head)),
            revision,
            candidate.into_files(),
        )
        .map(Some)
    }
}
impl<S: Store> Plan<'_, S> {
    pub fn vault_id(&self) -> Id {
        self.receipt.retained.evidence.target.identity.vault
    }
    pub fn receipt(&self) -> Receipt {
        self.receipt.clone()
    }
    pub fn check_submission(
        &self,
        store: &S,
        vault: Id,
        schema: &DbSchema,
        prior: Option<&Head>,
        submitted: &View,
    ) -> Result<()> {
        self.approved.set(false);
        let r = self.receipt.checked()?;
        let id = &r.evidence.target.identity;
        if !std::ptr::eq(store, self.store)
            || store.scope() != id.scope
            || id.vault != vault
            || id.binding != schema_id(schema)
            || r.evidence.prior.as_ref() != prior
            || r.revision != submitted.revision()
            || r.evidence.target.fingerprint != self.image.fingerprint()
            || r.evidence.target.parent != prior.map(Head::successor_parent)
        {
            return Err(Binding);
        }
        self.store
            .validate(&r.evidence, Some((&self.write, &self.image)))?;
        self.approved.set(true);
        Ok(())
    }
    pub fn publish(self) -> std::result::Result<Head, PublishError> {
        if !self.approved.get() {
            return Err(Binding.into());
        }
        let record = &self.receipt.checked()?.evidence;
        self.store
            .validate(record, Some((&self.write, &self.image)))?;
        self.store.publish(self.write, |current| {
            self.base.ok_or(Damaged)?.verify_current(current.source())?;
            current.compare(record.prior.as_ref().ok_or(Damaged)?)
        })?;
        Ok(record.target.clone())
    }
}
pub(crate) fn resolve<S: Store>(
    store: &S,
    pending: &Receipt,
    password: String,
    schema: DbSchema,
    limits: Limits,
    publisher: Publisher,
) -> Result<Resolution> {
    let password = Zeroizing::new(password);
    let record = &pending.checked()?.evidence;
    let target = &record.target;
    preflight(store, target, &password, &schema, limits)?;
    store.validate(record, None)?;
    if publisher != Publisher::Stopped {
        return Ok(Resolution::Unresolved);
    }
    store.resolve(record, |current| {
        client::authenticate(
            target.identity.vault,
            password,
            schema,
            limits,
            current.source(),
            Some(&target.identity.slot),
        )?;
        let expected = if current.condition == target.condition {
            target
        } else {
            record.prior.as_ref().ok_or(Damaged)?
        };
        current.compare(expected)
    })
}

mod tests;
