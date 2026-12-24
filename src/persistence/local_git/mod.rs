//! Blocking local Git trial for synthetic data on qualified Linux overlayfs.
//! Hashes check consistency. Compare an independently retained head before using data.
#[cfg(feature = "client-codec")]
mod encrypted;
#[cfg(feature = "client-codec")]
pub use encrypted::*;
pub use engine::GitError;
use engine::{ObjectId, graph};
use json_vault_git_engine as engine;
mod publish;
mod receipt;
pub use publish::{Plan, PublishError, Publisher, Resolution};
pub use receipt::Receipt;
#[cfg(all(test, target_os = "linux"))]
mod tests;

use crate::{Database, DbSchema, Limits, bytes::MemoryFiles, plain};
use GitError::*;
use std::{fmt, path::Path};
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
impl Head {
    /// Public repository identity. Retain the trusted destination mapping separately.
    pub fn vault_id(&self) -> [u8; 16] {
        u128::from_str_radix(&self.repository, 16)
            .expect("validated repository identifier")
            .to_be_bytes()
    }
}
impl fmt::Debug for Head {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Head(..)")
    }
}

/// Holds a trusted private parent open. Use only with cooperating writers.
pub struct LocalGit {
    parent: engine::Parent,
}

impl LocalGit {
    /// Probe a stable absolute directory using a disposable private sibling.
    pub fn qualify(parent: &Path) -> Result<Self> {
        Ok(Self {
            parent: engine::Parent::qualify(parent)?,
        })
    }

    /// Verify the current ref and snapshot without reading history.
    pub fn open_plain(
        &self,
        name: &str,
        schema: DbSchema,
        limits: Limits,
    ) -> Result<(Database, Head)> {
        engine::basename(name)?;
        limits.validate().map_err(|_| InvalidInput)?;
        let (commit, graph) = self.parent.load(name)?;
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
