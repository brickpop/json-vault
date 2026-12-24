use super::*;
use rustix::{
    fs::{self, AtFlags, FlockOperation, Mode, OFlags, RenameFlags, ResolveFlags},
    io::Errno,
};
use std::{fs::File, os::unix::fs::MetadataExt};

const OVERLAYFS_MAGIC: i64 = 0x794c7630;

fn access(e: Errno) -> GitError {
    match e {
        Errno::NOENT => Damaged,
        Errno::IO => Io,
        _ => UnsupportedStorage,
    }
}

fn private(file: &File, dir: bool) -> Result<()> {
    let m = file.metadata().map_err(|_| Io)?;
    let valid = if dir {
        m.is_dir() && m.mode() & 0o7777 == 0o700
    } else {
        m.is_file() && m.nlink() == 1 && m.mode() & 0o7777 == 0o600
    };
    if !valid || m.uid() != rustix::process::geteuid().as_raw() {
        return Err(UnsupportedStorage);
    }
    Ok(())
}
pub(super) fn same(pin: &File, file: &File) -> Result<()> {
    let a = pin.metadata().map_err(|_| Io)?;
    let b = file.metadata().map_err(|_| Io)?;
    require(a.dev() == b.dev() && a.ino() == b.ino())
}

fn open_child(base: &File, name: &str, flags: OFlags) -> rustix::io::Result<File> {
    fs::openat2(
        base,
        name,
        flags | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV,
    )
    .map(File::from)
}

#[test]
fn rejects_mount_before_metadata_checks() {
    let root = File::open("/").unwrap();
    assert_eq!(
        open_child(&root, "proc", OFlags::PATH).unwrap_err(),
        Errno::XDEV
    );
}

fn checked(base: &File, name: &str, dir: bool) -> Result<File> {
    let open = |flags| open_child(base, name, flags).map_err(access);
    let pin = open(OFlags::PATH)?;
    private(&pin, dir)?;
    let mut flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOCTTY;
    if dir {
        flags |= OFlags::DIRECTORY;
    }
    let file = open(flags)?;
    same(&pin, &file)?;
    private(&file, dir)?;
    // Reject inherited ACLs too, even when masked by the current mode.
    let absent = |attr: &str| fs::fgetxattr_query(&file, attr) == Err(Errno::NODATA);
    if !absent("system.posix_acl_access") || (dir && !absent("system.posix_acl_default")) {
        return Err(UnsupportedStorage);
    }
    Ok(file)
}

pub(super) struct Lock {
    dir: Dir,
}
impl std::ops::Deref for Lock {
    type Target = Dir;
    fn deref(&self) -> &Dir {
        &self.dir
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        // A concurrent fork may keep this description alive until exec.
        let _ = fs::flock(&self.dir.0, FlockOperation::Unlock);
    }
}

impl Dir {
    pub(super) fn check(&self) -> Result<()> {
        same(&self.0, &self.dir(".")?.0)
    }
    pub(super) fn dir(&self, name: &str) -> Result<Self> {
        checked(&self.0, name, true).map(Self)
    }
    pub(super) fn file(&self, name: &str) -> Result<File> {
        checked(&self.0, name, false)
    }
    pub(super) fn only(&self, names: &[&str]) -> Result<()> {
        let entries = fs::Dir::read_from(&self.0).map_err(access)?;
        for entry in entries {
            let item = entry.map_err(access)?;
            let name = item.file_name().to_bytes();
            require(matches!(name, b"." | b"..") || names.iter().any(|s| s.as_bytes() == name))?;
        }
        Ok(())
    }
    // Open a new description. The guard also unlocks on unwind.
    pub(super) fn lock(&self) -> Result<Lock> {
        let guard = self.dir(".")?;
        same(&self.0, &guard.0)?;
        fs::flock(&guard.0, FlockOperation::NonBlockingLockExclusive).map_err(|e| {
            if e == Errno::WOULDBLOCK {
                Busy
            } else {
                UnsupportedStorage
            }
        })?;
        let guard = Lock { dir: guard };
        guard.check()?;
        Ok(guard)
    }
    pub(super) fn mkdir(&self, name: &str) -> Result<Dir> {
        fs::mkdirat(&self.0, name, Mode::RWXU).map_err(access)?;
        self.dir(name)
    }
}

pub(super) fn open_parent(path: &Path) -> Result<Dir> {
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(InvalidInput);
    }
    let pin = fs::openat2(
        fs::CWD,
        path,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )
    .map_err(|_| UnsupportedStorage)?;
    let parent = Dir(File::from(pin)).dir(".")?;
    if fs::fstatfs(&parent.0).map_err(access)?.f_type as i64 != OVERLAYFS_MAGIC {
        return Err(UnsupportedStorage);
    }
    Ok(parent)
}
impl Dir {
    pub(super) fn absent(&self, name: &str) -> Result<bool> {
        match fs::statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => Ok(false),
            Err(Errno::NOENT) => Ok(true),
            Err(e) => Err(access(e)),
        }
    }

    pub(super) fn create(&self, name: &str) -> Result<File> {
        let flags =
            OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        fs::openat(&self.0, name, flags, Mode::RUSR | Mode::WUSR)
            .map(File::from)
            .map_err(|_| Io)
    }
    pub(super) fn remove(&self, name: &str, directory: bool) -> Result<()> {
        fs::unlinkat(
            &self.0,
            name,
            if directory {
                AtFlags::REMOVEDIR
            } else {
                AtFlags::empty()
            },
        )
        .map_err(access)
    }
    pub(super) fn install(&self, from: &str, to: &Dir, name: &str) -> Result<()> {
        fs::renameat_with(&self.0, from, &to.0, name, RenameFlags::NOREPLACE)
            .map_err(|e| if e == Errno::EXIST { Exists } else { access(e) })
    }
    pub(super) fn replace(&self, from: &str, to: &Dir, name: &str) -> Result<()> {
        fs::renameat(&self.0, from, &to.0, name).map_err(access)
    }
}
pub(super) fn barrier(file: &File) -> Result<()> {
    file.sync_all().map_err(|_| Io)
}
