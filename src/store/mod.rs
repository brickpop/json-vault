//! Guarded encrypted storage for synthetic local Linux data.
//! Retain one attempt before publication. Only verified settlement can promote it.
mod adapter;
use crate::{Database, DbSchema, Limits, Revision, View, client, serialization};
pub use adapter::*;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use zeroize::Zeroizing;
type Id = [u8; 16];
type Hash = [u8; 32];
type Result<T, E = ClientError> = std::result::Result<T, E>;
mod publication;
pub use publication::*;
#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ClientError {
    InvalidLimits,
    InvalidCredential,
    Unsupported,
    Binding,
    LimitExceeded,
    UnlockFailed,
    Damaged,
    RandomUnavailable,
    Stale,
    DisclosureDenied,
    Conflict,
    Busy,
    Io,
    UnsupportedStorage,
    Unknown,
}
use ClientError::*;
impl From<Failure> for ClientError {
    fn from(e: Failure) -> Self {
        match e {
            Failure::InvalidLimits => Self::InvalidLimits,
            Failure::InvalidCredential => Self::InvalidCredential,
            Failure::Unsupported => Self::Unsupported,
            Failure::Binding => Self::Binding,
            Failure::LimitExceeded => Self::LimitExceeded,
            Failure::UnlockFailed => Self::UnlockFailed,
            Failure::Damaged => Self::Damaged,
            Failure::RandomUnavailable => Self::RandomUnavailable,
            Failure::Stale => Self::Stale,
            Failure::DisclosureDenied => Self::DisclosureDenied,
        }
    }
}
use client::Failure;
impl From<StoreError> for ClientError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::Busy => Busy,
            StoreError::Conflict => Conflict,
            StoreError::UnsupportedStorage => UnsupportedStorage,
            StoreError::Binding => Binding,
            StoreError::Damaged => Damaged,
            StoreError::LimitExceeded => LimitExceeded,
            StoreError::Io => Io,
            StoreError::RandomUnavailable => RandomUnavailable,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Head {
    scope: Id,
    vault: Id,
    schema: String,
    slot: String,
    position: Position,
    parent: Option<Hash>,
    fingerprint: Hash,
}
impl std::fmt::Debug for Head {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Head(..)")
    }
}
impl Head {
    pub fn vault_id(&self) -> Id {
        self.vault
    }
    pub fn fingerprint(&self) -> Hash {
        self.fingerprint
    }
    fn successor(&self) -> Hash {
        match self.position {
            Position::Commit(id) => id,
            Position::Snapshot(_) => self.fingerprint,
        }
    }
}
pub struct Client {
    password: Zeroizing<String>,
    pending: Arc<AtomicBool>,
}
/// Only a client can convert an observation into a verified base.
///
/// ```
/// use json_vault::store::*;
/// fn checked(c:&Client,s:&impl Store)->Result<VerifiedBase,ClientError>{c.trusted_absence(s)}
/// ```
/// ```compile_fail
/// use json_vault::store::*;
/// fn forged(c:&Client, bytes:std::sync::Arc<Payload>){
/// let raw = Selection::<Position>::absent([0;16]);
/// let _:VerifiedBase=raw;
/// }
/// ```
/// ```compile_fail
/// use json_vault::store::*;
/// fn forged(c:&Client, bytes:std::sync::Arc<Payload>){
/// let raw = Selection::<Position>::absent([0;16]);
/// let _=c.trusted_absence(&raw);
/// }
/// ```
/// ```compile_fail
/// use json_vault::store::*;
/// fn forged(c:&Client, bytes:std::sync::Arc<Payload>){
/// let raw = Selection::present([0;16],Position::Snapshot([0;16]),[0;16],None,bytes);
/// let _:VerifiedBase=raw;
/// }
/// ```
/// ```compile_fail
/// use json_vault::store::*;
/// fn forged(c:&Client, bytes:std::sync::Arc<Payload>){
/// let raw = Selection::present([0;16],Position::Snapshot([0;16]),[0;16],None,bytes);
/// let _=c.trusted_absence(&raw);
/// }
/// ```
pub struct VerifiedBase {
    registration: Arc<()>,
    owner: Arc<AtomicBool>,
    scope: Id,
    opened: Option<(Head, Box<client::VerifiedBase>)>,
}
impl VerifiedBase {
    pub(crate) fn matches(&self, store: &impl Store) -> bool {
        registered(store, &self.registration, self.scope)
    }
    pub(crate) fn prior(&self) -> Option<&Head> {
        self.opened.as_ref().map(|(h, _)| h)
    }
    fn expected(&self) -> ExpectedCurrent {
        ExpectedCurrent {
            scope: self.scope,
            prior: self.prior().map(|h| h.position),
            parent: self.prior().map(Head::successor),
        }
    }
}

pub enum Prepared<S: Store> {
    NoChange(View),
    Change { plan: Plan<S>, receipt: Receipt<S> },
}
struct Record {
    registration: Arc<()>,
    owner: Arc<AtomicBool>,
    attempt: Attempt,
    prior: Option<Head>,
    target: Head,
    submitted: View,
}
pub struct Plan<S: Store> {
    record: Arc<Record>,
    raw: S::Plan,
}
pub struct Receipt<S: Store> {
    record: Arc<Record>,
    raw: S::Receipt,
}
impl<S: Store> Receipt<S> {
    pub fn target(&self) -> Head {
        self.record.target.clone()
    }
}

fn require(ok: bool) -> Result<()> {
    if ok { Ok(()) } else { Err(Binding) }
}

// A scope can survive a fresh registration. Both identities must still match.
fn registered(store: &impl Store, registration: &Arc<()>, scope: Id) -> bool {
    Arc::ptr_eq(registration, &store.registration().0) && store.scope() == scope
}

fn guarded<S: Store, R>(
    store: &S,
    registration: &Arc<()>,
    scope: Id,
    run: impl FnOnce(&mut S::Guard<'_>) -> Result<R>,
) -> Result<R> {
    let check = || require(registered(store, registration, scope));
    check()?;
    let result = store.with_exclusive(|guard| {
        check()?;
        let result = run(guard);
        check()?;
        result
    });
    check()?;
    result?
}

impl Client {
    pub fn new(password: String) -> Result<Self> {
        let password = Zeroizing::new(password);
        client::credential(&password)?;
        Ok(Self {
            password,
            pending: Arc::default(),
        })
    }
    fn ready(&self) -> Result<()> {
        if self.pending.load(Ordering::Acquire) {
            Err(Busy)
        } else {
            Ok(())
        }
    }
    pub fn trusted_absence<S: Store>(&self, store: &S) -> Result<VerifiedBase> {
        self.ready()?;
        let registration = store.registration().0.clone();
        let scope = store.scope();
        guarded(store, &registration, scope, |guard| {
            let selection = guard.select()?;
            check_absence(scope, &selection)?;
            Ok(VerifiedBase {
                registration: registration.clone(),
                owner: self.pending.clone(),
                scope,
                opened: None,
            })
        })
    }

    pub fn open<S: Store>(
        &self,
        store: &S,
        head: &Head,
        schema: DbSchema,
        limits: Limits,
    ) -> Result<(Database, VerifiedBase)> {
        let registration = store.registration().0.clone();
        guarded(store, &registration, head.scope, |guard| {
            let selected = guard.select()?;
            let verified = self.authenticate(&selected, head, schema, limits)?;
            Ok(self.opened(verified, head, &registration))
        })
    }

    fn opened(
        &self,
        verified: client::Authenticated<'_>,
        head: &Head,
        registration: &Arc<()>,
    ) -> (Database, VerifiedBase) {
        let (db, base) = verified.into_open();
        (
            db,
            VerifiedBase {
                registration: registration.clone(),
                owner: self.pending.clone(),
                scope: head.scope,
                opened: Some((head.clone(), Box::new(base))),
            },
        )
    }

    pub(crate) fn open_ready(
        &self,
        store: &impl Store,
        head: &Head,
        schema: DbSchema,
        limits: Limits,
    ) -> Result<(crate::Snapshot, VerifiedBase)> {
        self.ready()?;
        let (db, base) = self.open(store, head, schema, limits)?;
        Ok((db.0.base.clone(), base))
    }

    fn authenticate<'a, C: Copy + Into<Position>>(
        &self,
        selected: &'a Selection<C>,
        head: &Head,
        schema: DbSchema,
        limits: Limits,
    ) -> Result<client::Authenticated<'a>> {
        require(
            head.scope == selected.scope()
                && head.schema == serialization::fingerprint(schema._version, schema.models.iter()),
        )?;
        let Selection::Present(p) = selected else {
            return Err(Conflict);
        };
        require(p.vault == head.vault)?;
        let auth = client::authenticate(
            head.vault,
            self.password.clone(),
            schema,
            limits,
            client::Source {
                files: &p.bytes.0,
                parent: p
                    .parent
                    .map_or(client::Parent::Genesis, client::Parent::Evidence),
                repository: None,
            },
            Some(&head.slot),
        )?;
        if p.condition.into() != head.position {
            return Err(Conflict);
        }
        if p.parent != head.parent || p.bytes.fingerprint() != head.fingerprint {
            return Err(Damaged);
        }
        Ok(auth)
    }

    /// Submit exactly this view, including an intentionally older snapshot.
    /// A matching revision from another database is rejected. NoChange refers
    /// only to this authenticated pin and never clears newer edits.
    pub fn prepare<S: Store>(
        &self,
        store: &S,
        base: &VerifiedBase,
        revision: Revision,
        submitted: &View,
        approve: impl Fn(&str, &str) -> bool,
    ) -> Result<Prepared<S>> {
        self.ready()?;
        require(
            registered(store, &base.registration, base.scope)
                && Arc::ptr_eq(&self.pending, &base.owner),
        )?;
        if submitted.revision() != revision {
            return Err(Stale);
        }
        let (vault, slot, candidate) = if let Some((head, codec)) = &base.opened {
            (
                head.vault,
                head.slot.clone(),
                codec.encode_view(submitted, head.successor(), approve)?,
            )
        } else {
            let keys = client::Genesis::new(self.password.to_string())?;
            (
                keys.id(),
                keys.slot_digest(),
                Some(keys.encode(submitted, approve)?),
            )
        };
        self.ready()?;
        guarded(store, &base.registration, base.scope, |guard| {
            let selected = guard.select()?;
            #[cfg(all(test, feature = "local-git"))]
            let selected = controls::inspect(controls::Event::Prepare, &selected);
            if let Some(head) = base.prior() {
                let current =
                    self.authenticate(&selected, head, submitted.0.schema(), submitted.0.limits)?;
                if candidate.is_none() {
                    return Ok(Prepared::NoChange(current.into_view()));
                }
            } else {
                check_absence(base.scope, &selected)?;
            }
            let bytes = Arc::new(Payload(candidate.ok_or(Binding)?.into_files()));
            let expected = base.expected();
            let mut operation = [0; 16];
            getrandom::fill(&mut operation).map_err(|_| RandomUnavailable)?;
            let binding = adapter::Binding {
                expected,
                vault,
                operation,
                fingerprint: bytes.fingerprint(),
            };
            #[cfg(all(test, feature = "local-git"))]
            controls::preparing(&bytes);
            require(registered(store, &base.registration, base.scope))?;
            let (plan, receipt) = guard.prepare(
                OpaqueCandidate {
                    binding: binding.clone(),
                    payload: bytes,
                },
                expected,
            )?;
            let attempt = plan.attempt().clone();
            require(
                attempt.binding == binding
                    && receipt.attempt() == &attempt
                    && Some(attempt.position()) != expected.prior,
            )?;
            let target = Head {
                scope: base.scope,
                vault,
                schema: serialization::binding(&submitted.0),
                slot,
                position: attempt.position(),
                parent: expected.parent,
                fingerprint: binding.fingerprint,
            };
            let record = Arc::new(Record {
                registration: base.registration.clone(),
                owner: self.pending.clone(),
                attempt,
                prior: base.prior().cloned(),
                target,
                submitted: View(submitted.0.clone()),
            });
            Ok(Prepared::Change {
                plan: Plan {
                    record: record.clone(),
                    raw: plan,
                },
                receipt: Receipt {
                    record,
                    raw: receipt,
                },
            })
        })
    }
}

fn check_absence<C>(scope: Id, selection: &Selection<C>) -> Result<()> {
    require(selection.scope() == scope)?;
    if matches!(selection, Selection::TrustedAbsence(_)) {
        Ok(())
    } else {
        Err(Conflict)
    }
}

#[cfg(all(test, feature = "local-git"))]
mod controls;
#[cfg(all(test, feature = "local-git"))]
pub(crate) use controls::{with_git, with_snapshot};

pub(crate) fn identical(a: &View, b: &View) -> Result<()> {
    if serialization::binding(&a.0) != serialization::binding(&b.0)
        || !a.0.tables.keys().eq(b.0.tables.keys())
        || !client::equal(&a.0, &b.0)
    {
        return Err(Damaged);
    }
    Ok(())
}
