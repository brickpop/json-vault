use crate::{Database, Edit, Error, Snapshot, State};
use std::{fmt, io, sync::Arc};
#[cfg(test)]
mod tests;

/// Encrypted vaults expose collection names, row IDs, sizes, changed rows,
/// schema version and fingerprint, dates and history. Use random IDs.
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectFormat {
    Sha256,
    Sha1,
}

pub struct Options {
    pub access: Access,
    pub limits: crate::Limits,
}
impl Options {
    pub fn plain() -> Self {
        Self {
            access: Access::Plain,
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
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
#[non_exhaustive]
pub enum VaultError {
    /// The host refused access or the repository does not exist.
    #[cfg(feature = "remote")]
    Denied,
    /// The destination has a different history or newer commits.
    Conflict,
    /// A save or edit is in progress. Try again later.
    Busy,
    /// The destination already exists.
    Exists,
    /// Repository or main branch not found.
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
    /// System, storage or network failure.
    /// After this error from save, reopen; the save may have landed. After
    /// this error from create, check whether the vault now opens.
    Io(io::ErrorKind),
}
impl std::fmt::Display for VaultError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Conflict => "The destination has a different history or newer commits",
            Self::Busy => "A save or edit is in progress. Try again later",
            Self::Exists => "The destination already exists",
            #[cfg(feature = "remote")]
            Self::Denied => "Remote access denied or repository not found",
            Self::NotFound => "Repository or main branch not found",
            Self::Password => "Wrong password or password outside 1 to 1,024 bytes",
            Self::AccessMismatch => "Access mode does not match the vault",
            Self::NewerVault => "Update the app to open this newer vault",
            Self::OlderVault => "Open and save with an earlier release first",
            Self::Schema(_) => "Schema mismatch or upgrade failure",
            Self::Limits => "Invalid limits or vault exceeds limits",
            Self::Unsupported => "Unsupported repository layout or format",
            Self::Damaged => "Vault content failed verification",
            Self::Io(io::ErrorKind::InvalidInput) => "Invalid input",
            Self::Io(_) => "System, storage or network error",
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

fn changes(state: &State) -> Vec<Edit> {
    state
        .dirty
        .iter()
        .map(|key| match state.document(key) {
            Some(doc) => Edit::put(&key.0, doc.clone()),
            None => Edit::delete(&key.0, &key.1),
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

const MAX_OBJECT: usize = codec::stored_limit(crate::limits::MAX_ROWS, true);

fn open_repo(path: &Path) -> Result<(git::Repository, CommitId), VaultError> {
    git::open(path, MAX_OBJECT)
}

struct Saved {
    head: CommitId,
    digests: codec::Digests,
    upgrade: bool,
}
/// One local bare repository. Keep its directory private. All Git operations
/// that write to this repository must run with every vault handle closed.
/// An older, intact copy is valid. Authentication does not prove freshness.
pub struct Vault {
    path: PathBuf,
    db: Database,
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
fn stage(parent: &Path) -> Result<tempfile::TempDir, VaultError> {
    let mut staging = tempfile::Builder::new();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::fs::PermissionsExt;
        staging.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let tmp = staging.prefix(".vault-").tempdir_in(parent)?;
    #[cfg(test)]
    faults::hit("staging")?;
    git::Root::owned(tmp.path())?.protect()?;
    Ok(tmp)
}
fn install(tmp: tempfile::TempDir, path: &Path) -> Result<(), VaultError> {
    let parent = path.parent().ok_or(Exists)?;
    git::flush_tree(tmp.path())?;
    #[cfg(test)]
    faults::hit("rename")?;
    git::install(tmp.path(), path)?;
    let _ = tmp.keep();
    git::directory(parent)?;
    Ok(())
}
impl Vault {
    /// Upload the saved head and return the commit confirmed by the host.
    /// This blocks during network I/O. Unsaved edits stay local.
    ///
    /// An empty remote can receive its first commit. On `Denied`, check the
    /// repository URL and token. If the reply is lost (`Io`), retry the same
    /// push. An identical remote head succeeds without another upload.
    /// On `Conflict`, keep both copies. Download the remote to a separate
    /// path and compare the histories before deciding what to keep.
    #[cfg(feature = "remote")]
    pub fn push(&self, remote: &crate::Remote) -> Result<CommitId, VaultError> {
        let head = self.head();
        let (repo, _) = open_repo(&self.path)?;
        remote.push(&repo, head, MAX_OBJECT)?;
        Ok(head)
    }

    /// Download the history of main to an unused path and verify the tip before installation.
    ///
    /// `Denied` means the host refused access or could not find the repository.
    /// Check the URL and token. An accessible repository without a main branch
    /// returns `NotFound`. After `Io`, check whether the destination already
    /// opens before retrying. Installation may have completed.
    #[cfg(feature = "remote")]
    pub fn download(
        remote: &crate::Remote,
        path: &Path,
        schema: DbSchema,
        options: Options,
    ) -> Result<Self, VaultError> {
        let pass = password(options.access);
        options.limits.validate()?;
        let path = destination(path)?;
        if path.symlink_metadata().is_ok() {
            return Err(Exists);
        }
        let tmp = stage(path.parent().ok_or(Exists)?)?;
        remote.download(tmp.path(), MAX_OBJECT)?;
        let mut vault = Self::load(tmp.path().to_owned(), schema, options.limits, pass)?;
        install(tmp, &path)?;
        vault.path = path;
        Ok(vault)
    }

    /// Create an empty vault at an unused path under an existing private directory.
    /// On Linux and macOS the new root must belong to this user and have mode
    /// 0700. Creation refuses symlinks and special files in the vault.
    /// SHA-256 is recommended. Choose plain or password access explicitly.
    /// After an I/O error, check whether the vault opens. The final directory
    /// flush can fail after creation.
    pub fn create(
        path: &Path,
        schema: DbSchema,
        options: Options,
        format: ObjectFormat,
    ) -> Result<Self, VaultError> {
        let pass = password(options.access);
        let path = destination(path)?;
        let parent = path.parent().ok_or(Exists)?;

        if path.symlink_metadata().is_ok() {
            return Err(Exists);
        }
        let db = Database::memory_with_limits(schema, vec![], options.limits)?;
        let keys = pass.map(Keys::new).transpose()?;
        let (files, digests) = codec::encode(keys.as_ref(), &db.view(), None, |_, _| Err(Damaged))?;
        let tmp = stage(parent)?;
        let repo = git::init(tmp.path(), format, MAX_OBJECT)?;
        let head = git::publish(&repo, None, &files)?;
        drop(repo);
        install(tmp, &path)?;
        Ok(Self {
            path,
            db,
            keys,
            saved: RwLock::new(Saved {
                head,
                digests,
                upgrade: false,
            }),
            operation: Mutex::new(()),
        })
    }
    /// Verify the selected commit and apply upgrades in memory. The vault root
    /// and its contents must be free of symlinks and special files.
    /// On Linux and macOS the root must belong to this user. After verification,
    /// open sets the root mode to 0700 or fails. Inner permissions stay unchanged.
    pub fn open(path: &Path, schema: DbSchema, options: Options) -> Result<Self, VaultError> {
        let pass = password(options.access);
        options.limits.validate()?;
        Self::load(destination(path)?, schema, options.limits, pass)
    }
    fn load(
        path: PathBuf,
        schema: DbSchema,
        limits: crate::Limits,
        pass: Option<Zeroizing<String>>,
    ) -> Result<Self, VaultError> {
        git::inspect(&path)?;
        let root = git::Root::owned(&path)?;
        git::check_tree(&path)?;
        let (repo, head) = open_repo(&path)?;
        let mut tree = git::snapshot(&repo, head)?;
        let manifest = tree.file(&repo, codec::HEADER, codec::MANIFEST)?;
        let parent = tree.parent.map(|p| p.to_string());
        let layout = codec::Layout::new(&manifest, pass, parent.as_deref())?;
        let upgrade = layout.version < schema.version;
        let (db, digests) = layout.open(schema, limits, || {
            tree.list(&repo, limits.rows, |name| {
                layout.collections.contains_key(name)
            })?;
            layout.paths(tree.paths().filter(|s| s.as_str() != codec::HEADER))?;
            #[cfg(test)]
            faults::hit("rows")?;
            tree.files(
                &repo,
                codec::HEADER,
                codec::stored_limit(limits.rows, layout.keys.is_some()),
            )
        })?;
        let keys = layout.keys;
        root.protect()?;
        Ok(Self {
            path,
            db,
            keys,
            saved: RwLock::new(Saved {
                head,
                digests,
                upgrade,
            }),
            operation: Mutex::new(()),
        })
    }
    pub fn db(&self) -> &Database {
        &self.db
    }
    /// Net edits against this handle's saved base, excluding upgrades.
    pub fn changes(&self) -> Vec<Edit> {
        changes(&self.db.0.snapshot())
    }
    pub fn head(&self) -> CommitId {
        self.saved.read().unwrap().head
    }
    /// Restore the in-memory base with a fresh revision. Pending upgrades remain.
    pub fn discard(&self) -> Result<(), VaultError> {
        let _op = crate::edit::reserve(&self.operation)?;
        let _writer = crate::edit::reserve(&self.db.0.writer)?;
        let mut versions = self.db.0.versions.write().unwrap();
        let mut next = versions.base.as_ref().clone();
        next.revision = Revision::fresh();
        versions.live = Arc::new(next);
        Ok(())
    }
    /// Save a pinned view, retaining any edits made during the save. A writable
    /// vault directory is required even with no edits. A clean save checks for
    /// a competing head and returns the current one. A pending upgrade can
    /// create a commit with no net row edits. Reopen after an I/O error. On
    /// Conflict, keep this handle open, compare its whole-row `changes()` with
    /// a separately opened latest vault, then apply only the edits you choose.
    pub fn save(&self) -> Result<CommitId, VaultError> {
        let _op = crate::edit::reserve(&self.operation)?;
        let _lock = git::lock(&self.path)?;
        let view = self.db.view();
        let (repo, head) = open_repo(&self.path)?;
        let saved = self.saved.read().unwrap();
        if saved.head != head {
            return Err(Conflict);
        }
        let mut tree = git::snapshot(&repo, head)?;
        if view.0.dirty.is_empty() && !saved.upgrade {
            return self.flush_head(head);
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
        let head = git::publish(&repo, Some(&tree), &files)?;
        drop(saved);
        let mut saved = self.saved.write().unwrap();
        self.db.accept(view.0);
        *saved = Saved {
            head,
            digests,
            upgrade: false,
        };
        drop(saved);
        self.flush_head(head)
    }

    fn flush_head(&self, head: CommitId) -> Result<CommitId, VaultError> {
        #[cfg(test)]
        faults::hit("flush")?;
        git::directory(&self.path.join("refs/heads"))?;
        Ok(head)
    }
}
