//! Synthetic Linux client. The supervisor supplies trusted identity and evidence.
use super::*;
use crate::{
    Revision, View,
    client::{self, Parent, VerifiedBase},
    serialization::hex,
};
use graph::{Graph, Profile};
use publish::{BytePlan, SwitchError};
use zeroize::Zeroizing;
mod evidence;
pub use evidence::{EncryptedHead, EncryptedReceipt};

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum EncryptedError {
    Storage(GitError),
    InvalidInput,
    InvalidLimits,
    InvalidCredential,
    Binding,
    Unsupported,
    Damaged,
    LimitExceeded,
    UnlockFailed,
    Stale,
    DisclosureDenied,
    RandomUnavailable,
}
use EncryptedError as E;
type Checked<T> = std::result::Result<T, E>;
impl From<GitError> for E {
    fn from(error: GitError) -> Self {
        match error {
            GitError::Binding => Self::Binding,
            GitError::Damaged => Self::Damaged,
            GitError::InvalidInput => Self::InvalidInput,
            GitError::LimitExceeded => Self::LimitExceeded,
            other => Self::Storage(other),
        }
    }
}
impl From<client::Failure> for E {
    fn from(error: client::Failure) -> Self {
        use client::Failure as F;
        match error {
            F::InvalidLimits => Self::InvalidLimits,
            F::InvalidCredential => Self::InvalidCredential,
            F::Binding => Self::Binding,
            F::Unsupported => Self::Unsupported,
            F::Damaged => Self::Damaged,
            F::LimitExceeded => Self::LimitExceeded,
            F::UnlockFailed => Self::UnlockFailed,
            F::Stale => Self::Stale,
            F::DisclosureDenied => Self::DisclosureDenied,
            F::RandomUnavailable => Self::RandomUnavailable,
        }
    }
}
#[derive(Debug, Eq, PartialEq)]
pub enum EncryptedPublishError {
    Rejected(E),
    Unknown,
}
#[derive(Debug, Eq, PartialEq)]
pub enum EncryptedResolution {
    Confirmed(EncryptedHead),
    Unchanged,
    Unresolved,
}

pub struct EncryptedBase<'a> {
    git: &'a LocalGit,
    vault: [u8; 16],
    expected: EncryptedHead,
    verified: VerifiedBase,
}

/// One publication attempt. Retain the receipt before consuming the plan.
pub struct EncryptedPlan<'a> {
    git: &'a LocalGit,
    vault: [u8; 16],
    slot: String,
    base: Option<&'a VerifiedBase>,
    bytes: BytePlan,
}

macro_rules! redacted {
    ($($t:ty),*)=>{$(impl fmt::Debug for $t{
        fn fmt(&self,f:&mut fmt::Formatter<'_>)->fmt::Result{f.write_str("Encrypted(..)")}
    })*};
}
redacted!(
    EncryptedHead,
    EncryptedReceipt,
    EncryptedBase<'_>,
    EncryptedPlan<'_>
);

fn source(graph: &Graph) -> Checked<client::Source<'_>> {
    if graph.meta.profile != Profile::Encrypted {
        return Err(E::Unsupported);
    }
    Ok(client::Source {
        files: &graph.files,
        repository: Some(&graph.meta.repository),
        parent: match graph.meta.parent {
            None => Parent::Genesis,
            Some(ObjectId::Sha256(bytes)) => Parent::Evidence(bytes),
            _ => return Err(E::Damaged),
        },
    })
}

/// Choose from caller-held evidence. Never retry a refusal with weaker trust.
pub enum InspectionTrust<'a> {
    /// Fresh source with no established identity or freshness.
    Unidentified,
    /// Independent vault identity without a trusted wrapping slot.
    Vault([u8; 16]),
    /// Check the remembered identity and slot, allowing a different valid revision.
    Known(&'a EncryptedHead),
}

struct Opening {
    password: Zeroizing<String>,
    schema: DbSchema,
    limits: Limits,
}
impl Opening {
    fn check(&self, name: &str) -> Checked<()> {
        self.limits.validate().map_err(|_| E::InvalidLimits)?;
        client::credential(&self.password)?;
        files::basename(name)?;
        Ok(())
    }
    fn verify<'a>(
        self,
        graph: &'a Graph,
        vault: [u8; 16],
        slot: Option<&str>,
    ) -> Checked<client::Authenticated<'a>> {
        Ok(client::authenticate(
            vault,
            self.password,
            self.schema,
            self.limits,
            source(graph)?,
            slot,
        )?)
    }
}

impl LocalGit {
    fn pinned(&self, name: &str) -> Checked<(ObjectId, Graph)> {
        self.parent.check()?;
        let (objects, id) = self.parent.dir(name)?.layout()?;
        #[cfg(test)]
        tests::publication::pinned();
        Ok((id, graph::load(objects, id)?))
    }

    /// Verify a single pinned snapshot and discard its unlocked key.
    /// The observed head may differ from a remembered one. Neither proves
    /// freshness or resolves an outstanding publication.
    pub fn inspect_encrypted(
        &self,
        name: &str,
        trust: InspectionTrust<'_>,
        password: String,
        schema: DbSchema,
        limits: Limits,
    ) -> Checked<(View, EncryptedHead)> {
        let opening = Opening {
            password: Zeroizing::new(password),
            schema,
            limits,
        };
        opening.check(name)?;
        if let InspectionTrust::Known(head) = trust {
            head.check(name, head.vault_id(), &opening.schema)?;
        }
        let (commit, graph) = self.pinned(name)?;
        let (vault, slot) = match trust {
            InspectionTrust::Unidentified => (client::decode_vault(&graph.meta.repository)?, None),
            InspectionTrust::Vault(v) => (v, None),
            InspectionTrust::Known(head) => (head.vault_id(), Some(head.slot.as_str())),
        };
        let (view, binding, slot) = opening.verify(&graph, vault, slot)?.into_preview();
        let head = Head {
            name: name.to_owned(),
            repository: graph.meta.repository,
            commit,
            binding,
        };
        Ok((view, EncryptedHead { head, slot }))
    }

    pub fn prepare_encrypted_create(
        &self,
        name: &str,
        view: &View,
        password: String,
        approve: impl Fn(&str, &str) -> bool,
    ) -> Checked<EncryptedPlan<'_>> {
        let mut password = Zeroizing::new(password);
        files::basename(name)?;
        let genesis = client::Genesis::new(std::mem::take(&mut *password))?;
        let vault = genesis.id();
        let slot = genesis.slot_digest();
        let files = genesis.encode(view, approve)?.into_files();
        let bytes = BytePlan::new(
            name,
            Profile::Encrypted,
            hex(vault),
            crate::serialization::binding(&view.0),
            None,
            files,
        )?;
        Ok(EncryptedPlan {
            git: self,
            vault,
            slot,
            base: None,
            bytes,
        })
    }

    /// The caller retains the last confirmed head outside Git.
    pub fn open_encrypted(
        &self,
        name: &str,
        vault: [u8; 16],
        expected: &EncryptedHead,
        password: String,
        schema: DbSchema,
        limits: Limits,
    ) -> Checked<(Database, EncryptedBase<'_>)> {
        let opening = Opening {
            password: Zeroizing::new(password),
            schema,
            limits,
        };
        opening.check(name)?;
        expected.check(name, vault, &opening.schema)?;
        let (id, graph) = self.pinned(name)?;
        let authenticated = opening.verify(&graph, vault, Some(&expected.slot))?;
        if id != expected.head.commit {
            return Err(Conflict.into());
        }
        let (db, verified) = authenticated.into_open();
        Ok((
            db,
            EncryptedBase {
                git: self,
                vault,
                expected: expected.clone(),
                verified,
            },
        ))
    }

    /// Use the original parent pin. Stopped requires proof no publisher can still run.
    #[allow(clippy::too_many_arguments)]
    pub fn resolve_encrypted(
        &self,
        name: &str,
        vault: [u8; 16],
        password: String,
        schema: DbSchema,
        limits: Limits,
        receipt: &EncryptedReceipt,
        publisher: Publisher,
    ) -> Checked<EncryptedResolution> {
        let opening = Opening {
            password: Zeroizing::new(password),
            schema,
            limits,
        };
        opening.check(name)?;
        receipt.target().check(name, vault, &opening.schema)?;
        let lock = self.parent.lock()?;
        if publisher != Publisher::Stopped {
            return Ok(EncryptedResolution::Unresolved);
        }
        let result = receipt.inner.resolve(&lock, |graph| {
            opening.verify(graph, vault, Some(&receipt.slot)).map(drop)
        })?;
        Ok(match result {
            Resolution::Confirmed(_) => EncryptedResolution::Confirmed(receipt.target()),
            Resolution::Unchanged => EncryptedResolution::Unchanged,
            Resolution::Unresolved => EncryptedResolution::Unresolved,
        })
    }
}

impl EncryptedBase<'_> {
    /// None means verified equality at the locked check. It promises no future freshness.
    pub fn prepare_save(
        &self,
        revision: Revision,
        approve: impl Fn(&str, &str) -> bool,
    ) -> Checked<Option<EncryptedPlan<'_>>> {
        let h = &self.expected.head;
        let evidence = h.commit.as_bytes().try_into().map_err(|_| E::Damaged)?;
        let Some(candidate) = self.verified.encode(revision, evidence, approve)? else {
            let lock = self.git.parent.lock()?;
            let (objects, id) = lock.dir(&h.name)?.layout()?;
            let graph = graph::load(objects, id)?;
            self.verified.verify_current(source(&graph)?)?;
            if id != h.commit {
                return Err(Conflict.into());
            }
            return Ok(None);
        };
        let bytes = BytePlan::new(
            &h.name,
            Profile::Encrypted,
            h.repository.clone(),
            h.binding.clone(),
            Some(h.commit),
            candidate.into_files(),
        )?;
        Ok(Some(EncryptedPlan {
            git: self.git,
            vault: self.vault,
            slot: self.expected.slot.clone(),
            base: Some(&self.verified),
            bytes,
        }))
    }
}

impl EncryptedPlan<'_> {
    pub fn vault_id(&self) -> [u8; 16] {
        self.vault
    }
    pub fn receipt(&self) -> EncryptedReceipt {
        EncryptedReceipt {
            inner: self.bytes.receipt.clone(),
            slot: self.slot.clone(),
        }
    }
    pub fn publish(self) -> std::result::Result<EncryptedHead, EncryptedPublishError> {
        let head = self.receipt().target();
        self.bytes
            .publish(self.git, |graph| {
                let base = self.base.ok_or(E::Damaged)?;
                base.verify_current(source(graph)?).map_err(E::from)
            })
            .map_err(|e| match e {
                SwitchError::Rejected(error) => EncryptedPublishError::Rejected(error),
                SwitchError::Unknown => EncryptedPublishError::Unknown,
            })?;
        Ok(head)
    }
}
