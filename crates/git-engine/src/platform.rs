//! Paths are stable under the cooperating parent lock. Check the named entry
//! before opening it and retain the handle to detect replacement across calls.
use super::*;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{Error, ErrorKind},
    path::{Component, PathBuf},
};
#[cfg(windows)]
mod windows;

fn access(e: Error) -> GitError {
    match e.kind() {
        ErrorKind::NotFound => Damaged,
        ErrorKind::AlreadyExists => Exists,
        ErrorKind::PermissionDenied => UnsupportedStorage,
        _ => Io,
    }
}
fn kind(m: &Metadata, dir: bool) -> Result<()> {
    #[cfg(windows)]
    windows::reject_reparse(m)?;
    let valid = if dir { m.is_dir() } else { m.is_file() };
    if valid {
        Ok(())
    } else {
        Err(UnsupportedStorage)
    }
}
fn private(m: &Metadata, dir: bool) -> Result<()> {
    kind(m, dir)?;
    #[cfg(unix)]
    if m.uid() != rustix::process::geteuid().as_raw()
        || m.mode() & 0o7777 != if dir { 0o700 } else { 0o600 }
        || (!dir && m.nlink() != 1)
    {
        return Err(UnsupportedStorage);
    }
    Ok(())
}
pub(super) fn same(a: &File, b: &File) -> Result<()> {
    #[cfg(unix)]
    {
        let a = a.metadata().map_err(access)?;
        let b = b.metadata().map_err(access)?;
        require(a.dev() == b.dev() && a.ino() == b.ino())
    }
    #[cfg(windows)]
    windows::same(a, b)
}

fn checked(path: &Path, dir: bool) -> Result<File> {
    private(&fs::symlink_metadata(path).map_err(access)?, dir)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(
        (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::NOCTTY)
            .bits() as i32,
    );
    #[cfg(windows)]
    windows::options(&mut options);
    let file = options.open(path).map_err(access)?;
    private(&file.metadata().map_err(access)?, dir)?;
    #[cfg(windows)]
    if !dir {
        windows::one_link(&file)?;
    }
    Ok(file)
}

pub(super) fn open_parent(path: &Path) -> Result<Dir> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(InvalidInput);
    }
    let mut prefix = PathBuf::new();
    for c in path.components() {
        prefix.push(c);
        if matches!(c, Component::Normal(_)) {
            kind(&fs::symlink_metadata(&prefix).map_err(access)?, true)?;
        }
    }
    Ok(Dir(checked(path, true)?, path.to_owned()))
}

pub(super) struct Lock {
    dir: Dir,
    #[cfg(windows)]
    file: File,
}
impl std::ops::Deref for Lock {
    type Target = Dir;
    fn deref(&self) -> &Dir {
        &self.dir
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        #[cfg(unix)]
        let file = &self.dir.0;
        #[cfg(windows)]
        let file = &self.file;
        let _ = file.unlock();
    }
}

impl Dir {
    pub(super) fn check(&self) -> Result<()> {
        same(&self.0, &open_parent(&self.1)?.0)
    }
    fn child(&self, name: &str, dir: bool) -> Result<File> {
        let path = self.1.join(name);
        let file = checked(&path, dir)?;
        // Check the resolved spelling without enumerating unrelated objects.
        #[cfg(any(windows, target_os = "macos"))]
        require(fs::canonicalize(&path).map_err(access)?.file_name() == Some(name.as_ref()))?;
        Ok(file)
    }
    pub(super) fn dir(&self, name: &str) -> Result<Self> {
        Ok(Self(self.child(name, true)?, self.1.join(name)))
    }
    pub(super) fn file(&self, name: &str) -> Result<File> {
        self.child(name, false)
    }
    fn entries(&self) -> Result<impl Iterator<Item = std::io::Result<fs::DirEntry>>> {
        let entries = fs::read_dir(&self.1).map_err(access)?;
        #[cfg(all(target_os = "linux", any(test, feature = "test-hooks")))]
        let entries = entries.inspect(|_| hooks::enumerate());
        Ok(entries)
    }
    pub(super) fn only(&self, names: &[&str]) -> Result<()> {
        for item in self.entries()? {
            let name = item.map_err(access)?.file_name();
            require(names.iter().any(|s| name == *s))?;
        }
        Ok(())
    }
    pub(super) fn absent(&self, name: &str) -> Result<bool> {
        match fs::symlink_metadata(self.1.join(name)) {
            Ok(_) => Ok(false),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(true),
            Err(e) => Err(access(e)),
        }
    }
    pub(super) fn lock(&self) -> Result<Lock> {
        #[cfg(all(target_os = "linux", any(test, feature = "test-hooks")))]
        hooks::mutation();
        let dir = open_parent(&self.1)?;
        same(&self.0, &dir.0)?;
        #[cfg(unix)]
        let file = &dir.0;
        #[cfg(windows)]
        let file = match dir.create(".vault-lock") {
            Ok(f) => f,
            Err(Exists) => dir.file(".vault-lock")?,
            Err(e) => return Err(e),
        };
        file.try_lock().map_err(|e| match e {
            fs::TryLockError::WouldBlock => Busy,
            fs::TryLockError::Error(_) => UnsupportedStorage,
        })?;
        let guard = Lock {
            dir,
            #[cfg(windows)]
            file,
        };
        guard.check()?;
        #[cfg(windows)]
        same(&guard.file, &guard.dir.file(".vault-lock")?)?;
        Ok(guard)
    }
    pub(super) fn mkdir(&self, name: &str) -> Result<Dir> {
        #[cfg(all(target_os = "linux", any(test, feature = "test-hooks")))]
        hooks::mutation();
        #[cfg(unix)]
        fs::DirBuilder::new()
            .mode(0o700)
            .create(self.1.join(name))
            .map_err(access)?;
        #[cfg(windows)]
        windows::mkdir(&self.1.join(name))?;
        self.dir(name)
    }
    pub(super) fn create(&self, name: &str) -> Result<File> {
        #[cfg(all(target_os = "linux", any(test, feature = "test-hooks")))]
        hooks::mutation();
        #[cfg(windows)]
        return windows::create(&self.1.join(name));
        #[cfg(unix)]
        OpenOptions::new()
            .mode(0o600)
            .write(true)
            .create_new(true)
            .open(self.1.join(name))
            .map_err(access)
    }
    pub(super) fn install(&self, from: &str, to: &Dir, name: &str) -> Result<()> {
        #[cfg(all(target_os = "linux", any(test, feature = "test-hooks")))]
        hooks::mutation();
        if !to.absent(name)? {
            return Err(Exists);
        }
        fs::rename(self.1.join(from), to.1.join(name)).map_err(access)
    }
    pub(super) fn replace(&self, from: &str, to: &Dir, name: &str) -> Result<()> {
        #[cfg(all(target_os = "linux", any(test, feature = "test-hooks")))]
        hooks::mutation();
        to.file(name)?;
        fs::rename(self.1.join(from), to.1.join(name)).map_err(access)
    }
}
pub(super) fn barrier(file: &File) -> Result<()> {
    #[cfg(all(target_os = "linux", any(test, feature = "test-hooks")))]
    hooks::mutation();
    #[cfg(windows)]
    let file = windows::writable(file)?;
    file.sync_all().map_err(|_| Io)
}

#[test]
fn simultaneous_first_use() {
    use std::{sync::Barrier, thread};
    let path = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("first-{}", random().unwrap()));
    #[cfg(unix)]
    fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
    #[cfg(windows)]
    windows::mkdir(&path).unwrap();
    let a = open_parent(&path).unwrap();
    let b = open_parent(&path).unwrap();
    assert!(a.absent(".vault-lock").unwrap());
    let start = Barrier::new(2);
    let (left, right) = thread::scope(|s| {
        let run = |dir: &Dir| {
            start.wait();
            dir.lock()
        };
        let other = &a;
        let first = s.spawn(move || run(other));
        let second = run(&b);
        (first.join().unwrap(), second)
    });
    let guard = match (left, right) {
        (Ok(lock), Err(Busy)) | (Err(Busy), Ok(lock)) => lock,
        _ => panic!("expected exactly one owner"),
    };
    #[cfg(windows)]
    let pin = guard.file.try_clone().unwrap();
    drop(guard);
    let next = a.lock().unwrap();
    #[cfg(windows)]
    {
        same(&next.file, &pin).unwrap();
        drop(pin);
    }
    drop(next);
    a.check().unwrap();
    drop((a, b));
    #[cfg(windows)]
    fs::remove_file(path.join(".vault-lock")).unwrap();
    fs::remove_dir(path).unwrap();
}
