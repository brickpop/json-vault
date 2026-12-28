use crate::{Database, Document, Edit, Error, Snapshot, State};
use std::{fmt, io, sync::Arc};
#[cfg(test)]
mod tests;

/// Encrypted vaults expose collection names, row IDs, sizes, changed rows,
/// schema version and fingerprint, author, dates and history. Use random IDs.
pub enum Access {
    Plain,
    Password(String),
}
impl fmt::Debug for Access {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Plain => "Plain",
            Self::Password(_) => "Password(..)",
        })
    }
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectFormat {
    #[default]
    Sha256,
    Sha1,
}

/// Both fields must be nonblank and at most 8,192 bytes each.
/// Angle brackets, line breaks and NUL are invalid.
pub struct Author {
    pub name: String,
    pub email: String,
}
impl Author {
    fn validate(&self) -> Result<(), VaultError> {
        if [&self.name, &self.email].iter().any(|s| {
            s.trim().is_empty() || s.contains(['<', '>', '\n', '\r', '\0']) || s.len() > 8192
        }) {
            return Err(Io(io::ErrorKind::InvalidInput));
        }
        Ok(())
    }
}
impl Default for Author {
    fn default() -> Self {
        Self {
            name: "JSON Vault".into(),
            email: "vault@localhost".into(),
        }
    }
}
pub struct Options {
    pub access: Access,
    pub author: Author,
    pub limits: crate::Limits,
}
impl Options {
    pub fn plain() -> Self {
        Self {
            access: Access::Plain,
            author: Author::default(),
            limits: crate::Limits::default(),
        }
    }
    pub fn password(password: String) -> Self {
        Self {
            access: Access::Password(password),
            ..Self::plain()
        }
    }
}
#[derive(Debug, PartialEq, Eq)]
pub enum Change {
    Put {
        collection: String,
        document: Document,
    },
    Delete {
        collection: String,
        id: String,
    },
}
impl From<Change> for Edit {
    fn from(c: Change) -> Self {
        match c {
            Change::Put {
                collection,
                document,
            } => Self::put(&collection, document),
            Change::Delete { collection, id } => Self::delete(&collection, &id),
        }
    }
}
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
#[non_exhaustive]
pub enum VaultError {
    /// Another writer saved first. Reopen and reapply your changes.
    Conflict,
    /// A save or edit is in progress. Try again later.
    Busy,
    /// The destination already exists.
    Exists,
    /// No repository at this path.
    NotFound,
    /// Wrong password or password outside 1 to 1,024 bytes.
    Password,
    /// Access mode does not match the vault.
    AccessMismatch,
    /// Update the app to open this newer vault.
    NewerVault,
    /// Open and save with an earlier release first.
    OlderVault,
    /// Schema mismatch or upgrade failure.
    Schema(Error),
    /// Invalid limits or vault exceeds limits.
    Limits,
    /// Unsupported repository layout or format.
    Unsupported,
    /// Vault content failed verification.
    Damaged,
    /// System or storage failure. An invalid author gives InvalidInput on create or open.
    /// After this error from save, reopen. The save may have landed.
    Io(io::ErrorKind),
}
impl std::fmt::Display for VaultError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Conflict => "Another writer saved first. Reopen and reapply your changes",
            Self::Busy => "A save or edit is in progress. Try again later",
            Self::Exists => "The destination already exists",
            Self::NotFound => "No repository at this path",
            Self::Password => "Wrong password or password outside 1 to 1,024 bytes",
            Self::AccessMismatch => "Access mode does not match the vault",
            Self::NewerVault => "Update the app to open this newer vault",
            Self::OlderVault => "Open and save with an earlier release first",
            Self::Schema(_) => "Schema mismatch or upgrade failure",
            Self::Limits => "Invalid limits or vault exceeds limits",
            Self::Unsupported => "Unsupported repository layout or format",
            Self::Damaged => "Vault content failed verification",
            Self::Io(io::ErrorKind::InvalidInput) => "Invalid input",
            Self::Io(_) => "Storage error. Reopen after a failed save",
        })
    }
}
impl std::error::Error for VaultError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Schema(error) => Some(error),
            _ => None,
        }
    }
}

impl From<Error> for VaultError {
    fn from(e: Error) -> Self {
        match e {
            Error::LimitExceeded | Error::InvalidLimits => Self::Limits,
            Error::Busy => Self::Busy,
            _ => Self::Schema(e),
        }
    }
}
impl From<io::Error> for VaultError {
    fn from(e: io::Error) -> Self {
        Self::Io(e.kind())
    }
}

fn changes(state: &State) -> Vec<Change> {
    state
        .dirty
        .iter()
        .map(|key| match state.document(key) {
            Some(doc) => Change::Put {
                collection: key.0.clone(),
                document: doc.clone(),
            },
            None => Change::Delete {
                collection: key.0.clone(),
                id: key.1.clone(),
            },
        })
        .collect()
}
impl Database {
    fn accept(&self, mut pinned: Snapshot) {
        let mut versions = self.0.versions.write().unwrap();
        let live = &versions.live;
        if Arc::ptr_eq(&pinned, live) {
            Arc::make_mut(&mut pinned).dirty.clear();
            versions.live = pinned.clone();
            versions.base = pinned;
            return;
        }
        let dirty = pinned
            .dirty
            .union(&live.dirty)
            .filter(|k| pinned.document(k) != live.document(k))
            .cloned()
            .collect();
        Arc::make_mut(&mut pinned).dirty.clear();
        let mut next = live.clone();
        Arc::make_mut(&mut next).dirty = dirty;
        versions.base = pinned;
        versions.live = next;
    }
}

use crate::{
    CommitId, DbSchema, Revision, View,
    codec::{self, Keys},
    git,
};
use VaultError::*;
use std::{
    path::{Path, PathBuf},
    sync::{Mutex, RwLock},
};
use zeroize::Zeroizing;
#[cfg(test)]
pub(crate) mod faults;
#[cfg(test)]
mod storage;
#[cfg(test)]
mod upgrades;

const MAX_OBJECT: usize = codec::stored_limit(1_000_000, true);

fn open_repo(path: &Path) -> Result<(git::Repository, CommitId), VaultError> {
    git::open(path, MAX_OBJECT)
}

struct Saved {
    head: CommitId,
    digests: codec::Digests,
    flushed: git::Flushed,
    upgrade: bool,
}
/// One local bare repository. Keep its directory private. All Git operations
/// that write to this repository must run with every vault handle closed.
/// An older, intact copy is valid. Authentication does not prove freshness.
pub struct Vault {
    path: PathBuf,
    db: Database,
    author: Author,
    keys: Option<Keys>,
    saved: RwLock<Saved>,
    operation: Mutex<()>,
}
fn password(access: Access) -> Option<Zeroizing<String>> {
    match access {
        Access::Plain => None,
        Access::Password(p) => Some(Zeroizing::new(p)),
    }
}
// Resolve parent links once. Leave the final entry for the repository's
// own link check, including when the supplied path ends in a separator.
fn destination(path: &Path) -> Result<PathBuf, VaultError> {
    let absolute = std::path::absolute(path)?;
    let name = absolute.file_name().ok_or(Unsupported)?;
    let parent = absolute.parent().ok_or(Unsupported)?;
    let resolved = parent.canonicalize().map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            NotFound
        } else {
            e.into()
        }
    })?;
    Ok(resolved.join(name))
}
impl Vault {
    /// Create an empty vault at an unused path under an existing directory.
    /// SHA-256 is the default. Choose plain or password access explicitly.
    pub fn create(
        path: &Path,
        schema: DbSchema,
        options: Options,
        format: ObjectFormat,
    ) -> Result<Self, VaultError> {
        let pass = password(options.access);
        options.author.validate()?;
        let path = destination(path)?;
        let parent = path.parent().ok_or(Exists)?;

        if path.symlink_metadata().is_ok() {
            return Err(Exists);
        }
        let db = Database::memory_with_limits(schema, vec![], options.limits)?;
        let keys = pass.map(Keys::new).transpose()?;
        let (files, digests) = codec::encode(keys.as_ref(), &db.view(), None, |_, _| Err(Damaged))?;
        let mut staging = tempfile::Builder::new();
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use std::os::unix::fs::PermissionsExt;
            staging.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let tmp = staging.prefix(".vault-").tempdir_in(parent)?;
        let repo = git::init(tmp.path(), format, MAX_OBJECT)?;
        let (head, flushed) =
            git::publish(&repo, None, &files, &options.author, &git::Flushed::new())?;
        drop(repo);
        git::flush_tree(tmp.path())?;
        #[cfg(test)]
        faults::hit("rename")?;
        if path.symlink_metadata().is_ok() {
            return Err(Exists);
        }
        std::fs::rename(tmp.path(), &path)?;
        let _ = tmp.keep();
        git::directory(parent)?;
        Ok(Self {
            path,
            db,
            author: options.author,
            keys,
            saved: RwLock::new(Saved {
                head,
                digests,
                flushed,
                upgrade: false,
            }),
            operation: Mutex::new(()),
        })
    }
    /// Verify the selected commit and apply upgrades in memory. On Linux and
    /// macOS, try to restrict access to the verified vault. A failed permission
    /// change is ignored.
    pub fn open(path: &Path, schema: DbSchema, options: Options) -> Result<Self, VaultError> {
        let pass = password(options.access);
        options.author.validate()?;
        options.limits.validate()?;
        let path = destination(path)?;
        let (repo, head) = open_repo(&path)?;
        let mut tree = git::snapshot(&repo, head)?;
        let manifest = tree.file(&repo, codec::HEADER, codec::MANIFEST)?;
        let parent = tree.parent.map(|p| p.to_string());
        let layout = codec::Layout::new(&manifest, pass, parent.as_deref())?;
        let upgrade = layout.version < schema.version;
        tree.list(&repo, options.limits.rows, |name| {
            layout.collections.contains_key(name)
        })?;
        layout.paths(tree.paths().filter(|s| s.as_str() != codec::HEADER))?;
        let files = tree.files(
            &repo,
            codec::HEADER,
            codec::stored_limit(options.limits.rows, layout.keys.is_some()),
        )?;
        let (db, digests) = layout.open(schema, options.limits, files)?;
        let keys = layout.keys;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        git::permissions::repair(&path)?;
        Ok(Self {
            path,
            db,
            author: options.author,
            keys,
            saved: RwLock::new(Saved {
                head,
                digests,
                flushed: git::Flushed::new(),
                upgrade,
            }),
            operation: Mutex::new(()),
        })
    }
    pub fn db(&self) -> &Database {
        &self.db
    }
    /// Net edits against this handle's saved base, excluding upgrades.
    pub fn changes(&self) -> Vec<Change> {
        changes(&self.db.0.snapshot())
    }
    pub fn head(&self) -> CommitId {
        self.saved.read().unwrap().head
    }
    /// Restore the in-memory base with a fresh revision. Pending upgrades remain.
    pub fn discard(&self) -> Result<(), VaultError> {
        let _op = crate::edit::reserve(&self.operation)?;
        let _lock = git::lock(&self.path)?;
        let _writer = crate::edit::reserve(&self.db.0.writer)?;
        let mut versions = self.db.0.versions.write().unwrap();
        let mut next = versions.base.as_ref().clone();
        next.revision = Revision::fresh();
        versions.live = Arc::new(next);
        Ok(())
    }
    /// Save a pinned view, retaining any edits made during the save.
    /// A clean save returns the current head. Reopen after an I/O error.
    pub fn save(&self) -> Result<CommitId, VaultError> {
        let _op = crate::edit::reserve(&self.operation)?;
        let result = self.save_locked();
        if matches!(result, Err(Io(_))) {
            self.saved.write().unwrap().flushed.clear();
        }
        result
    }
    fn save_locked(&self) -> Result<CommitId, VaultError> {
        let _lock = git::lock(&self.path)?;
        let view = self.db.view();
        let (repo, head) = open_repo(&self.path)?;
        let saved = self.saved.read().unwrap();
        if saved.head != head {
            return Err(Conflict);
        }
        let mut tree = git::snapshot(&repo, head)?;
        if view.0.dirty.is_empty() && !saved.upgrade {
            return Ok(head);
        }
        tree.list(&repo, view.0.limits.rows, |name| {
            saved.digests.contains_key(name)
        })?;
        let base = View(self.db.0.versions.read().unwrap().base.clone());
        let parent = codec::Parent {
            id: &head.to_string(),
            view: &base,
            digests: (!saved.upgrade).then_some(&saved.digests),
        };
        let (files, digests) =
            codec::encode(self.keys.as_ref(), &view, Some(parent), |name, max| {
                tree.file(&repo, name, max)
            })?;
        let (head, flushed) =
            git::publish(&repo, Some(&tree), &files, &self.author, &saved.flushed)?;
        drop(saved);
        let mut saved = self.saved.write().unwrap();
        self.db.accept(view.0);
        *saved = Saved {
            head,
            digests,
            flushed,
            upgrade: false,
        };
        drop(saved);
        #[cfg(test)]
        faults::hit("flush")?;
        git::private_directory(&self.path.join("refs/heads"))?;
        Ok(head)
    }
}
