//! Internal Linux implementation shared by the client and the read adapter.
#![cfg(target_os = "linux")]
mod files;
pub mod graph;
#[cfg(any(test, feature = "test-hooks"))]
pub mod hooks;
mod loose;
mod read;
pub use read::error as read_error;
mod publish;
#[cfg(test)]
mod tests;
use GitError::*;
#[cfg(feature = "test-hooks")]
pub use files::CONFIG;
use files::Dir;
pub use files::basename;
use gix_hash::Kind::Sha256 as SHA256;
pub use gix_hash::ObjectId;
use gix_object::Kind;
pub use publish::{BytePlan, Evidence, Settlement, SwitchError, random};
use std::path::Path;
const MIB: usize = 1024 * 1024;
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

pub struct MemoryFiles {
    pub manifest: Vec<u8>,
    pub blobs: Vec<Vec<u8>>,
}
pub struct Parent(Dir);
pub struct Guard(files::Lock);
impl Parent {
    pub fn qualify(path: &Path) -> Result<Self> {
        files::qualify(path).map(Self)
    }
    pub fn lock(&self) -> Result<Guard> {
        self.0.lock().map(Guard)
    }
    pub fn load(&self, name: &str) -> Result<(ObjectId, graph::Graph)> {
        basename(name)?;
        self.0.check()?;
        let (objects, id) = self.0.dir(name)?.layout()?;
        #[cfg(any(test, feature = "test-hooks"))]
        hooks::pinned();
        Ok((id, graph::load(objects, id)?))
    }
    #[cfg(feature = "test-hooks")]
    pub fn current(&self, name: &str) -> Result<ObjectId> {
        basename(name)?;
        Ok(self.0.dir(name)?.layout()?.1)
    }
}
impl Guard {
    pub fn load(&self, name: &str) -> Result<(ObjectId, graph::Graph)> {
        basename(name)?;
        let (objects, id) = self.0.dir(name)?.layout()?;
        Ok((id, graph::load(objects, id)?))
    }
}
