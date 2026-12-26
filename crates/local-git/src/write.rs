use super::facade::*;
use json_vault_git_engine::{
    self as engine, GitError, ObjectId,
    graph::{Graph, Profile},
};
use std::{path::Path, sync::Arc};

/// Qualified synthetic Linux installation. Keep this registration alive
/// across operations and retire it before replacing the destination.
pub struct GitStore {
    parent: engine::Parent,
    name: String,
    registration: Registration,
    scope: [u8; 16],
}
impl GitStore {
    pub fn qualify(path: &Path, name: &str) -> Result<Self, StoreError> {
        engine::basename(name).map_err(error)?;
        let parent = engine::Parent::qualify(path).map_err(error)?;
        let mut scope = [0; 16];
        getrandom::fill(&mut scope).map_err(|_| StoreError::RandomUnavailable)?;
        Ok(Self {
            parent,
            name: name.into(),
            scope,
            registration: Registration::default(),
        })
    }
}
fn error(e: GitError) -> StoreError {
    match e {
        GitError::Busy => StoreError::Busy,
        GitError::Io => StoreError::Io,
        GitError::Exists | GitError::Conflict => StoreError::Conflict,
        GitError::UnsupportedStorage => StoreError::UnsupportedStorage,
        GitError::LimitExceeded => StoreError::LimitExceeded,
        GitError::InvalidInput | GitError::Binding => StoreError::Binding,
        GitError::Damaged => StoreError::Damaged,
    }
}
pub struct Guard<'a> {
    store: &'a GitStore,
    lock: engine::Guard,
}
pub struct Write {
    plan: engine::BytePlan,
    proof: Attempt,
}
pub struct Receipt {
    evidence: engine::Evidence,
    proof: Attempt,
}
impl Bound for Write {
    fn attempt(&self) -> &Attempt {
        &self.proof
    }
}
impl Bound for Receipt {
    fn attempt(&self) -> &Attempt {
        &self.proof
    }
}
impl Store for GitStore {
    type Condition = Position;
    type Plan = Write;
    type Receipt = Receipt;
    type Guard<'a> = Guard<'a>;
    fn registration(&self) -> &Registration {
        &self.registration
    }
    fn scope(&self) -> [u8; 16] {
        self.scope
    }
    fn with_exclusive<R>(&self, f: impl FnOnce(&mut Guard<'_>) -> R) -> Result<R, StoreError> {
        let lock = self.parent.lock().map_err(error)?;
        Ok(f(&mut Guard { store: self, lock }))
    }
}
fn hash(id: ObjectId) -> Result<[u8; 32], StoreError> {
    id.as_bytes().try_into().map_err(|_| StoreError::Damaged)
}
fn selected(
    scope: [u8; 16],
    id: ObjectId,
    meta: &engine::graph::Commit,
    files: engine::MemoryFiles,
) -> Result<Selection<Position>, StoreError> {
    if meta.profile != Profile::Encrypted {
        return Err(StoreError::Binding);
    }
    let vault = u128::from_str_radix(&meta.repository, 16)
        .map_err(|_| StoreError::Damaged)?
        .to_be_bytes();
    Ok(Selection::present(
        scope,
        Position::Commit(hash(id)?),
        vault,
        meta.parent.map(hash).transpose()?,
        Arc::new(Payload::from_parts(files.manifest, files.blobs)?),
    ))
}
fn selection(
    scope: [u8; 16],
    current: Option<(ObjectId, Graph)>,
) -> Result<Selection<Position>, StoreError> {
    match current {
        None => Ok(Selection::absent(scope)),
        Some((id, g)) => selected(scope, id, &g.meta, g.files),
    }
}
impl VerificationGuard for Guard<'_> {
    type Condition = Position;
    type Plan = Write;
    type Receipt = Receipt;
    fn select(&mut self) -> Result<Selection<Position>, StoreError> {
        selection(
            self.store.scope,
            self.lock.select(&self.store.name).map_err(error)?,
        )
    }
    fn prepare(
        &mut self,
        candidate: OpaqueCandidate,
        base: ExpectedCurrent,
    ) -> Result<(Write, Receipt), StoreError> {
        if base.scope() != self.store.scope || base.prior() != base.parent().map(Position::Commit) {
            return Err(StoreError::Binding);
        }
        let repository = format!("{:032x}", u128::from_be_bytes(candidate.vault_id()));
        let (target, payload) = candidate.into_parts();
        let (manifest, blobs) = Arc::try_unwrap(payload)
            .map_err(|_| StoreError::Binding)?
            .into_parts();
        let plan = engine::BytePlan::new(
            &self.store.name,
            Profile::Encrypted,
            repository,
            base.parent().map(ObjectId::Sha256),
            engine::MemoryFiles { manifest, blobs },
        )
        .map_err(error)?;
        let evidence = plan.evidence().clone();
        let proof = target.bind(Position::Commit(hash(evidence.commit)?));
        if proof.expected() != base {
            return Err(StoreError::Binding);
        }
        Ok((
            Write {
                plan,
                proof: proof.clone(),
            },
            Receipt { proof, evidence },
        ))
    }
    fn publish(
        &mut self,
        write: Write,
        base: ExpectedCurrent,
        verify: &mut Verify<'_, Position>,
    ) -> Result<PublishReply<Receipt>, PublishError> {
        let evidence = write.plan.evidence().clone();
        if write.proof.expected() != base
            || base.scope() != self.store.scope
            || evidence.name != self.store.name
            || Some(write.proof.position()) != hash(evidence.commit).ok().map(Position::Commit)
        {
            return Err(PublishError::Rejected(StoreError::Binding));
        }
        write
            .plan
            .publish_guarded(&self.lock, |current| {
                let actual = selection(self.store.scope, current).map_err(|_| GitError::Damaged)?;
                verify(&actual).map(drop).map_err(|_| GitError::Damaged)
            })
            .map_err(|e| match e {
                engine::SwitchError::Rejected(e) => PublishError::Rejected(error(e)),
                engine::SwitchError::Unknown => PublishError::Unknown,
            })?;
        Ok(PublishReply::Switched(Receipt {
            proof: write.proof,
            evidence,
        }))
    }
    fn observe(&mut self, r: &Receipt) -> Result<Selection<Position>, StoreError> {
        if r.evidence.name != self.store.name || r.proof.expected().scope() != self.store.scope {
            return Err(StoreError::Binding);
        }
        let mut current = None;
        let result = r
            .evidence
            .resolve_selected(&self.lock, |id, meta, files| {
                current = Some(
                    selected(self.store.scope, id, meta, files).map_err(|_| GitError::Damaged)?,
                );
                Ok::<_, GitError>(())
            })
            .map_err(error)?;
        if matches!(result, engine::Settlement::Unresolved) {
            return Err(StoreError::Conflict);
        }
        Ok(current.unwrap_or_else(|| Selection::absent(self.store.scope)))
    }
}
