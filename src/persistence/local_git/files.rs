use super::*;
use rustix::{
    fs::{self, AtFlags, FlockOperation, Mode, OFlags, RenameFlags, ResolveFlags},
    io::Errno,
};
use std::{
    fs::File,
    io::{Read, Write},
    os::unix::fs::MetadataExt,
};

pub(super) const HEAD: &[u8] = b"ref: refs/heads/vault\n";
pub(super) const CONFIG: &[u8] =
    b"[core]\nrepositoryformatversion = 1\nbare = true\n[extensions]\nobjectformat = sha256\n";
const OVERLAYFS_MAGIC: i64 = 0x794c7630;

pub(super) fn basename(name: &str) -> Result<()> {
    if matches!(name, "" | "." | "..")
        || name.len() > 128
        || name.contains(['/', '\0'])
        || name
            .as_bytes()
            .get(..13)
            .is_some_and(|s| s.eq_ignore_ascii_case(b".vault-stage-"))
    {
        return Err(InvalidInput);
    }
    Ok(())
}

pub(super) struct Dir(pub(super) File);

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
    fn only(&self, names: &[&str]) -> Result<()> {
        let entries = fs::Dir::read_from(&self.0).map_err(access)?;
        for entry in entries {
            let item = entry.map_err(access)?;
            let name = item.file_name().to_bytes();
            require(matches!(name, b"." | b"..") || names.iter().any(|s| s.as_bytes() == name))?;
        }
        Ok(())
    }
    fn exact(&self, name: &str, len: usize) -> Result<Vec<u8>> {
        let mut bytes = Vec::with_capacity(len + 1);
        self.file(name)?
            .take(len as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Io)?;
        require(bytes.len() == len)?;
        Ok(bytes)
    }
    pub(super) fn layout(&self) -> Result<(Dir, ObjectId)> {
        self.only(&["config", "HEAD", "refs", "objects", "jv-tmp"])?;
        require(self.exact("config", CONFIG.len())? == CONFIG)?;
        require(self.exact("HEAD", HEAD.len())? == HEAD)?;
        self.dir("jv-tmp")?;
        let objects = self.dir("objects")?;
        objects.dir("info")?.only(&[])?;
        objects.dir("pack")?.only(&[])?;
        let refs = self.dir("refs")?;
        refs.only(&["heads", "tags"])?;
        refs.dir("tags")?.only(&[])?;
        let heads = refs.dir("heads")?;
        heads.only(&["vault"])?;
        let data = heads.exact("vault", 65)?;
        let hex = data.strip_suffix(b"\n").ok_or(Damaged)?;
        Ok((objects, graph::id(hex)?))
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

pub(super) fn qualify(path: &Path) -> Result<Dir> {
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
    probe(&parent).map_err(|_| UnsupportedStorage)?;
    Ok(parent)
}

fn probe(parent: &Dir) -> Result<()> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| Io)?;
    let name = format!(".vault-stage-{:032x}", u128::from_be_bytes(bytes));
    let stage = parent.mkdir(&name)?;
    let lock = stage.lock()?;
    require(matches!(stage.lock(), Err(Busy)))?;
    drop(lock);
    drop(stage.lock()?);
    let first = stage.mkdir("first")?;
    let second = stage.mkdir("second")?;
    for (dir, data) in [(&first, b'a'), (&second, b'b')] {
        let mut f = File::from(
            fs::openat(
                &dir.0,
                "ref",
                OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            )
            .map_err(access)?,
        );
        f.write_all(&[data]).map_err(|_| Io)?;
        f.sync_all().map_err(|_| Io)?;
        same(&f, &dir.file("ref")?)?;
    }
    fs::renameat(&first.0, "ref", &second.0, "ref").map_err(access)?;
    require(second.exact("ref", 1)? == b"a")?;
    for dir in [&first, &second] {
        dir.0.sync_all().map_err(|_| Io)?;
    }
    let rename =
        |to: &str| fs::renameat_with(&stage.0, "second", &stage.0, to, RenameFlags::NOREPLACE);
    require(rename("first") == Err(Errno::EXIST))?;
    rename("moved").map_err(access)?;
    same(&first.0, &stage.dir("first")?.0)?;
    same(&second.0, &stage.dir("moved")?.0)?;
    stage.0.sync_all().map_err(|_| Io)?;
    same(&stage.0, &parent.dir(&name)?.0)?;
    fs::unlinkat(&second.0, "ref", AtFlags::empty()).map_err(access)?;
    for dir in ["first", "moved"] {
        fs::unlinkat(&stage.0, dir, AtFlags::REMOVEDIR).map_err(access)?;
    }
    fs::unlinkat(&parent.0, &name, AtFlags::REMOVEDIR).map_err(access)?;
    parent.0.sync_all().map_err(|_| Io)
}

impl Dir {
    pub(super) fn absent(&self, name: &str) -> Result<bool> {
        match fs::statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => Ok(false),
            Err(Errno::NOENT) => Ok(true),
            Err(e) => Err(access(e)),
        }
    }

    pub(super) fn put(&self, name: &str, bytes: &[u8]) -> Result<File> {
        let flags =
            OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        let mut f =
            File::from(fs::openat(&self.0, name, flags, Mode::RUSR | Mode::WUSR).map_err(|_| Io)?);
        same(&f, &self.file(name)?)?;
        #[cfg(all(test, feature = "client-codec"))]
        tests::encrypted::exposure::observe(name, bytes);
        f.write_all(bytes).map_err(|_| Io)?;
        sync(&f)?;
        Ok(f)
    }

    pub(super) fn flush(&self, ids: &[ObjectId]) -> Result<()> {
        let objects = self.dir("objects")?;
        for id in ids {
            let hash = id.to_string();
            let bucket = objects.dir(&hash[..2])?;
            sync(&bucket.file(&hash[2..])?)?;
            sync(&bucket.0)?;
        }
        for name in ["info", "pack"] {
            sync(&objects.dir(name)?.0)?;
        }
        sync(&objects.0)?;
        for name in ["config", "HEAD"] {
            sync(&self.file(name)?)?;
        }
        self.flush_ref()
    }

    pub(super) fn flush_ref(&self) -> Result<()> {
        let refs = self.dir("refs")?;
        let heads = refs.dir("heads")?;
        sync(&heads.file("vault")?)?;
        sync(&heads.0)?;
        sync(&self.dir("jv-tmp")?.0)?;
        sync(&refs.dir("tags")?.0)?;
        sync(&refs.0)?;
        sync(&self.0)
    }
}
pub(super) fn sync(file: &File) -> Result<()> {
    #[cfg(test)]
    tests::publication::barrier(file)?;
    file.sync_all().map_err(|_| Io)
}

#[test]
fn release_while_a_child_still_holds_the_description() {
    let scratch = super::tests::Scratch::new();
    let dir = qualify(&scratch.0).unwrap();
    for unwind in [false, true] {
        let guard = dir.lock().unwrap();
        let inherited = guard.0.try_clone().unwrap();
        assert!(matches!(dir.lock(), Err(Busy)));
        // Failed acquisition must not release the first owner.
        assert!(matches!(dir.lock(), Err(Busy)));
        let exit = std::panic::catch_unwind(move || -> Result<()> {
            let _guard = guard;
            if unwind {
                panic!("held lock");
            }
            Err(Io)
        });
        if unwind {
            assert_eq!(exit.unwrap_err().downcast_ref::<&str>(), Some(&"held lock"));
        } else {
            assert_eq!(exit.unwrap(), Err(Io));
        }
        drop(dir.lock().unwrap());
        drop(inherited);
    }
}
