//! One installation and its current immutable package. No history or counter.
use super::*;
use json_vault_storage::{DATA, MANIFEST, Profile, SLOTS};
use std::sync::{Mutex, MutexGuard, TryLockError};

pub(crate) struct Snapshot {
    scope: Id,
    cell: Arc<Mutex<Installation>>,
    events: Arc<control::Events>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Safety {
    Conditional,
    NoSwitch,
    NoExclusion,
}
struct Installation {
    safety: Safety,
    generation: Id,
    package: Option<Arc<Package>>,
}
#[derive(Clone)]
pub(crate) struct Package {
    pub(super) profile: Profile,
    attempt: Id,
    pub(super) vault: Id,
    pub(super) image: Image,
}
pub(crate) struct Pending {
    scope: Id,
    operation: Id,
    pub(super) expected: Option<Condition>,
    pub(super) package: Package,
}

pub(crate) fn with_snapshot(run: impl FnOnce(&Snapshot)) {
    let scope = random().unwrap();
    run(&Snapshot {
        scope,
        events: Default::default(),
        cell: Arc::new(Mutex::new(Installation {
            generation: scope,
            safety: Safety::Conditional,
            package: None,
        })),
    })
}
impl Pending {
    // Simulate duplicated transport without making a plan reusable.
    pub(super) fn duplicate(&self) -> Self {
        Self {
            package: self.package.clone(),
            ..*self
        }
    }
}
impl Snapshot {
    pub(super) fn backup(&self) -> Arc<Package> {
        self.lock().unwrap().package.clone().unwrap()
    }
    pub(super) fn restore(&self, backup: Arc<Package>) -> Self {
        let mut state = self.lock().unwrap();
        state.generation = random().unwrap();
        state.package = Some(backup);
        Self {
            scope: state.generation,
            cell: self.cell.clone(),
            events: self.events.clone(),
        }
    }
    pub(super) fn replace(&self, package: Arc<Package>) {
        self.lock().unwrap().package = Some(package);
    }
    pub(super) fn substitute(&self, image: &Image) {
        let mut state = self.lock().unwrap();
        Arc::make_mut(state.package.as_mut().unwrap()).image = image.clone();
    }

    pub(super) fn set_safety(&self, safety: Safety) {
        self.lock().unwrap().safety = safety;
    }
    fn writable(&self) -> Result<MutexGuard<'_, Installation>> {
        let state = self.lock()?;
        if state.safety != Safety::Conditional {
            return Err(UnsupportedStorage);
        }
        Ok(state)
    }
    fn lock(&self) -> Result<MutexGuard<'_, Installation>> {
        let state = self.cell.try_lock().map_err(|e| match e {
            TryLockError::WouldBlock => Busy,
            TryLockError::Poisoned(_) => Damaged,
        })?;
        if state.generation != self.scope {
            return Err(Binding);
        }
        Ok(state)
    }
}
impl Package {
    fn select(&self) -> Result<Current> {
        if self.profile != Profile::Encrypted2 {
            return Err(Unsupported);
        }
        let files = &self.image.files;
        if files.manifest.len() > MANIFEST || files.blobs.len() > SLOTS {
            return Err(LimitExceeded);
        }
        files.blobs.iter().try_fold(DATA, |left, part| {
            left.checked_sub(part.len()).ok_or(LimitExceeded)
        })?;
        Ok(Current {
            condition: Condition::Attempt(self.attempt),
            repository: serialization::hex(self.vault),
            image: self.image.clone(),
        })
    }
}
impl Store for Snapshot {
    type Write = Pending;
    fn scope(&self) -> Id {
        self.scope
    }
    fn events(&self) -> &Arc<control::Events> {
        &self.events
    }
    fn validate(&self, e: &Evidence, actual: Option<(&Pending, &Image)>) -> Result<()> {
        let Proof::Attempt(attempt) = e.proof else {
            return Err(Damaged);
        };
        if e.target.condition != Condition::Attempt(attempt)
            || e.target.identity.scope != self.scope
        {
            return Err(Damaged);
        }
        if let Some((write, image)) = actual {
            let p = &write.package;
            if write.scope != self.scope
                || write.operation != e.operation
                || write.expected != e.prior.as_ref().map(|h| h.condition)
                || p.profile != Profile::Encrypted2
                || p.attempt != attempt
                || p.vault != e.target.identity.vault
                || p.image.parent != e.target.parent
                || p.image.parent != image.parent
                || !Arc::ptr_eq(&p.image.files, &image.files)
                || p.image.fingerprint() != e.target.fingerprint
            {
                return Err(Damaged);
            }
        }
        Ok(())
    }
    fn select(&self) -> Result<Option<Current>> {
        let package = self.lock()?.package.clone();
        package.map(|p| p.select()).transpose()
    }
    fn select_for_edit(&self) -> Result<Option<Current>> {
        let package = self.writable()?.package.clone();
        package.map(|p| p.select()).transpose()
    }
    fn plan(
        &self,
        operation: Id,
        id: &Identity,
        prior: Option<&Head>,
        image: &Image,
    ) -> Result<(Pending, Condition, Proof)> {
        drop(self.writable()?);
        let attempt = random()?;
        let write = Pending {
            scope: self.scope,
            operation,
            expected: prior.map(|p| p.condition),
            package: Package {
                profile: Profile::Encrypted2,
                attempt,
                vault: id.vault,
                image: image.clone(),
            },
        };
        Ok((write, Condition::Attempt(attempt), Proof::Attempt(attempt)))
    }
    fn check(&self, verify: impl FnOnce(&Current) -> Result<()>) -> Result<()> {
        let state = self.writable()?;
        verify(&state.package.as_ref().ok_or(Damaged)?.select()?)
    }
    fn publish(
        &self,
        write: Pending,
        verify: impl FnOnce(&Current) -> Result<()>,
    ) -> std::result::Result<(), PublishError> {
        let mut state = self.writable()?;
        if write.scope != state.generation {
            return Err(Binding.into());
        }
        write.package.select()?;
        let parent = match (&state.package, write.expected) {
            (None, None) => None,
            (Some(old), Some(condition)) => {
                let current = old.select()?;
                verify(&current)?;
                if current.condition != condition {
                    return Err(Conflict.into());
                }
                Some(current.image.fingerprint())
            }
            _ => return Err(Conflict.into()),
        };
        let mut package = write.package;
        if package.image.parent != parent {
            return Err(Damaged.into());
        }
        package.image.parent = parent;
        let mut blobs = Vec::new();
        for blob in &package.image.files.blobs {
            blobs.push(blob.clone());
            if blobs.len() == 1 {
                self.events.reach(write.operation, control::Phase::First)?;
            }
        }
        package.image.files = Arc::new(MemoryFiles {
            manifest: package.image.files.manifest.clone(),
            blobs,
        });
        let staged = Arc::new(package);
        self.events.reach(write.operation, control::Phase::Before)?;
        state.package = Some(staged);
        self.events
            .reach(write.operation, control::Phase::After)
            .map_err(|_| PublishError::Unknown)?;
        Ok(())
    }
    fn resolve(
        &self,
        record: &Evidence,
        verify: impl FnOnce(&Current) -> Result<()>,
    ) -> Result<Resolution> {
        let state = match self.lock() {
            Err(Binding) => return Ok(Resolution::Unresolved),
            other => other?,
        };
        if state.safety == Safety::NoExclusion {
            return Err(UnsupportedStorage);
        }
        let Some(current) = state.package.as_ref().map(|p| p.select()).transpose()? else {
            return Ok(if record.prior.is_none() {
                Resolution::Unchanged
            } else {
                Resolution::Unresolved
            });
        };
        if current.condition == record.target.condition {
            verify(&current)?;
            Ok(Resolution::Confirmed(record.target.clone()))
        } else if Some(current.condition) == record.prior.as_ref().map(|h| h.condition) {
            verify(&current)?;
            Ok(Resolution::Unchanged)
        } else {
            Ok(Resolution::Unresolved)
        }
    }
}
