//! Storage implementers handle encrypted bytes only. All methods are synchronous.
use super::{ClientError, Hash, Id};
use crate::bytes::{DATA, MANIFEST, MemoryFiles, SLOTS};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreError {
    Busy,
    Conflict,
    UnsupportedStorage,
    LimitExceeded,
    Binding,
    Damaged,
    Io,
    RandomUnavailable,
}

#[derive(Debug)]
pub enum PublishError {
    /// No switch was attempted.
    Rejected(StoreError),
    Unknown,
}
pub enum PublishReply<R> {
    Switched(R),
    RefusedBeforeDispatch,
    MayHaveSwitched,
}

/// Create one per store instance and keep it private for its entire life.
/// A fresh open can authenticate a durable head across registrations.
#[derive(Default)]
pub struct Registration(pub(super) Arc<()>);

/// Implementations must truthfully report their own storage and hold exclusion.
/// A registered installation. Change scope on replacement, even for an
/// identical restored package. Never derive it from a vault or a path.
pub trait Store {
    type Condition: Copy + Into<Position> + Send + 'static;
    type Plan: Bound + Send + 'static;
    type Receipt: Bound + Send + 'static;
    type Guard<'a>: VerificationGuard<Condition = Self::Condition, Plan = Self::Plan, Receipt = Self::Receipt>
    where
        Self: 'a;
    fn registration(&self) -> &Registration;
    fn scope(&self) -> Id;
    /// Hold uninterrupted exclusion through the closure, including all
    /// verification. No queued or delegated publisher may survive return.
    fn with_exclusive<R>(&self, f: impl FnOnce(&mut Self::Guard<'_>) -> R)
    -> Result<R, StoreError>;
}

pub type Verify<'a, C> = dyn FnMut(&Selection<C>) -> Result<CurrentCheck, ClientError> + 'a;

pub trait VerificationGuard {
    type Condition;
    type Plan;
    type Receipt;
    fn select(&mut self) -> Result<Selection<Self::Condition>, StoreError>;
    /// Bind without writing. Retain the same attempt in both returned values.
    fn prepare(
        &mut self,
        candidate: OpaqueCandidate,
        base: ExpectedCurrent,
    ) -> Result<(Self::Plan, Self::Receipt), StoreError>;
    /// After staging, verify a fresh selection exactly once immediately before
    /// switching. A failed check must prevent the switch. Stop before return.
    fn publish(
        &mut self,
        plan: Self::Plan,
        expected: ExpectedCurrent,
        verify: &mut Verify<'_, Self::Condition>,
    ) -> Result<PublishReply<Self::Receipt>, PublishError>;
    /// Repeat required barriers and recheck identity. Never retry a write.
    fn observe(
        &mut self,
        receipt: &Self::Receipt,
    ) -> Result<Selection<Self::Condition>, StoreError>;
}

/// Opaque success token, available only from the client's final callback.
pub struct CurrentCheck(pub(super) ());

/// A commit identifies its successor's parent directly. For a memory
/// snapshot the successor authenticates the preceding manifest digest.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Position {
    Commit(Hash),
    Snapshot(Id),
}

pub struct Payload(pub(super) MemoryFiles);
impl Payload {
    pub fn from_parts(manifest: Vec<u8>, blobs: Vec<Vec<u8>>) -> Result<Self, StoreError> {
        if manifest.len() > MANIFEST || blobs.len() > SLOTS {
            return Err(StoreError::LimitExceeded);
        }
        blobs.iter().try_fold(DATA, |left, b| {
            left.checked_sub(b.len()).ok_or(StoreError::LimitExceeded)
        })?;
        Ok(Self(MemoryFiles { manifest, blobs }))
    }
    pub fn into_parts(self) -> (Vec<u8>, Vec<Vec<u8>>) {
        (self.0.manifest, self.0.blobs)
    }
    pub fn manifest(&self) -> &[u8] {
        &self.0.manifest
    }
    pub fn files(&self) -> &[Vec<u8>] {
        &self.0.blobs
    }
    pub fn fingerprint(&self) -> Hash {
        crate::client::fingerprint(self.manifest())
    }
}

pub struct Absence<C> {
    pub(super) scope: Id,
    _condition: std::marker::PhantomData<C>,
}
pub struct Package<C> {
    pub(super) scope: Id,
    pub(super) condition: C,
    pub(super) vault: Id,
    pub(super) parent: Option<Hash>,
    pub(super) bytes: Arc<Payload>,
}
pub enum Selection<C> {
    TrustedAbsence(Absence<C>),
    Present(Package<C>),
}
impl<C> Selection<C> {
    pub fn absent(scope: Id) -> Self {
        Self::TrustedAbsence(Absence {
            scope,
            _condition: std::marker::PhantomData,
        })
    }
    pub fn present(
        scope: Id,
        condition: C,
        vault: Id,
        parent: Option<Hash>,
        bytes: Arc<Payload>,
    ) -> Self {
        Self::Present(Package {
            scope,
            condition,
            vault,
            parent,
            bytes,
        })
    }
    pub(super) fn scope(&self) -> Id {
        match self {
            Self::TrustedAbsence(a) => a.scope,
            Self::Present(p) => p.scope,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ExpectedCurrent {
    pub(super) scope: Id,
    pub(super) prior: Option<Position>,
    pub(super) parent: Option<Hash>,
}
impl ExpectedCurrent {
    pub fn scope(&self) -> Id {
        self.scope
    }
    pub fn prior(&self) -> Option<Position> {
        self.prior
    }
    pub fn parent(&self) -> Option<Hash> {
        self.parent
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Binding {
    pub(super) expected: ExpectedCurrent,
    pub(super) vault: Id,
    pub(super) operation: Id,
    pub(super) fingerprint: Hash,
}
pub struct OpaqueCandidate {
    pub(super) binding: Binding,
    pub(super) payload: Arc<Payload>,
}
pub struct TargetBinding(Binding);
impl TargetBinding {
    pub fn bind(self, position: Position) -> Attempt {
        Attempt {
            binding: self.0,
            position,
        }
    }
}
impl OpaqueCandidate {
    pub fn into_parts(self) -> (TargetBinding, Arc<Payload>) {
        (TargetBinding(self.binding), self.payload)
    }
    pub fn bind(&self, position: Position) -> Attempt {
        Attempt {
            binding: self.binding.clone(),
            position,
        }
    }
    pub fn operation(&self) -> Id {
        self.binding.operation
    }
    pub fn vault_id(&self) -> Id {
        self.binding.vault
    }
    pub fn into_payload(self) -> Arc<Payload> {
        self.payload
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Attempt {
    pub(super) binding: Binding,
    pub(super) position: Position,
}
impl Attempt {
    pub fn position(&self) -> Position {
        self.position
    }
    pub fn expected(&self) -> ExpectedCurrent {
        self.binding.expected
    }
    pub fn vault_id(&self) -> Id {
        self.binding.vault
    }
    pub fn parent(&self) -> Option<Hash> {
        self.binding.expected.parent
    }
}
pub trait Bound {
    fn attempt(&self) -> &Attempt;
}
impl Bound for Attempt {
    fn attempt(&self) -> &Attempt {
        self
    }
}
