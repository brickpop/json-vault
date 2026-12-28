//! Transport bounds and a read-only contract for untrusted snapshot bytes.
#[cfg(feature = "framing")]
pub mod framing;

pub const MANIFEST: usize = 512 * 1024;
pub const SLOTS: usize = 256;
pub const DATA: usize = 64 * 1024 * 1024 + 200_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Profile {
    Plain1,
    Encrypted2,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReadError {
    InvalidInput,
    Denied,
    Unavailable,
    Unsupported,
    UnsupportedStorage,
    Binding,
    Conflict,
    Damaged,
    LimitExceeded,
    Busy,
    Io,
}
pub trait Storage {
    fn observe(&self, vault: [u8; 16]) -> Result<impl Selection + '_, ReadError>;
}
pub trait Selection: Sized {
    fn revision_id(&self) -> &[u8];
    fn fetch(self) -> Result<Snapshot, ReadError>;
}

/// Owned bytes in storage order. Construction checks sizes only and proves no provenance.
pub struct Snapshot {
    vault: [u8; 16],
    profile: Profile,
    revision: Vec<u8>,
    manifest: Vec<u8>,
    collections: Vec<Vec<u8>>,
}
impl std::fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Snapshot(..)")
    }
}
impl Snapshot {
    pub fn from_parts(
        vault: [u8; 16],
        profile: Profile,
        revision: Vec<u8>,
        manifest: Vec<u8>,
        collections: Vec<Vec<u8>>,
    ) -> Result<Self, ReadError> {
        if revision.is_empty() {
            return Err(ReadError::InvalidInput);
        }
        if revision.len() > 1024 || manifest.len() > MANIFEST || collections.len() > SLOTS {
            return Err(ReadError::LimitExceeded);
        }
        collections.iter().try_fold(DATA, |left, file| {
            left.checked_sub(file.len()).ok_or(ReadError::LimitExceeded)
        })?;
        Ok(Self {
            vault,
            profile,
            revision,
            manifest,
            collections,
        })
    }
    pub fn revision_id(&self) -> &[u8] {
        &self.revision
    }
    pub fn profile(&self) -> Profile {
        self.profile
    }
    pub fn vault_id(&self) -> [u8; 16] {
        self.vault
    }
    pub fn manifest(&self) -> &[u8] {
        &self.manifest
    }
    pub fn collections(&self) -> impl ExactSizeIterator<Item = &[u8]> + '_ {
        self.collections.iter().map(Vec::as_slice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_parts() {
        let make =
            |n, m, c| Snapshot::from_parts([0; 16], Profile::Plain1, vec![1; n], vec![2; m], c);
        let s = make(1024, MANIFEST, vec![vec![]; SLOTS]).unwrap();
        assert_eq!(s.collections().len(), SLOTS);
        assert_eq!(s.revision_id().len(), 1024);
        assert!(format!("{s:?}") == "Snapshot(..)");
        assert_eq!(make(0, 0, vec![]).unwrap_err(), ReadError::InvalidInput);
        for result in [
            make(1025, 0, vec![]),
            make(1, MANIFEST + 1, vec![]),
            make(1, 0, vec![vec![]; SLOTS + 1]),
            make(1, 0, vec![vec![0; DATA], vec![0]]),
        ] {
            assert_eq!(result.unwrap_err(), ReadError::LimitExceeded);
        }
        make(1, 0, vec![vec![0; DATA]]).unwrap();
    }
}
