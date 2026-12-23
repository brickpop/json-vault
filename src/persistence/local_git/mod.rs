//! Blocking local Git trial for synthetic data on qualified Linux overlayfs.
//! Hashes check consistency. Compare an independently retained head before using data.
#[cfg(feature = "client-codec")]
mod encrypted;
#[cfg(feature = "client-codec")]
pub use encrypted::*;
mod files;
mod graph;
mod loose;
mod publish;
mod receipt;
pub use publish::{Plan, PublishError, Publisher, Resolution};
pub use receipt::Receipt;
#[cfg(test)]
mod tests;

use crate::{Database, DbSchema, Limits, bytes::MemoryFiles, plain};
use GitError::*;
use files::Dir;
use gix_hash::{Kind::Sha256 as SHA256, ObjectId};
use gix_object::Kind;
use std::{fmt, path::Path};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GitError {
    Exists,
    Conflict,
    Busy,
    UnsupportedStorage,
    LimitExceeded,
    Damaged,
    Io,
    InvalidInput,
    Binding,
}
type Result<T> = std::result::Result<T, GitError>;

fn require(ok: bool) -> Result<()> {
    if ok { Ok(()) } else { Err(Damaged) }
}

/// Opaque identity of a verified plaintext snapshot, independent of in-memory revisions.
#[derive(Clone, Eq, PartialEq)]
pub struct Head {
    name: String,
    repository: String,
    commit: ObjectId,
    binding: String,
}
impl fmt::Debug for Head {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Head(..)")
    }
}

/// Holds a trusted private parent open. Use only with cooperating writers.
pub struct LocalGit {
    parent: Dir,
}

impl LocalGit {
    /// Probe a stable absolute directory using a disposable private sibling.
    pub fn qualify(parent: &Path) -> Result<Self> {
        Ok(Self {
            parent: files::qualify(parent)?,
        })
    }

    /// Verify the current ref and snapshot without reading history.
    pub fn open_plain(
        &self,
        name: &str,
        schema: DbSchema,
        limits: Limits,
    ) -> Result<(Database, Head)> {
        files::basename(name)?;
        limits.validate().map_err(|_| InvalidInput)?;
        self.parent.check()?;
        let root = self.parent.dir(name)?;
        let (objects, commit) = root.layout()?;
        #[cfg(test)]
        tests::publication::pinned();
        let graph = graph::load(objects, commit)?;
        require(graph.meta.profile == graph::Profile::Plain)?;
        let db = plain::open(schema, limits, &graph.files).map_err(codec_error)?;
        let head = Head {
            name: name.to_owned(),
            repository: graph.meta.repository,
            commit,
            binding: crate::serialization::binding(&db.view().0),
        };
        Ok((db, head))
    }
}

fn codec_error(e: plain::SnapshotError) -> GitError {
    match e {
        plain::SnapshotError::Binding => Binding,
        plain::SnapshotError::LimitExceeded => LimitExceeded,
        _ => Damaged,
    }
}
