//! Keep the selected directory live until the last identity check.
use super::*;
use json_vault_storage::{Profile, ReadError, Selection, Snapshot};

pub fn error(e: GitError) -> ReadError {
    match e {
        InvalidInput => ReadError::InvalidInput,
        Binding => ReadError::Binding,
        Conflict | Exists => ReadError::Conflict,
        Busy => ReadError::Busy,
        UnsupportedStorage => ReadError::UnsupportedStorage,
        LimitExceeded => ReadError::LimitExceeded,
        Damaged => ReadError::Damaged,
        Io => ReadError::Io,
    }
}
struct Pin<'a> {
    parent: &'a Dir,
    name: &'a str,
    root: Dir,
    id: ObjectId,
    profile: Profile,
    vault: [u8; 16],
}
impl Parent {
    pub fn observe<'a>(
        &'a self,
        name: &'a str,
        profile: Profile,
        vault: [u8; 16],
    ) -> std::result::Result<impl Selection + 'a, ReadError> {
        basename(name).map_err(error)?;
        self.0.check().map_err(error)?;
        let root = self.0.dir(name).map_err(error)?;
        let (objects, id) = root.layout().map_err(error)?;
        #[cfg(all(target_os = "linux", any(test, feature = "test-hooks")))]
        hooks::pinned();
        let pin = Pin {
            parent: &self.0,
            name,
            root,
            id,
            profile,
            vault,
        };
        pin.reopen().map_err(error)?;
        let mut store = loose::Store::new(objects);
        let meta = graph::load_commit(&mut store, id).map_err(error)?;
        pin.check(&meta)?;
        Ok(pin)
    }
}
impl Pin<'_> {
    fn check(&self, meta: &graph::Commit) -> std::result::Result<(), ReadError> {
        let profile = match meta.profile {
            graph::Profile::Plain => Profile::Plain1,
            graph::Profile::Encrypted => Profile::Encrypted2,
        };
        if self.profile != profile {
            return Err(ReadError::Unsupported);
        }
        if meta.repository != format!("{:032x}", u128::from_be_bytes(self.vault)) {
            return Err(ReadError::Binding);
        }
        Ok(())
    }
    fn reopen(&self) -> Result<Dir> {
        self.parent.check()?;
        let child = self.parent.dir(self.name)?;
        files::same(&self.root.0, &child.0)?;
        Ok(child)
    }
}
impl Selection for Pin<'_> {
    fn revision_id(&self) -> &[u8] {
        self.id.as_bytes()
    }
    fn fetch(self) -> std::result::Result<Snapshot, ReadError> {
        let child = self.reopen().map_err(error)?;
        let (objects, id) = child.layout().map_err(error)?;
        #[cfg(all(target_os = "linux", any(test, feature = "test-hooks")))]
        hooks::pinned();
        if id != self.id {
            return Err(ReadError::Conflict);
        }
        self.reopen().map_err(error)?;
        let graph = graph::load(objects, id).map_err(error)?;
        self.check(&graph.meta)?;
        let snapshot = Snapshot::from_parts(
            self.vault,
            self.profile,
            id.as_bytes().to_vec(),
            graph.files.manifest,
            graph.files.blobs,
        )?;
        self.reopen().map_err(error)?;
        Ok(snapshot)
    }
}
