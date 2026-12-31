use super::*;
use crate::{Limits as Policy, Remote};
use std::cell::Cell;
use std::rc::Rc;

/// A browser vault with no local storage. Run it on a Web Worker. Edits
/// and any unconfirmed upload are lost when the worker goes away.
pub struct RemoteVault {
    remote: Remote,
    session: Session,
    busy: Cell<bool>,
}

enum Delivery {
    First,
    Retry,
    Confirmed,
}
struct Operation<'a>(&'a Cell<bool>);
impl Drop for Operation<'_> {
    fn drop(&mut self) {
        self.0.set(false)
    }
}

pub(super) struct Sent {
    view: View,
    upload: Rc<git::Upload>,
    digests: codec::Digests,
    keys: Option<Arc<Keys>>,
}
fn policy(mut limits: Policy) -> Result<Policy, VaultError> {
    limits.validate()?;
    limits.memory_bytes = limits.memory_bytes.min(768_000_000);
    Ok(limits)
}

impl RemoteVault {
    /// Publish the first commit in an empty repository. If the reply is
    /// lost, try open before creating again.
    pub async fn create(
        remote: Remote,
        schema: DbSchema,
        options: Options,
    ) -> Result<Self, VaultError> {
        let pass = password(options.access);
        let limits = policy(options.limits)?;
        let (hash, head) = remote.refs(true).await?;
        if head.is_some() {
            return Err(Exists);
        }
        let (db, keys, files, digests) = genesis(&schema, limits, pass)?;
        let upload = git::prepare(hash, None, files)?;
        if !remote.send(&upload).await? {
            return Err(if remote.refs(true).await?.1.is_some() {
                Exists
            } else {
                Io(io::ErrorKind::Other)
            });
        }
        Ok(Self {
            remote,
            session: Session::new(
                schema,
                db,
                upload.version.head(),
                keys,
                digests,
                false,
                upload.version,
            ),
            busy: Cell::new(false),
        })
    }

    /// Download and verify only the current snapshot.
    pub async fn open(
        remote: Remote,
        schema: DbSchema,
        options: Options,
    ) -> Result<Self, VaultError> {
        let pass = password(options.access);
        let limits = policy(options.limits)?;
        let head = remote.refs(false).await?.1.ok_or(NotFound)?;
        let repo = remote.download(head, None).await?;
        let mut tree = git::snapshot(&repo, head)?;
        let manifest = tree.file(&repo, codec::HEADER, codec::MANIFEST)?;
        let parent = tree.parent.map(|p| p.to_string());
        let layout = codec::Layout::new(&manifest, pass, parent.as_deref())?;
        let upgrade = layout.version < schema.version;
        let (load, digests) = Session::decode(&repo, &mut tree, &layout, schema.clone(), limits)?;
        let db = load.finish()?;
        let version = git::Version::retain(&repo, tree)?;
        Ok(Self {
            remote,
            session: Session::new(schema, db, head, layout.keys, digests, upgrade, version),
            busy: Cell::new(false),
        })
    }
    pub fn db(&self) -> &Database {
        &self.session.db
    }
    pub fn head(&self) -> CommitId {
        self.session.head()
    }
    /// Check the exact password bytes against this handle's key, including a
    /// pending merge. Plain vaults and invalid passwords return false.
    /// Call on a worker. Argon2id uses 64 MiB and needs no disk or network access.
    /// An unconfirmed password change does not count.
    pub fn has_password(&self, password: &str) -> bool {
        self.session.has_password(password)
    }

    /// Whether [Self::changes] would return any edits, without copying rows.
    /// This includes edits in an unconfirmed upload, even after an undo.
    /// If rows are unchanged, still call [Self::save] for a pending merge or
    /// schema upgrade. For an unconfirmed password change, follow the retry
    /// instructions on [Self::change_password].
    pub fn has_changes(&self) -> bool {
        !self.db().0.snapshot().dirty.is_empty()
            || self
                .session
                .saved
                .read()
                .unwrap()
                .sent
                .as_ref()
                .is_some_and(|sent| !sent.view.0.dirty.is_empty())
    }
    /// Include differences from either the confirmed or the in-flight version.
    pub fn changes(&self) -> Vec<Edit> {
        let live = self.db().0.snapshot();
        let saved = self.session.saved.read().unwrap();
        match &saved.sent {
            None => changes(&live),
            Some(sent) => live
                .dirty
                .union(&sent.view.0.dirty)
                .map(|k| live.edit(k))
                .collect(),
        }
    }
    fn reserve(&self) -> Result<Operation<'_>, VaultError> {
        if self.busy.replace(true) {
            return Err(Busy);
        }
        Ok(Operation(&self.busy))
    }
    /// Forget any unconfirmed request. This cannot recall a delivered upload.
    pub fn discard(&self) -> Result<(), VaultError> {
        let _guard = self.reserve()?;
        self.session.discard()
    }

    fn prepare(
        &self,
        view: View,
        replacement: Option<Keys>,
    ) -> Result<Option<Rc<git::Upload>>, VaultError> {
        let base = self.session.base();
        let mut saved = self.session.saved.write().unwrap();
        let plan = saved.plan(&base, replacement);
        if plan.advance(&saved, &view) {
            let pending = saved.pending.as_ref().unwrap();
            let version = pending.source.clone();
            let keys = plan.keys;
            let digests = plan.digests.clone();
            drop(saved);
            self.session
                .accept(view, version.head(), digests, keys, version);
            return Ok(None);
        }
        if plan.unchanged(saved.head, &view) {
            return Ok(None);
        }
        let parent = saved.pending.as_ref().map_or(&saved.version, |p| &p.source);
        let (files, digests) = plan.encode(&view, |path, max| parent.file(path, max))?;
        let upload = Rc::new(git::prepare(plan.parent.0.kind(), Some(parent), files)?);
        saved.sent = Some(Sent {
            view,
            upload: upload.clone(),
            digests,
            keys: plan.keys,
        });
        Ok(Some(upload))
    }

    // No lock crosses an await. If the future is dropped, Saved still owns
    // the exact bytes that may have reached the server.
    async fn settle(
        &self,
        upload: Rc<git::Upload>,
        delivery: Delivery,
    ) -> Result<CommitId, VaultError> {
        if !matches!(delivery, Delivery::Confirmed) {
            match self.remote.send(&upload).await {
                Ok(true) => (),
                Ok(false) => {
                    // A previous copy may have landed first. Leave sent in
                    // place through the read, including failure or cancellation.
                    let (_, tip) = self.remote.refs(true).await?;
                    if tip == upload.version.parent() {
                        // On a retry the original can still land after this read.
                        if matches!(delivery, Delivery::First) {
                            self.session.saved.write().unwrap().sent.take();
                        }
                        return Err(Io(io::ErrorKind::Other));
                    }
                    if tip != Some(upload.version.head()) {
                        return Err(Conflict);
                    }
                }
                Err(e) => {
                    if matches!(e, Denied | Limits) && matches!(delivery, Delivery::First) {
                        self.session.saved.write().unwrap().sent.take();
                    }
                    return Err(e);
                }
            }
        }
        drop(upload);
        Ok(self.confirm())
    }

    // Only the operation holding the reservation can take this upload.
    fn confirm(&self) -> CommitId {
        let sent = self.session.saved.write().unwrap().sent.take().unwrap();
        let version = Rc::into_inner(sent.upload).unwrap().version;
        let head = version.head();
        self.session
            .accept(sent.view, head, sent.digests, sent.keys, version);
        head
    }

    /// Settle a previous upload first, then publish edits pinned at entry.
    pub async fn save(&self) -> Result<CommitId, VaultError> {
        self.publish(None).await
    }
    /// Settle any earlier upload, then re-encrypt all rows with a new key.
    /// After Io retry this call with the same password on this handle.
    /// On that direct retry, Ok or Password confirms the requested password.
    /// Save any edits still pending after Password.
    pub async fn change_password(&self, new: String) -> Result<CommitId, VaultError> {
        self.publish(Some(Zeroizing::new(new))).await
    }
    fn parent(&self) -> git::Version {
        let saved = self.session.saved.read().unwrap();
        saved
            .pending
            .as_ref()
            .map_or(&saved.version, |p| &p.source)
            .clone()
    }
    async fn publish(&self, new: Option<Zeroizing<String>>) -> Result<CommitId, VaultError> {
        let _guard = self.reserve()?;
        let mut view = self.db().view();
        let pending = self
            .session
            .saved
            .read()
            .unwrap()
            .sent
            .as_ref()
            .map(|s| (s.upload.clone(), s.view.0.dirty.clone()));
        // A direct retry after Io must distinguish an already active
        // password from an invalid one. Validate before contacting the host.
        // An earlier upload can change the key, so compare only after it settles.
        let rotate = |password| self.session.saved.read().unwrap().rotate(password);
        let mut replacement = None;
        if let Some(password) = &new {
            codec::credential(password)?;
        }
        let mut new = new;
        if pending.is_none() {
            replacement = new.take().map(rotate).transpose()?;
        }
        let (hash, tip) = self.remote.refs(true).await?;
        if hash != self.head().0.kind() {
            return Err(Unsupported);
        }
        if let Some((upload, sent_dirty)) = pending {
            let arrived = tip == Some(upload.version.head());
            if !arrived && tip != upload.version.parent() {
                return Err(Conflict);
            }
            self.settle(
                upload,
                if arrived {
                    Delivery::Confirmed
                } else {
                    Delivery::Retry
                },
            )
            .await?;
            replacement = new.map(rotate).transpose()?;
            // The caller may have edited again during the round trip. Only rebase
            // the version pinned at entry; those newer edits are for the next save.
            let base = self.session.base();
            let mut dirty = view.0.dirty.clone();
            dirty.extend(sent_dirty);
            dirty.retain(|k| view.0.document(k) != base.0.document(k));
            Arc::make_mut(&mut view.0).dirty = dirty;
        } else if tip != Some(self.parent().head()) {
            return Err(Conflict);
        }
        match self.prepare(view, replacement)? {
            Some(upload) => self.settle(upload, Delivery::First).await,
            None => Ok(self.head()),
        }
    }
    /// Compare the host with the current rows and settle any earlier
    /// upload proved or excluded by the verified history.
    pub async fn fetch(&self, passwords: &[&str]) -> Result<Option<Incoming>, VaultError> {
        let _guard = self.reserve()?;
        let parent = self.parent();
        let (hash, head) = self.remote.refs(false).await?;
        if hash != parent.head().0.kind() {
            return Err(Unsupported);
        }
        let head = head.ok_or(NotFound)?;
        if head == parent.head() {
            return Ok(None);
        }
        let mut repo = self.remote.download(head, Some(parent.head())).await?;
        let (arrived, base, prior, keys) = {
            let saved = self.session.saved.read().unwrap();
            let sent = saved.sent.as_ref();
            let id = sent.map(|s| s.upload.version.head());
            if repo.history(head, &parent, id)? {
                let sent = sent.unwrap();
                (true, sent.upload.version.head(), None, sent.keys.clone())
            } else {
                (
                    false,
                    parent.head(),
                    saved.pending.clone(),
                    saved.keys.clone(),
                )
            }
        };
        let verified = self.session.verify(
            &repo,
            base,
            head,
            prior.as_deref(),
            keys.as_ref(),
            passwords.iter().copied().map(Ok),
        );
        // A newer envelope may require another password. Its history
        // still identifies the submitted commit. Damage proves nothing.
        if let Err(e) = &verified
            && *e != Password
        {
            return Err(*e);
        }
        if arrived {
            self.confirm();
        } else {
            self.session.saved.write().unwrap().sent.take();
        }
        let verified = verified?;
        if self.parent().head() == head {
            return Ok(None);
        }
        let source = verified.source.clone();
        Ok(Some(verified.incoming(
            self.head(),
            self.db().0.snapshot(),
            source,
        )))
    }
    /// Apply a reviewed comparison in memory. Call save to publish it.
    pub fn merge(&self, incoming: &Incoming, edits: Vec<Edit>) -> Result<(), VaultError> {
        let _guard = self.reserve()?;
        self.session.merge(incoming, edits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn memory_policy() {
        let default = Policy::default();
        assert_eq!(policy(default).unwrap().memory_bytes, 768_000_000);
        for (requested, expected) in [
            (767_999_999, 767_999_999),
            (768_000_000, 768_000_000),
            (768_000_001, 768_000_000),
        ] {
            let limits = policy(default.max_memory_bytes(requested)).unwrap();
            assert_eq!(limits.memory_bytes, expected);
        }
        assert!(matches!(
            policy(default.max_memory_bytes(usize::MAX)),
            Err(Limits)
        ));
    }
}
