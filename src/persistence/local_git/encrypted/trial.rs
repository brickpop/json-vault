//! Bind the private store tests to the encrypted Git writer and its original receipts.
use super::{
    BytePlan, EncryptedReceipt, GitError, Graph, LocalGit, ObjectId, Profile, Resolution,
    SwitchError, hex,
};
use crate::store::{
    self, Condition, Current, Error, Evidence, Id, Identity, Image, Proof, PublishError, Store,
};
use json_vault_git_engine as engine;
use std::{fs, os::unix::fs::DirBuilderExt, path::PathBuf, sync::Arc};
const NAME: &str = "library.git";
type Result<T> = std::result::Result<T, Error>;
pub(crate) struct Git {
    scope: Id,
    events: Arc<store::control::Events>,
    git: LocalGit,
    path: PathBuf,
}
pub(crate) struct Write {
    bytes: BytePlan,
    scope: Id,
    operation: Id,
}
impl Drop for Git {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.path).unwrap()
    }
}
pub(crate) fn with_git(run: impl FnOnce(&Git)) {
    let path = std::env::temp_dir().join(format!("store-{}", engine::random().unwrap()));
    fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
    let git = LocalGit::qualify(&path).unwrap();
    run(&Git {
        scope: store::random().unwrap(),
        events: Default::default(),
        git,
        path,
    })
}
impl From<GitError> for Error {
    fn from(e: GitError) -> Self {
        match e {
            GitError::Conflict | GitError::Exists => Self::Conflict,
            GitError::Busy => Self::Busy,
            GitError::UnsupportedStorage => Self::UnsupportedStorage,
            GitError::LimitExceeded => Self::LimitExceeded,
            GitError::Damaged => Self::Damaged,
            GitError::Io => Self::Io,
            GitError::InvalidInput => Self::InvalidInput,
            GitError::Binding => Self::Binding,
        }
    }
}
fn commit(h: &store::Head) -> Result<ObjectId> {
    match h.condition {
        Condition::Commit(id) => Ok(ObjectId::Sha256(id)),
        _ => Err(Error::Binding),
    }
}
fn hash(id: ObjectId) -> Result<[u8; 32]> {
    id.as_bytes().try_into().map_err(|_| Error::Damaged)
}
fn selected(
    id: ObjectId,
    meta: &engine::graph::Commit,
    files: engine::MemoryFiles,
) -> Result<Current> {
    if meta.profile != Profile::Encrypted {
        return Err(Error::Unsupported);
    }
    Ok(Current {
        condition: Condition::Commit(hash(id)?),
        repository: meta.repository.clone(),
        image: Image {
            files: Arc::new(files),
            parent: meta.parent.map(hash).transpose()?,
        },
    })
}
fn copied(files: &engine::MemoryFiles) -> engine::MemoryFiles {
    engine::MemoryFiles {
        manifest: files.manifest.clone(),
        blobs: files.blobs.clone(),
    }
}
impl Git {
    pub(crate) fn parent_key(&self) -> store::Hash {
        hash(self.git.parent.current(NAME).unwrap()).unwrap()
    }

    fn origin(&self, record: &Evidence) -> Result<EncryptedReceipt> {
        let Proof::Encoded(raw) = &record.proof else {
            return Err(Error::Binding);
        };
        let r = EncryptedReceipt::from_bytes(raw).map_err(|_| Error::Damaged)?;
        let h = &record.target;
        if r.inner.target.commit != commit(h)?
            || r.inner.parent != record.prior.as_ref().map(commit).transpose()?
            || r.slot != h.identity.slot
            || r.inner.target.repository != hex(h.identity.vault)
            || r.inner.target.binding != h.identity.binding
            || r.inner.target.name != NAME
        {
            return Err(Error::Damaged);
        }
        Ok(r)
    }

    fn verify(&self, g: &Graph, verify: impl FnOnce(&Current) -> Result<()>) -> Result<()> {
        let id = self.git.parent.current(NAME)?;
        verify(&selected(id, &g.meta, copied(&g.files))?)
    }
}
impl Store for Git {
    type Write = Write;
    fn scope(&self) -> Id {
        self.scope
    }
    fn events(&self) -> &Arc<store::control::Events> {
        &self.events
    }
    fn validate(&self, e: &Evidence, actual: Option<(&Write, &Image)>) -> Result<()> {
        let r = self.origin(e)?;
        if e.target.identity.scope != self.scope {
            return Err(Error::Binding);
        }
        if let Some((w, image)) = actual
            && (w.scope != self.scope
                || w.operation != e.operation
                || w.bytes.receipt != r.inner
                || !w.bytes.matches(&image.files)
                || image.parent != e.target.parent
                || image.fingerprint() != e.target.fingerprint)
        {
            return Err(Error::Damaged);
        }
        Ok(())
    }
    fn select(&self) -> Result<Option<Current>> {
        if self.git.parent.absent(NAME)? {
            return Ok(None);
        }
        let (id, g) = self.git.parent.load(NAME)?;
        selected(id, &g.meta, g.files).map(Some)
    }
    fn plan(
        &self,
        operation: Id,
        id: &Identity,
        prior: Option<&store::Head>,
        image: &Image,
    ) -> Result<(Write, Condition, Proof)> {
        let bytes = BytePlan::new(
            NAME,
            Profile::Encrypted,
            hex(id.vault),
            id.binding.clone(),
            prior.map(commit).transpose()?,
            copied(&image.files),
        )?;
        let r = EncryptedReceipt {
            inner: bytes.receipt.clone(),
            slot: id.slot.clone(),
        };
        let raw = r.to_bytes();
        if EncryptedReceipt::from_bytes(&raw).as_ref() != Ok(&r) {
            return Err(Error::Damaged);
        }
        Ok((
            Write {
                bytes,
                operation,
                scope: self.scope,
            },
            Condition::Commit(hash(r.inner.target.commit)?),
            Proof::Encoded(raw),
        ))
    }
    fn check(&self, verify: impl FnOnce(&Current) -> Result<()>) -> Result<()> {
        let lock = self.git.parent.lock()?;
        let (id, g) = lock.load(NAME)?;
        verify(&selected(id, &g.meta, g.files)?)
    }
    fn publish(
        &self,
        write: Write,
        verify: impl FnOnce(&Current) -> Result<()>,
    ) -> std::result::Result<(), PublishError> {
        use engine::hooks::{self, Step};
        use store::control::Phase;
        let _scope = hooks::scope();
        let events = self.events.clone();
        hooks::checkpoints(move |step| {
            events
                .reach(
                    write.operation,
                    match step {
                        Step::First => Phase::First,
                        Step::Before => Phase::Before,
                        Step::After => Phase::After,
                    },
                )
                .is_ok()
        });
        write
            .bytes
            .publish(&self.git, |g| self.verify(g, verify))
            .map_err(|e| match e {
                SwitchError::Rejected(e) => PublishError::Rejected(e),
                SwitchError::Unknown => PublishError::Unknown,
            })
    }
    fn resolve(
        &self,
        record: &Evidence,
        verify: impl FnOnce(&Current) -> Result<()>,
    ) -> Result<store::Resolution> {
        let r = self.origin(record)?;
        let h = &record.target;
        let guard = self.git.parent.lock()?;
        Ok(match r.inner.resolve(&guard, |g| self.verify(g, verify))? {
            Resolution::Confirmed(_) => store::Resolution::Confirmed(h.clone()),
            Resolution::Unchanged => store::Resolution::Unchanged,
            Resolution::Unresolved => store::Resolution::Unresolved,
        })
    }
}
