//! A transfer owns the wrapper lock until the repository moves or is discarded.
use super::*;
use sha2::{Digest, Sha256};
#[cfg(feature = "remote")]
use std::path::PathBuf;

pub(super) const COPY: &str = "tmp_pack_fetch_";
pub(super) const RANDOM: usize = 16;

pub(super) fn matches(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .is_some_and(|tail| tail.len() == RANDOM && tail.bytes().all(|c| c.is_ascii_alphanumeric()))
}

fn prefix(target: &Path) -> String {
    let name = target.file_name().unwrap().as_encoded_bytes();
    format!(".vault-{:x}-", Sha256::digest(name))
}

#[cfg(feature = "remote")]
pub(crate) struct Stage {
    repo: PathBuf,
    lock: Option<File>,
}

#[cfg(feature = "remote")]
impl Stage {
    pub(crate) fn new(target: &Path) -> Result<Self> {
        let mut builder = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let wrapper = builder
            .prefix(&prefix(target))
            .rand_bytes(RANDOM)
            .tempdir_in(target.parent().ok_or(Unsupported)?)?;
        let root = wrapper.path();
        Root::owned(root)?.protect()?;
        // Publish the lock only after acquiring it. A cleaner must never
        // mistake a transfer starting up for one that has stopped.
        let lock = tempfile::NamedTempFile::new_in(root)?;
        lock.as_file().try_lock().map_err(|_| Busy)?;
        let lock = lock
            .persist_noclobber(root.join("lock"))
            .map_err(|e| e.error)?;
        let repo = root.join("repo");
        fs::create_dir(&repo)?;
        Root::owned(&repo)?.protect()?;
        directory(root)?;
        let _ = wrapper.keep();
        Ok(Self {
            repo,
            lock: Some(lock),
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.repo
    }
}

#[cfg(feature = "remote")]
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = retire(self.repo.parent().unwrap(), self.lock.take().unwrap());
    }
}

fn metadata(path: &Path) -> io::Result<fs::Metadata> {
    let meta = path.symlink_metadata()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
    }
    Ok(meta)
}

fn retire(root: &Path, lock: File) -> Result<()> {
    if !metadata(root)?.is_dir() {
        return Ok(());
    }
    let _owned = Root::owned(root)?;
    let named = metadata(&root.join("lock"))?;
    if !named.is_file() || named.len() != 0 {
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let held = lock.metadata()?;
        if named.nlink() != 1 || (named.dev(), named.ino()) != (held.dev(), held.ino()) {
            return Ok(());
        }
    }
    for entry in root.read_dir()? {
        let name = entry?.file_name();
        if name != "repo" && name != "lock" {
            return Ok(());
        }
    }
    let repo = root.join("repo");
    match metadata(&repo) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(repo)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        _ => return Ok(()),
    }
    drop(lock);
    fs::remove_file(root.join("lock"))?;
    fs::remove_dir(root)?;
    Ok(())
}

fn reclaim(root: &Path) -> Result<()> {
    if !metadata(root)?.is_dir() {
        return Ok(());
    }
    let path = root.join("lock");
    let info = metadata(&path)?;
    if !info.is_file() || info.len() != 0 {
        return Ok(());
    }
    let mut options = File::options();
    options.read(true).write(true);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let lock = options.open(path)?;
    if lock.try_lock().is_ok() {
        retire(root, lock)?;
    }
    Ok(())
}

// Best effort. An unreadable parent or an ambiguous entry must not block recovery.
pub(crate) fn cleanup(target: &Path) {
    let Some(entries) = target.parent().and_then(|p| p.read_dir().ok()) else {
        return;
    };
    let prefix = prefix(target);
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_str()
            .is_some_and(|s| matches(s, &prefix))
        {
            let _ = reclaim(&entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn wrapper(target: &Path) -> std::path::PathBuf {
        let root = target.with_file_name(format!("{}0123456789abcdef", prefix(target)));
        fs::create_dir(&root).unwrap();
        File::create_new(root.join("lock")).unwrap();
        fs::create_dir(root.join("repo")).unwrap();
        fs::write(root.join("repo/data"), "keep").unwrap();
        root
    }

    #[test]
    fn only_owned_staging() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("v");
        let root = wrapper(&target);
        let other = wrapper(&dir.path().join("other"));
        let legacy = dir.path().join(".vault-random");
        fs::create_dir(&legacy).unwrap();
        let malformed = dir.path().join(format!("{}short", prefix(&target)));
        fs::rename(&root, &malformed).unwrap();
        cleanup(&target);
        fs::rename(&malformed, &root).unwrap();
        let extra = root.join("extra");
        fs::write(&extra, "keep").unwrap();
        cleanup(&target);
        assert!(root.join("repo/data").is_file());
        fs::remove_file(extra).unwrap();
        fs::write(root.join("lock"), "unknown").unwrap();
        cleanup(&target);
        assert!(root.join("repo/data").is_file());
        fs::write(root.join("lock"), "").unwrap();
        cleanup(&target);
        assert!(!root.exists());
        assert!(other.join("repo/data").is_file());
        assert!(legacy.exists());
    }

    #[cfg(all(unix, feature = "remote"))]
    #[test]
    fn drop_skips_redirected_wrapper() {
        let dir = tempfile::tempdir().unwrap();
        let other = wrapper(&dir.path().join("other"));
        let stage = Stage::new(&dir.path().join("v")).unwrap();
        let root = stage.path().parent().unwrap().to_owned();
        fs::rename(&root, dir.path().join("moved")).unwrap();
        std::os::unix::fs::symlink(&other, &root).unwrap();
        drop(stage);
        assert!(other.join("repo/data").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn skip_linked_entries() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("v");
        let root = wrapper(&target);
        let other = wrapper(&dir.path().join("other"));
        for name in ["lock", "repo"] {
            let original = dir.path().join("original");
            let path = root.join(name);
            fs::rename(&path, &original).unwrap();
            symlink(other.join(name), &path).unwrap();
            cleanup(&target);
            assert!(root.join("repo/data").is_file());
            assert!(root.join("lock").is_file());
            fs::remove_file(path).unwrap();
            fs::rename(original, root.join(name)).unwrap();
        }
        assert!(other.join("repo/data").is_file());
    }
}
