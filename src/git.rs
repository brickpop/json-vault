//! Bare repositories only. All references and objects are handled by gix.
pub(crate) mod compact;
mod pack;
use crate::{
    ObjectFormat, VaultError,
    files::{Content, Files},
};
use VaultError::*;
pub(crate) use gix::Repository;
use gix::{
    ObjectId,
    objs::{
        CommitRef, Kind, Tree, TreeRefIter,
        tree::{Entry, EntryKind},
    },
    refs::transaction::{PreviousValue, RefEdit},
};
use std::{
    collections::BTreeMap,
    fmt,
    fs::{self, File},
    io,
    path::Path,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CommitId(pub(crate) ObjectId);
impl fmt::Display for CommitId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

type Result<T> = std::result::Result<T, VaultError>;
const MAIN: &str = "refs/heads/main";
const LOCK: &str = "refs/heads/main.lock";
const META: usize = 64 * 1024;
const TREE: usize = 512 * 1024;
const MAX_ENTRIES: usize = 2049;
const MAX_PARTS: usize = 256;
// Each SHA-256 entry takes 48 bytes including mode, name and object ID.
const PART_TREE_BYTES: usize = MAX_PARTS * 48;
const MAX_DEPTH: usize = 16;
fn options(max: usize) -> gix::open::Options {
    gix::open::Options::isolated()
        .open_path_as_is(true)
        .strict_config(true)
        .config_overrides([
            "core.useReplaceRefs=false",
            "core.logAllRefUpdates=false",
            "core.bare=true",
            "core.sharedRepository=0600",
            "init.defaultBranch=main",
            &format!("gitoxide.objects.allocLimit={}", max),
        ])
}
fn check(path: &Path) -> Result<Option<fs::Metadata>> {
    match path.symlink_metadata() {
        Ok(m) if m.is_symlink() || !(m.is_dir() || m.is_file()) => Err(Unsupported),
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
pub struct Root {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    dir: File,
}

impl Root {
    pub fn owned(path: &Path) -> Result<Self> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use rustix::fs::{Mode, OFlags, open};
            use std::os::unix::fs::MetadataExt;
            let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::DIRECTORY | OFlags::CLOEXEC;
            let dir = File::from(open(path, flags, Mode::empty()).map_err(io::Error::from)?);
            let uid = rustix::process::geteuid().as_raw();
            #[cfg(test)]
            let uid = crate::vault::faults::EUID.get().unwrap_or(uid);
            if dir.metadata()?.uid() != uid {
                return Err(Io(io::ErrorKind::PermissionDenied));
            }
            Ok(Self { dir })
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = path;
            Ok(Self {})
        }
    }

    pub fn protect(self) -> Result<()> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            if self.dir.metadata()?.mode() & 0o7777 != 0o700 {
                #[cfg(test)]
                crate::vault::faults::hit("chmod")?;
                self.dir
                    .set_permissions(fs::Permissions::from_mode(0o700))?;
                if self.dir.metadata()?.mode() & 0o7777 != 0o700 {
                    return Err(Io(io::ErrorKind::PermissionDenied));
                }
            }
        }
        Ok(())
    }
}

// Open takes no writer lock. Another save may retire a temporary entry.
pub fn check_tree(path: &Path) -> Result<()> {
    let mut pending = vec![(path.to_owned(), 0)];
    while let Some((dir, depth)) = pending.pop() {
        let entries = match dir.read_dir() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            result => result?,
        };
        for entry in entries {
            let child = entry?.path();
            if depth == MAX_DEPTH {
                return Err(Unsupported);
            }
            if check(&child)?.is_some_and(|m| m.is_dir()) {
                pending.push((child, depth + 1));
            }
        }
    }
    Ok(())
}
pub fn inspect(path: &Path) -> Result<()> {
    if !check(path)?.is_some_and(|m| m.is_dir()) {
        return Err(NotFound);
    }
    for name in [
        "commondir",
        "gitdir",
        "config.worktree",
        "shallow",
        "reftable",
    ] {
        if check(&path.join(name))?.is_some() {
            return Err(Unsupported);
        }
    }
    if check(&path.join("objects/info/alternates"))?.is_some() {
        return Err(Unsupported);
    }
    for name in ["config", "HEAD", "packed-refs", MAIN] {
        if let Some(m) = check(&path.join(name))?
            && (!m.is_file() || m.len() > META as u64)
        {
            return Err(Unsupported);
        }
    }
    if !path.join("config").is_file() || !path.join("HEAD").is_file() {
        return Err(NotFound);
    }
    let data = fs::read(path.join("config"))?;
    let cfg = gix::config::File::from_bytes_no_includes(
        &data,
        gix::config::file::Metadata::api(),
        Default::default(),
    )
    .map_err(|_| Unsupported)?;
    if ["include", "includeIf"]
        .iter()
        .any(|name| cfg.sections_by_name(name).is_some())
        || cfg.boolean("core.bare").ok() != Some(Some(true))
        || cfg.string("core.worktree").is_some()
    {
        return Err(Unsupported);
    }
    if fs::read(path.join("HEAD"))?
        .strip_suffix(b"\n")
        .unwrap_or_default()
        != b"ref: refs/heads/main"
    {
        return Err(Unsupported);
    }
    Ok(())
}
fn lock_file(path: &Path, new: bool) -> Result<File> {
    let mut options = File::options();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    let file = options
        .create(true)
        .create_new(new)
        .read(true)
        .write(true)
        .open(path.join("vault.lock"));
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if let Err(e) = &file
        && e.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error())
    {
        return Err(Unsupported);
    }
    Ok(file?)
}

pub struct SaveLock(File);

impl Drop for SaveLock {
    fn drop(&mut self) {
        // A forked child can keep the file open until exec. Release the lock now.
        let _ = self.0.unlock();
    }
}

pub fn lock(path: &Path) -> Result<SaveLock> {
    inspect(path)?;
    let lock = lock_file(path, false)?;
    lock.try_lock().map_err(|e| match e {
        fs::TryLockError::WouldBlock => Busy,
        fs::TryLockError::Error(e) => e.into(),
    })?;
    Ok(SaveLock(lock))
}
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn rename_exclusive(from: &Path, to: &Path) -> rustix::io::Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE)
}

pub fn install(from: &Path, to: &Path) -> Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use rustix::io::Errno;
        match rename_exclusive(from, to) {
            Ok(()) => return Ok(()),
            Err(Errno::EXIST) => return Err(Exists),
            Err(Errno::NOSYS) => {}
            #[cfg(target_os = "linux")]
            Err(Errno::INVAL) => {}
            #[cfg(target_os = "macos")]
            Err(Errno::NOTSUP) => {}
            Err(e) => return Err(io::Error::from(e).into()),
        }
    }
    install_checked(from, to)
}

// Filesystems without exclusive rename only support a last existence check.
fn install_checked(from: &Path, to: &Path) -> Result<()> {
    match to.symlink_metadata() {
        Ok(_) => return Err(Exists),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(fs::rename(from, to)?)
}

pub fn init(path: &Path, format: ObjectFormat, max: usize) -> Result<Repository> {
    let hash = match format {
        ObjectFormat::Sha1 => gix::hash::Kind::Sha1,
        ObjectFormat::Sha256 => gix::hash::Kind::Sha256,
    };
    let repo = gix::ThreadSafeRepository::init_opts(
        path,
        gix::create::Kind::Bare,
        gix::create::Options {
            object_hash: Some(hash),
            ..Default::default()
        },
        options(max),
    )
    .map_err(io_error)?
    .to_thread_local();
    lock_file(path, true)?.sync_all()?;
    Ok(repo)
}
fn io_error(e: gix::Error) -> VaultError {
    Io(e.downcast_any_ref::<io::Error>()
        .map(io::Error::kind)
        .unwrap_or(io::ErrorKind::Other))
}
fn read_error(e: gix::Error) -> VaultError {
    match e.downcast_any_ref::<io::Error>() {
        Some(err) if err.kind() != io::ErrorKind::NotFound => Io(err.kind()),
        _ => Damaged,
    }
}
pub fn open(path: &Path, max: usize) -> Result<(Repository, CommitId)> {
    let repo = options(max).open(path).map_err(|e| match read_error(e) {
        Damaged => Unsupported,
        error => error,
    })?;
    let head = repo
        .find_reference(MAIN)
        .map_err(read_error)?
        .try_id()
        .ok_or(Unsupported)?
        .detach();
    Ok((repo, CommitId(head)))
}
pub(crate) fn loose(repo: &Repository, id: ObjectId) -> std::path::PathBuf {
    let hex = id.to_string();
    repo.git_dir()
        .join("objects")
        .join(&hex[..2])
        .join(&hex[2..])
}
#[cfg(test)]
thread_local! {pub(crate) static READS:std::cell::RefCell<Vec<ObjectId>>=const{std::cell::RefCell::new(Vec::new())};}
fn read(repo: &Repository, id: ObjectId, kind: Kind, max: usize) -> Result<Vec<u8>> {
    #[cfg(test)]
    READS.with_borrow_mut(|r| r.push(id));
    let header = repo.find_header(id).map_err(read_error)?;
    if header.size() > max as u64 {
        return Err(Limits);
    }
    let obj = repo.find_object(id).map_err(read_error)?;
    if obj.kind != kind
        || obj.data.len() as u64 != header.size()
        || gix::objs::compute_hash(id.kind(), kind, &obj.data).map_err(|_| Damaged)? != id
    {
        return Err(Damaged);
    }
    Ok(obj.detach().data)
}

pub struct SnapshotTree {
    head: CommitId,
    entries: BTreeMap<String, ObjectId>,
    pub parent: Option<CommitId>,
}
pub fn snapshot(repo: &Repository, head: CommitId) -> Result<SnapshotTree> {
    let data = read(repo, head.0, Kind::Commit, META)?;
    let commit = CommitRef::from_bytes(&data, head.0.kind()).map_err(|_| Damaged)?;
    if commit.parents.len() > 1 {
        return Err(Unsupported);
    }
    let tree = read(repo, commit.tree(), Kind::Tree, TREE)?;
    Ok(SnapshotTree {
        head,
        entries: parse_tree(&tree, head.0.kind(), true)?,
        parent: commit.parents().next().map(CommitId),
    })
}

fn parse_tree(
    bytes: &[u8],
    hash: gix::hash::Kind,
    root: bool,
) -> Result<BTreeMap<String, ObjectId>> {
    let tree = TreeRefIter::from_bytes(bytes, hash);
    let mut entries = BTreeMap::new();
    for entry in tree {
        let entry = entry.map_err(|_| Damaged)?;
        if entries.len() == (if root { MAX_ENTRIES } else { MAX_PARTS }) {
            return Err(Limits);
        }
        let name = std::str::from_utf8(entry.filename).map_err(|_| Damaged)?;
        if name.contains('/') {
            return Err(Damaged);
        }
        let id = entry.oid.to_owned();
        // A trailing slash gives Git's comparison order for directories.
        let key = if root && entry.mode == EntryKind::Tree.into() {
            format!("{name}/")
        } else if entry.mode == EntryKind::Blob.into() {
            name.to_owned()
        } else {
            return Err(Damaged);
        };
        if entries
            .last_key_value()
            .is_some_and(|(previous, _): (&String, _)| previous >= &key)
            || entries.insert(key, id).is_some()
        {
            return Err(Damaged);
        }
    }
    Ok(entries)
}

impl SnapshotTree {
    pub fn id(&self, name: &str) -> Result<ObjectId> {
        self.entries.get(name).copied().ok_or(Damaged)
    }

    pub fn file(&self, repo: &Repository, name: &str, max: usize) -> Result<Vec<u8>> {
        read(repo, self.id(name)?, Kind::Blob, max)
    }

    pub fn list(
        &mut self,
        repo: &Repository,
        mut remaining: usize,
        allowed: impl Fn(&str) -> bool,
    ) -> Result<()> {
        for (path, id) in std::mem::take(&mut self.entries) {
            let Some(name) = path.strip_suffix('/') else {
                self.entries.insert(path, id);
                continue;
            };
            if !allowed(name) || self.entries.contains_key(name) {
                return Err(Damaged);
            }
            let raw = read(repo, id, Kind::Tree, PART_TREE_BYTES)?;
            let children = parse_tree(&raw, id.kind(), false)?;
            if children.is_empty() {
                return Err(Damaged);
            }
            remaining = remaining.checked_sub(children.len()).ok_or(Limits)?;
            for (file, oid) in children {
                self.entries.insert(format!("{path}{file}"), oid);
            }
        }
        Ok(())
    }
    pub fn paths(&self) -> impl Iterator<Item = &String> {
        self.entries.keys()
    }
    pub fn files(
        &self,
        repo: &Repository,
        first: &str,
        mut left: usize,
    ) -> Result<BTreeMap<String, Vec<u8>>> {
        let mut files = BTreeMap::new();
        for path in self.paths().filter(|p| p.as_str() != first) {
            let bytes = self.file(repo, path, left)?;
            left -= bytes.len();
            files.insert(path.clone(), bytes);
        }
        Ok(files)
    }
}

pub fn directory(path: &Path) -> Result<()> {
    #[cfg(not(windows))]
    File::open(path)?.sync_all()?;
    #[cfg(windows)]
    let _ = path;
    Ok(())
}
fn sync_file(path: &Path) -> Result<()> {
    #[cfg(test)]
    crate::vault::faults::before_sync(path)?;
    // FlushFileBuffers needs write access. Unix loose objects are read-only.
    let file = File::options()
        .read(true)
        .write(!path.metadata()?.permissions().readonly())
        .open(path)?;
    file.sync_all()?;
    Ok(())
}
pub fn flush_tree(path: &Path) -> Result<()> {
    for e in path.read_dir()? {
        let e = e?;
        let path = e.path();
        let m = check(&path)?.ok_or(Damaged)?;
        if m.is_dir() {
            flush_tree(&path)?
        } else {
            sync_file(&path)?
        }
    }
    directory(path)
}

struct Batch<'a> {
    repo: &'a Repository,
    #[cfg(not(windows))]
    written: std::collections::BTreeSet<ObjectId>,
}

impl Batch<'_> {
    fn store(&mut self, kind: Kind, bytes: &[u8]) -> Result<ObjectId> {
        use gix::objs::Write;
        let repo = self.repo;
        let id = gix::objs::compute_hash(repo.object_hash(), kind, bytes).map_err(|_| Damaged)?;
        let existing = repo.has_object(id);
        if !existing {
            repo.objects.write_buf(kind, bytes).map_err(io_error)?;
        }
        // An interrupted save may have left an existing loose object unflushed.
        #[cfg(windows)]
        {
            let path = loose(repo, id);
            // Git for Windows can supply read-only objects. FlushFileBuffers
            // requires write access. Our own loose objects are writable.
            if !existing || check(&path)?.is_some_and(|m| !m.permissions().readonly()) {
                sync_file(&path)?;
            }
        }
        #[cfg(not(windows))]
        self.written.insert(id);
        Ok(id)
    }

    fn object(&mut self, value: impl gix::objs::WriteTo) -> Result<ObjectId> {
        let mut bytes = Vec::new();
        value.write_to(&mut bytes)?;
        self.store(value.kind(), &bytes)
    }

    #[cfg(not(windows))]
    fn flush(self) -> Result<()> {
        let mut folders = std::collections::BTreeSet::new();
        for id in self.written {
            let path = loose(self.repo, id);
            if path.try_exists()? {
                sync_object_path(&path, false)?;
                folders.insert(path.parent().unwrap().to_owned());
            }
        }
        for folder in folders {
            sync_object_path(&folder, false)?;
        }
        sync_object_path(&self.repo.git_dir().join("objects"), true)
    }
}

// On macOS hand each write to the drive, then empty its cache once for the batch.
#[cfg(not(windows))]
fn sync_object_path(path: &Path, _last: bool) -> Result<()> {
    #[cfg(test)]
    crate::vault::faults::before_sync(path)?;
    let file = File::open(path)?;
    #[cfg(target_os = "macos")]
    if _last {
        rustix::io::retry_on_intr(|| rustix::fs::fcntl_fullfsync(&file))
    } else {
        rustix::io::retry_on_intr(|| rustix::fs::fsync(&file))
    }
    .map_err(io::Error::from)?;
    #[cfg(not(target_os = "macos"))]
    file.sync_all()?;
    #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
    tests::record(path, _last);
    Ok(())
}

pub fn publish(repo: &Repository, prior: Option<&SnapshotTree>, files: &Files) -> Result<CommitId> {
    publish_on(repo, prior, prior.map(|t| t.head), files)
}

pub fn publish_on(
    repo: &Repository,
    prior: Option<&SnapshotTree>,
    expected: Option<CommitId>,
    files: &Files,
) -> Result<CommitId> {
    let mut batch = Batch {
        repo,
        #[cfg(not(windows))]
        written: Default::default(),
    };
    let mut entries = vec![];
    let mut folders = BTreeMap::<&str, Vec<Entry>>::new();
    for (path, data) in files {
        let (target, name) = match path.split_once('/') {
            Some((dir, name)) => (folders.entry(dir).or_default(), name),
            None => (&mut entries, path.as_str()),
        };
        if name.contains('/') {
            return Err(Damaged);
        }
        let oid = match data {
            Content::Bytes(bytes) => batch.store(Kind::Blob, bytes)?,
            Content::Unchanged => {
                let id = prior.ok_or(Damaged)?.id(path)?;
                repo.find_header(id).map_err(read_error)?;
                id
            }
        };
        target.push(Entry {
            mode: EntryKind::Blob.into(),
            filename: name.into(),
            oid,
        });
    }
    for (name, children) in folders {
        let oid = batch.object(Tree { entries: children })?;
        entries.push(Entry {
            mode: EntryKind::Tree.into(),
            filename: name.into(),
            oid,
        });
    }
    entries.sort();
    #[cfg(test)]
    crate::vault::faults::hit("objects")?;
    let tree = batch.object(Tree { entries })?;
    let signature = gix::actor::Signature {
        name: "JSON Vault".into(),
        email: "vault@json-vault.invalid".into(),
        #[cfg(not(test))]
        time: gix::date::Time::now_utc(),
        #[cfg(test)]
        time: gix::date::Time {
            seconds: 1_750_000_000,
            offset: 0,
        },
    };
    let commit = batch.object(gix::objs::Commit {
        tree,
        parents: prior.into_iter().map(|tree| tree.head.0).collect(),
        author: signature.clone(),
        committer: signature,
        encoding: None,
        extra_headers: vec![],
        message: "Save\n".into(),
    })?;
    #[cfg(not(windows))]
    batch.flush()?;
    // Finish all object and directory flushes before reading the graph back.
    // Reused parts were verified at open or at the last save.
    let mut verified = snapshot(repo, CommitId(commit))?;
    verified.list(repo, files.len(), |_| true)?;
    if verified.parent != prior.map(|tree| tree.head) || verified.entries.len() != files.len() {
        return Err(Damaged);
    }
    for (name, data) in files {
        match data {
            Content::Unchanged => {
                if verified.id(name)? != prior.ok_or(Damaged)?.id(name)? {
                    return Err(Damaged);
                }
            }
            Content::Bytes(bytes) => {
                if verified.file(repo, name, bytes.len())? != *bytes {
                    return Err(Damaged);
                }
            }
        }
    }
    move_main(repo, expected, CommitId(commit))
}

pub fn move_main(repo: &Repository, prior: Option<CommitId>, next: CommitId) -> Result<CommitId> {
    let expected = match prior {
        Some(head) => PreviousValue::MustExistAndMatch(head.0.into()),
        None => PreviousValue::MustNotExist,
    };
    let edit = RefEdit::update(MAIN.try_into().unwrap(), next.0, expected, "Save");
    use gix::lock::acquire::Fail;
    let stale = repo.git_dir().join(LOCK);
    if stale.try_exists()? {
        fs::remove_file(stale)?;
    }
    let tx = repo
        .refs
        .transaction()
        .prepare([edit], Fail::Immediately, Fail::Immediately)
        .map_err(|e| {
            if repo
                .find_reference(MAIN)
                .ok()
                .and_then(|r| r.try_id().map(|id| CommitId(id.detach())))
                != prior
            {
                Conflict
            } else {
                io_error(e)
            }
        })?;
    let prepared = File::options()
        .write(true)
        .open(repo.git_dir().join(LOCK))?;
    prepared.sync_all()?;
    drop(prepared);
    #[cfg(test)]
    crate::vault::faults::hit("prepared")?;
    tx.commit(None).map_err(io_error)?;
    Ok(next)
}

#[cfg(feature = "remote")]
pub(crate) mod remote;
#[cfg(test)]
mod tests;
