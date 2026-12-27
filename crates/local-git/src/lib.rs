//! Read-only snapshot access for qualified local Git storage.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
use json_vault_git_engine as engine;
pub use json_vault_storage::{Profile, ReadError, Selection, Snapshot, Storage};
use std::path::Path;
#[cfg(all(test, target_os = "linux"))]
mod tests;

/// One trusted destination. The supervisor must exclude handoff through delivery.
pub struct LocalGit {
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    _unavailable: std::convert::Infallible,
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    parent: engine::Parent,
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    name: String,
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    profile: Profile,
}
impl std::fmt::Debug for LocalGit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LocalGit(..)")
    }
}
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
impl LocalGit {
    /// Pin the private parent without writing or acquiring a writer lock.
    pub fn qualify(parent: &Path, name: &str, profile: Profile) -> Result<Self, ReadError> {
        engine::basename(name).map_err(engine::read_error)?;
        Ok(Self {
            parent: engine::Parent::qualify(parent).map_err(engine::read_error)?,
            name: name.to_owned(),
            profile,
        })
    }
}
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
impl Storage for LocalGit {
    fn observe(&self, vault: [u8; 16]) -> Result<impl Selection + '_, ReadError> {
        self.parent.observe(&self.name, self.profile, vault)
    }
}
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
mod unsupported {
    use super::*;
    impl LocalGit {
        pub fn qualify(_parent: &Path, _name: &str, _profile: Profile) -> Result<Self, ReadError> {
            Err(ReadError::UnsupportedStorage)
        }
    }
    enum Never {}
    impl Selection for Never {
        fn revision_id(&self) -> &[u8] {
            match *self {}
        }
        fn fetch(self) -> Result<Snapshot, ReadError> {
            match self {}
        }
    }
    impl Storage for LocalGit {
        fn observe(&self, _vault: [u8; 16]) -> Result<impl Selection + '_, ReadError> {
            Err::<Never, _>(ReadError::UnsupportedStorage)
        }
    }
}

#[cfg(all(target_os = "linux", feature = "store"))]
use json_vault::store as facade;
#[cfg(all(target_os = "linux", feature = "store"))]
mod write;
#[cfg(all(target_os = "linux", feature = "store"))]
pub use write::GitStore;
