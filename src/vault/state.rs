//! State of an open vault. The caller serializes save, discard and merge.
//! Database edits may continue while a pinned version is being published.
use super::*;

pub(super) struct Session {
    #[cfg(feature = "remote")]
    pub schema: DbSchema,
    pub db: Database,
    pub saved: RwLock<Saved>,
}

pub(super) struct Saved {
    #[cfg(target_arch = "wasm32")]
    pub sent: Option<browser::Sent>,
    #[cfg(target_arch = "wasm32")]
    pub version: git::Version,

    #[cfg(feature = "remote")]
    pub pending: Option<Arc<incoming::Pending>>,
    pub keys: Option<Arc<Keys>>,
    pub head: CommitId,
    pub digests: codec::Digests,
    pub upgrade: bool,
}

impl Session {
    pub fn new(
        _schema: DbSchema,
        db: Database,
        head: CommitId,
        keys: Option<Keys>,
        digests: codec::Digests,
        upgrade: bool,
        #[cfg(target_arch = "wasm32")] version: git::Version,
    ) -> Self {
        Self {
            #[cfg(feature = "remote")]
            schema: _schema,
            db,
            saved: RwLock::new(Saved {
                #[cfg(target_arch = "wasm32")]
                sent: None,
                #[cfg(target_arch = "wasm32")]
                version,
                #[cfg(feature = "remote")]
                pending: None,
                keys: keys.map(Arc::new),
                head,
                digests,
                upgrade,
            }),
        }
    }

    pub fn base(&self) -> View {
        View(self.db.0.versions.read().unwrap().base.clone())
    }
    pub fn head(&self) -> CommitId {
        self.saved.read().unwrap().head
    }

    pub fn has_password(&self, password: &str) -> bool {
        // Release the read lock before deriving the password key.
        let keys = self.saved.read().unwrap().active_keys();
        keys.is_some_and(|keys| keys.opens(password).unwrap_or(false))
    }

    pub fn discard(&self) -> Result<(), VaultError> {
        let _writer = crate::edit::reserve(&self.db.0.writer)?;
        #[cfg(feature = "remote")]
        self.saved.write().unwrap().pending.take();
        #[cfg(target_arch = "wasm32")]
        self.saved.write().unwrap().sent.take();
        let mut versions = self.db.0.versions.write().unwrap();
        let mut next = versions.base.as_ref().clone();
        next.revision = Revision::fresh();
        versions.live = Arc::new(next);
        Ok(())
    }

    pub fn accept(
        &self,
        view: View,
        head: CommitId,
        digests: codec::Digests,
        keys: Option<Arc<Keys>>,
        #[cfg(target_arch = "wasm32")] version: git::Version,
    ) {
        let mut saved = self.saved.write().unwrap();
        self.db.accept(view.0);
        *saved = Saved {
            #[cfg(target_arch = "wasm32")]
            sent: None,
            #[cfg(target_arch = "wasm32")]
            version,
            keys,
            #[cfg(feature = "remote")]
            pending: None,
            head,
            digests,
            upgrade: false,
        };
    }
}

// Reuse is relative to the parent of the next commit. After a merge that
// parent is the host version, even though changes() still uses the saved base.
pub(super) struct Plan<'a> {
    pub parent: CommitId,
    pub digests: &'a codec::Digests,
    pub keys: Option<Arc<Keys>>,
    base: &'a View,
    rewrite: bool,
}

impl Saved {
    fn active_keys(&self) -> Option<Arc<Keys>> {
        #[cfg(feature = "remote")]
        if let Some(pending) = &self.pending {
            return pending.next.clone();
        }
        self.keys.clone()
    }

    pub fn rotate(&self, new: Zeroizing<String>) -> Result<Keys, VaultError> {
        let current = self.keys.as_deref().ok_or(AccessMismatch)?;
        #[cfg(feature = "remote")]
        if let Some(next) = self.pending.as_ref().and_then(|p| p.next.as_deref())
            && !current.same(next)
        {
            next.check_new(&new)?;
        }
        current.rotate(new)
    }

    pub fn plan<'a>(&'a self, base: &'a View, replacement: Option<Keys>) -> Plan<'a> {
        let rotating = replacement.is_some();
        let keys = replacement.map(Arc::new).or_else(|| self.active_keys());
        #[cfg(feature = "remote")]
        if let Some(p) = self.pending.as_deref() {
            return Plan {
                parent: p.head,
                base: &p.view,
                digests: &p.digests,
                rewrite: p.upgrade || p.rekey || rotating,
                keys,
            };
        }
        Plan {
            parent: self.head,
            base,
            digests: &self.digests,
            rewrite: self.upgrade || rotating,
            keys,
        }
    }
}

impl Plan<'_> {
    pub fn unchanged(&self, head: CommitId, view: &View) -> bool {
        head == self.parent && view.0.dirty.is_empty() && !self.rewrite
    }
    #[cfg(feature = "remote")]
    pub fn advance(&self, saved: &Saved, view: &View) -> bool {
        saved.pending.is_some() && !self.rewrite && view.0.same_rows(&self.base.0)
    }

    pub fn encode(
        &self,
        view: &View,
        read: impl FnMut(&str, usize) -> Result<Vec<u8>, VaultError>,
    ) -> Result<(crate::files::Files, codec::Digests), VaultError> {
        let parent = codec::Parent {
            id: &self.parent.to_string(),
            view: self.base,
            digests: (!self.rewrite).then_some(self.digests),
        };
        codec::encode(self.keys.as_deref(), view, Some(parent), read)
    }
}
