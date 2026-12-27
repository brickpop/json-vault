//! Experimental embedded receiver for synthetic fixtures only.
#![cfg(all(feature = "experimental", target_os = "linux"))]

mod backend;
mod package;
#[cfg(test)]
mod tests;

use Error::*;
use ctutils::CtEq;
use json_vault_git_engine as git;
use json_vault_protocol::{
    Binding, Error, Evidence, Hash, Head, Outcome, Package, Proof, Save, Snapshot,
};
use json_vault_storage::framing;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path, sync::Mutex};

type Result<T> = std::result::Result<T, Error>;
fn sha(data: &[u8]) -> Hash {
    Sha256::digest(data).into()
}

/// One exclusive owner of an existing synthetic installation. Fixed full
/// access and process-local evidence only. Never restart or duplicate it.
/// Continuous ownership must exclude rollback. Only then can the exact
/// predecessor prove that an interrupted switch did not take effect.
pub struct Receiver {
    binding: Binding,
    verifier: Hash,
    state: Mutex<State>,
}

struct State {
    backend: Backend,
    accepted: Head,
    terminal: BTreeMap<[u8; 16], (Evidence, Outcome)>,
    pending: Option<Pending>,
}
struct Pending {
    evidence: Evidence,
    receipt: git::Evidence,
    target: Head,
}
enum Backend {
    Git { parent: git::Parent, name: String },
    Opaque { snapshot: Snapshot, prefix: u8 },
}

impl Receiver {
    pub fn git(
        binding: Binding,
        grant: Hash,
        parent: &Path,
        name: &str,
        trusted: Head,
    ) -> Result<Self> {
        git::basename(name).map_err(backend::storage)?;
        let parent = git::Parent::qualify(parent).map_err(backend::storage)?;
        Self::new(
            binding,
            grant,
            Backend::Git {
                parent,
                name: name.into(),
            },
            trusted,
        )
    }
    pub fn opaque(binding: Binding, grant: Hash, initial: Snapshot) -> Result<Self> {
        let head = initial.head.clone();
        if !(1..=1024).contains(&head.revision.len()) {
            return Err(Invalid);
        }
        let prefix = !head.revision[0];
        Self::new(
            binding,
            grant,
            Backend::Opaque {
                snapshot: initial,
                prefix,
            },
            head,
        )
    }
    fn new(binding: Binding, grant: Hash, backend: Backend, accepted: Head) -> Result<Self> {
        let rx = Self {
            binding,
            verifier: sha(&grant),
            state: Mutex::new(State {
                backend,
                accepted,
                terminal: BTreeMap::new(),
                pending: None,
            }),
        };
        rx.read(&grant, &binding)?;
        Ok(rx)
    }
    fn authorize(&self, key: &Hash, binding: &Binding) -> Result<()> {
        if !bool::from(sha(key).ct_eq(&self.verifier)) || self.binding != *binding {
            return Err(Denied);
        }
        Ok(())
    }
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, State>> {
        self.state.try_lock().map_err(|e| match e {
            std::sync::TryLockError::WouldBlock => Busy,
            std::sync::TryLockError::Poisoned(_) => Unknown,
        })
    }
    pub fn read(&self, key: &Hash, binding: &Binding) -> Result<Snapshot> {
        self.authorize(key, binding)?;
        let state = self.lock()?;
        if state.pending.is_some() {
            return Err(Unknown);
        }
        let guard = state.backend.lock()?;
        state.current(binding, guard.as_ref())
    }
    pub fn save(&self, key: &Hash, save: &Save) -> Result<Outcome> {
        self.authorize(key, &save.binding)?;
        self.operation(save.evidence()?, Some(save))
    }
    pub fn resolve(&self, key: &Hash, e: &Evidence) -> Result<Outcome> {
        self.authorize(key, &e.binding)?;
        if !(1..=1024).contains(&e.expected.len()) {
            return Err(Invalid);
        }
        self.operation(e.clone(), None)
    }
    fn operation(&self, e: Evidence, save: Option<&Save>) -> Result<Outcome> {
        let mut state = self.lock()?;
        let guard = state.backend.lock()?;
        // A receipt describes its own attempt, even if a later switch
        // still needs confirmation. Never settle an unrelated request.
        if let Some((original, outcome)) = state.terminal.get(&e.attempt) {
            return if *original == e {
                Ok(outcome.clone())
            } else {
                Err(Mismatch)
            };
        }
        if let Some(pending) = &state.pending {
            if pending.evidence.attempt != e.attempt {
                return Err(Unknown);
            }
            if pending.evidence != e {
                return Err(Mismatch);
            }
            return state.settle(guard.as_ref().ok_or(Unknown)?);
        }
        let current = state.current(&self.binding, guard.as_ref())?;
        if state.terminal.len() >= 1024 {
            return Err(Limit);
        }
        let Some(save) = save else {
            return Ok(state.record(e, Outcome::Refused(Closed)));
        };
        if e.expected != current.head.revision {
            return Ok(state.record(e, Outcome::Refused(Conflict)));
        }
        if save.parent != current.head.successor {
            return Ok(state.record(e, Outcome::Refused(Invalid)));
        }
        let next = match package::apply(&current.package, save) {
            Ok(next) => next,
            Err(Invalid) => return Ok(state.record(e, Outcome::Refused(Invalid))),
            Err(err) => return Err(err),
        };
        state.publish(guard.as_ref(), e, next)
    }
}
