//! No filesystem access until the host passes qualification.
use super::*;
use std::fs::File;
pub(super) fn open_parent(_: &Path) -> Result<Dir> {
    Err(UnsupportedStorage)
}
pub(super) fn same(_: &File, _: &File) -> Result<()> {
    Err(UnsupportedStorage)
}
pub(super) fn barrier(_: &File) -> Result<()> {
    Err(UnsupportedStorage)
}
pub(super) struct Lock(Dir);
impl std::ops::Deref for Lock {
    type Target = Dir;
    fn deref(&self) -> &Dir {
        &self.0
    }
}
impl Dir {
    pub(super) fn check(&self) -> Result<()> {
        Err(UnsupportedStorage)
    }
    pub(super) fn dir(&self, _: &str) -> Result<Self> {
        Err(UnsupportedStorage)
    }
    pub(super) fn file(&self, _: &str) -> Result<File> {
        Err(UnsupportedStorage)
    }
    pub(super) fn only(&self, _: &[&str]) -> Result<()> {
        Err(UnsupportedStorage)
    }
    pub(super) fn lock(&self) -> Result<Lock> {
        Err(UnsupportedStorage)
    }
    pub(super) fn mkdir(&self, _: &str) -> Result<Self> {
        Err(UnsupportedStorage)
    }
    pub(super) fn absent(&self, _: &str) -> Result<bool> {
        Err(UnsupportedStorage)
    }
    pub(super) fn create(&self, _: &str) -> Result<File> {
        Err(UnsupportedStorage)
    }
    pub(super) fn remove(&self, _: &str, _: bool) -> Result<()> {
        Err(UnsupportedStorage)
    }
    pub(super) fn install(&self, _: &str, _: &Dir, _: &str) -> Result<()> {
        Err(UnsupportedStorage)
    }
    pub(super) fn replace(&self, _: &str, _: &Dir, _: &str) -> Result<()> {
        Err(UnsupportedStorage)
    }
}
