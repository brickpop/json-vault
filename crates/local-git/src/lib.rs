//! Read-only snapshot access for qualified local Git storage.
#[cfg(target_os = "linux")]
use json_vault_git_engine as engine;
pub use json_vault_storage::{Profile, ReadError, Selection, Snapshot, Storage};
use std::path::Path;
#[cfg(all(test, target_os = "linux"))]
mod tests;

/// One trusted destination. The supervisor must exclude handoff through delivery.
pub struct LocalGit {
    #[cfg(not(target_os = "linux"))]
    _unavailable: std::convert::Infallible,
    #[cfg(target_os = "linux")]
    parent: engine::Parent,
    #[cfg(target_os = "linux")]
    name: String,
    #[cfg(target_os = "linux")]
    profile: Profile,
}
impl std::fmt::Debug for LocalGit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LocalGit(..)")
    }
}
#[cfg(target_os = "linux")]
impl LocalGit {
    /// Probe the writable private parent. Subsequent reads never write.
    pub fn qualify(parent: &Path, name: &str, profile: Profile) -> Result<Self, ReadError> {
        engine::basename(name).map_err(engine::read_error)?;
        Ok(Self {
            parent: engine::Parent::qualify(parent).map_err(engine::read_error)?,
            name: name.to_owned(),
            profile,
        })
    }
}
#[cfg(target_os = "linux")]
impl Storage for LocalGit {
    fn observe(&self, vault: [u8; 16]) -> Result<impl Selection + '_, ReadError> {
        self.parent.observe(&self.name, self.profile, vault)
    }
}
#[cfg(not(target_os = "linux"))]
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
