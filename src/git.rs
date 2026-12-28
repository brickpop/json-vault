//! Bare repositories only. All references and objects are handled by gix.
use crate::{
    Author, CommitId, ObjectFormat, VaultError,
    codec::{self, Image},
};
use VaultError::*;
use gix::{
    ObjectId, Repository,
    objs::{
        CommitRef, Kind, Tree, TreeRef,
        tree::{Entry, EntryKind},
    },
    refs::transaction::{PreviousValue, RefEdit},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io,
    path::Path,
};
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) mod permissions;
type Result<T> = std::result::Result<T, VaultError>;
const MAIN: &str = "refs/heads/main";
const LOCK: &str = "refs/heads/main.lock";
const META: usize = 64 * 1024;
fn options() -> gix::open::Options {
    gix::open::Options::isolated()
        .open_path_as_is(true)
        .strict_config(true)
        .config_overrides([
            "core.useReplaceRefs=false",
            "core.logAllRefUpdates=false",
            "core.bare=true",
            "init.defaultBranch=main",
            &format!(
                "gitoxide.objects.allocLimit={}",
                codec::stored_limit(1_000_000, true)
            ),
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
fn inspect(path: &Path) -> Result<()> {
    check(path)?;
    if !path.is_dir() {
        return Err(NotFound);
    }
    for entry in path.read_dir()? {
        check(&entry?.path())?;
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
    for dir in [
        "refs",
        "refs/heads",
        "objects",
        "objects/info",
        "objects/pack",
        "logs",
        "logs/refs",
        "logs/refs/heads",
    ] {
        let dir = path.join(dir);
        if check(&dir)?.is_some() {
            for entry in dir.read_dir()? {
                check(&entry?.path())?;
            }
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
pub fn lock(path: &Path) -> Result<File> {
    inspect(path)?;
    let lock = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.join("vault.lock"))?;
    lock.try_lock().map_err(|e| match e {
        fs::TryLockError::WouldBlock => Busy,
        fs::TryLockError::Error(e) => e.into(),
    })?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    permissions::restrict(&lock)?;
    Ok(lock)
}
pub fn init(path: &Path, format: ObjectFormat) -> Result<Repository> {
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
        options(),
    )
    .map_err(io_error)?
    .to_thread_local();
    File::create_new(path.join("vault.lock"))?.sync_all()?;
    Ok(repo)
}
fn io_error(e: gix::Error) -> VaultError {
    Io(e.downcast_any_ref::<io::Error>()
        .map(io::Error::kind)
        .unwrap_or(io::ErrorKind::Other))
}
pub fn open(path: &Path) -> Result<(Repository, CommitId)> {
    inspect(path)?;
    let repo = options().open(path).map_err(|_| Unsupported)?;
    let head = repo
        .find_reference(MAIN)
        .map_err(|_| Damaged)?
        .try_id()
        .ok_or(Unsupported)?
        .detach();
    Ok((repo, CommitId(head)))
}
fn loose(repo: &Repository, id: ObjectId) -> std::path::PathBuf {
    let hex = id.to_string();
    repo.git_dir()
        .join("objects")
        .join(&hex[..2])
        .join(&hex[2..])
}
#[cfg(test)]
thread_local! {static READS:std::cell::RefCell<Vec<ObjectId>>=const{std::cell::RefCell::new(Vec::new())};}
fn read(repo: &Repository, id: ObjectId, kind: Kind, max: usize) -> Result<Vec<u8>> {
    #[cfg(test)]
    READS.with_borrow_mut(|r| r.push(id));
    let path = loose(repo, id);
    check(path.parent().unwrap())?;
    check(&path)?;
    let header = repo.find_header(id).map_err(|_| Damaged)?;
    if header.size() > max as u64 {
        return Err(Limits);
    }
    let obj = repo.find_object(id).map_err(|_| Damaged)?;
    if obj.kind != kind
        || obj.data.len() as u64 != header.size()
        || gix::objs::compute_hash(id.kind(), kind, &obj.data).map_err(|_| Damaged)? != id
    {
        return Err(Damaged);
    }
    Ok(obj.detach().data)
}

pub struct SnapshotTree {
    entries: BTreeMap<String, ObjectId>,
    parent: Option<CommitId>,
}
pub fn snapshot(repo: &Repository, head: CommitId) -> Result<SnapshotTree> {
    let data = read(repo, head.0, Kind::Commit, META)?;
    let commit = CommitRef::from_bytes(&data, head.0.kind()).map_err(|_| Damaged)?;
    if commit.parents.len() > 1 {
        return Err(Unsupported);
    }
    let tree = read(repo, commit.tree(), Kind::Tree, codec::MANIFEST)?;
    let tree = TreeRef::from_bytes(&tree, head.0.kind()).map_err(|_| Damaged)?;
    let mut entries = BTreeMap::new();
    for entry in tree.entries {
        let name = std::str::from_utf8(entry.filename).map_err(|_| Damaged)?;
        let id = entry.oid.to_owned();
        let file = loose(repo, id);
        check(file.parent().unwrap())?;
        check(&file)?;
        if entry.mode != EntryKind::Blob.into()
            || entries
                .last_key_value()
                .is_some_and(|(previous, _): (&String, _)| previous.as_str() >= name)
            || entries.insert(name.to_owned(), id).is_some()
        {
            return Err(Damaged);
        }
    }
    Ok(SnapshotTree {
        entries,
        parent: commit.parents().next().map(CommitId),
    })
}
pub type Reused = BTreeMap<String, ObjectId>;
impl SnapshotTree {
    /// Select old encrypted lines only for collections being edited. Unchanged
    /// slots carry no payload. Their verified Git IDs go directly into the tree.
    pub fn select(
        &self,
        repo: &Repository,
        manifest: &[u8],
        view: &crate::View,
        upgrade: bool,
    ) -> Result<(Image, Reused)> {
        let mut reused = Reused::new();
        let mut blobs = Vec::new();
        if !upgrade {
            let changed: BTreeSet<_> = view.0.dirty.iter().map(|k| &k.0).collect();
            let (names, encrypted) = codec::inventory(manifest)?;
            let mut left = codec::stored_limit(view.0.limits.rows, encrypted);
            for name in names {
                let id = *self.entries.get(&format!("{name}.jsonl")).ok_or(Damaged)?;
                let bytes = if !changed.contains(&name) {
                    reused.insert(name, id);
                    Vec::new()
                } else if encrypted {
                    let data = read(repo, id, Kind::Blob, left)?;
                    left -= data.len();
                    data
                } else {
                    Vec::new()
                };
                blobs.push(bytes.into());
            }
        }
        Ok((
            Image {
                manifest: manifest.to_vec(),
                blobs,
            },
            reused,
        ))
    }
}

pub fn load(repo: &Repository, head: CommitId, rows: usize) -> Result<(Image, Option<CommitId>)> {
    let SnapshotTree {
        mut entries,
        parent,
    } = snapshot(repo, head)?;
    let manifest = read(
        repo,
        entries.remove("manifest").ok_or(Damaged)?,
        Kind::Blob,
        codec::MANIFEST,
    )?;
    let (names, encrypted) = codec::inventory(&manifest)?;
    if names.len() != entries.len() {
        return Err(Damaged);
    }
    let mut left = codec::stored_limit(rows, encrypted);
    let mut blobs = Vec::new();
    for name in names {
        let id = entries
            .remove(format!("{name}.jsonl").as_str())
            .ok_or(Damaged)?;
        let data = read(repo, id, Kind::Blob, left)?;
        left -= data.len();
        blobs.push(data.into());
    }
    Ok((Image { manifest, blobs }, parent))
}

pub fn directory(path: &Path) -> Result<()> {
    #[cfg(not(windows))]
    File::open(path)?.sync_all()?;
    #[cfg(windows)]
    let _ = path;
    Ok(())
}
// Try to restrict only internal directories. The caller owns the parent.
pub fn private_directory(path: &Path) -> Result<()> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let dir = File::open(path)?;
        permissions::restrict(&dir)?;
        dir.sync_all()?;
        Ok(())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    directory(path)
}
fn sync_file(path: &Path) -> Result<()> {
    #[cfg(test)]
    crate::vault::faults::before_sync(path)?;
    // FlushFileBuffers needs write access. Unix loose objects are read-only.
    let file = File::options()
        .read(true)
        .write(!path.metadata()?.permissions().readonly())
        .open(path)?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    permissions::restrict(&file)?;
    file.sync_all()?;
    Ok(())
}
pub fn flush_tree(path: &Path) -> Result<()> {
    for e in path.read_dir()? {
        let e = e?;
        if e.file_type()?.is_dir() {
            flush_tree(&e.path())?
        } else {
            sync_file(&e.path())?
        }
    }
    private_directory(path)
}

struct Publication<'a> {
    repo: &'a Repository,
    packed: BTreeSet<ObjectId>,
    flushed: BTreeSet<ObjectId>,
}
impl Publication<'_> {
    fn flush(&mut self, id: ObjectId) -> Result<ObjectId> {
        if self.flushed.insert(id) {
            let path = loose(self.repo, id);
            if check(&path)?.is_some() {
                sync_file(&path)?;
                private_directory(path.parent().unwrap())?;
            } else {
                self.packed.insert(id);
            }
        }
        Ok(id)
    }
    /// Look up packed-only IDs without inflating the unchanged blobs.
    fn flush_packs(self) -> Result<()> {
        if self.packed.is_empty() {
            return Ok(());
        }
        let dir = self.repo.git_dir().join("objects/pack");
        if check(&dir)?.is_none() {
            return Err(Damaged);
        }
        let mut pending = self.packed.clone();
        for entry in dir.read_dir()? {
            let index = entry?.path();
            if index.extension().is_none_or(|ext| ext != "idx") {
                continue;
            }
            let pack = index.with_extension("pack");
            if check(&pack)?.is_none() {
                continue;
            }
            let file = gix::odb::pack::index::File::at(&index, self.repo.object_hash())
                .map_err(|_| Damaged)?;
            // An ID can occur in multiple packs. Cover every matching pair
            // independently of the order in which gix finds them.
            let mut used = false;
            for id in &self.packed {
                if file.lookup(id).is_some() {
                    pending.remove(id);
                    used = true;
                }
            }
            if !used {
                continue;
            }
            #[cfg(test)]
            crate::vault::faults::hit("pack")?;
            sync_file(&pack)?;
            #[cfg(test)]
            crate::vault::faults::hit("index")?;
            sync_file(&index)?;
        }
        if !pending.is_empty() {
            return Err(Damaged);
        }
        #[cfg(test)]
        crate::vault::faults::hit("pack-dir")?;
        directory(&dir)
    }
    fn store(&mut self, kind: Kind, bytes: &[u8]) -> Result<ObjectId> {
        let repo = self.repo;
        use gix::objs::Write;
        let id = gix::objs::compute_hash(repo.object_hash(), kind, bytes).map_err(|_| Damaged)?;
        let path = loose(repo, id);
        let folder = path.parent().unwrap();
        check(folder)?;
        check(&path)?;
        if !repo.has_object(id) {
            repo.objects.write_buf(kind, bytes).map_err(io_error)?;
        }
        self.flush(id)
    }
    fn object(&mut self, value: impl gix::objs::WriteTo) -> Result<ObjectId> {
        let mut data = vec![];
        value.write_to(&mut data)?;
        self.store(value.kind(), &data)
    }
}
pub fn publish(
    repo: &Repository,
    prior: Option<CommitId>,
    files: &Image,
    author: &Author,
    reused: &Reused,
) -> Result<CommitId> {
    let mut publication = Publication {
        repo,
        packed: BTreeSet::new(),
        flushed: BTreeSet::new(),
    };
    let mut entries = vec![];
    let (names, _) = codec::inventory(&files.manifest)?;
    for (name, data) in names.iter().zip(&files.blobs) {
        entries.push(Entry {
            mode: EntryKind::Blob.into(),
            filename: format!("{name}.jsonl").into(),
            oid: match reused.get(name) {
                Some(id) => publication.flush(*id)?,
                None => publication.store(Kind::Blob, data)?,
            },
        });
    }
    entries.push(Entry {
        mode: EntryKind::Blob.into(),
        filename: "manifest".into(),
        oid: publication.store(Kind::Blob, &files.manifest)?,
    });
    entries.sort();
    #[cfg(test)]
    crate::vault::faults::hit("objects")?;
    let tree = publication.object(Tree { entries })?;
    let signature = gix::actor::Signature {
        name: author.name.as_str().into(),
        email: author.email.as_str().into(),
        #[cfg(not(test))]
        time: gix::date::Time::now_utc(),
        #[cfg(test)]
        time: gix::date::Time {
            seconds: 1_750_000_000,
            offset: 0,
        },
    };
    let commit = publication.object(gix::objs::Commit {
        tree,
        parents: prior.into_iter().map(|id| id.0).collect(),
        author: signature.clone(),
        committer: signature,
        encoding: None,
        extra_headers: vec![],
        message: "Save\n".into(),
    })?;
    publication.flush_packs()?;
    directory(&repo.git_dir().join("objects"))?;
    // Finish all object and directory flushes before reading the graph back.
    // Includes objects that gix skipped because their IDs already existed.
    let verified = snapshot(repo, CommitId(commit))?;
    if read(
        repo,
        *verified.entries.get("manifest").ok_or(Damaged)?,
        Kind::Blob,
        files.manifest.len(),
    )? != files.manifest
    {
        return Err(Damaged);
    }
    for (name, data) in names.iter().zip(&files.blobs) {
        let id = *verified
            .entries
            .get(&format!("{name}.jsonl"))
            .ok_or(Damaged)?;
        if let Some(expected) = reused.get(name) {
            if id != *expected {
                return Err(Damaged);
            }
            continue;
        }
        if read(repo, id, Kind::Blob, data.len())?.as_slice() != data.as_slice() {
            return Err(Damaged);
        }
    }
    let expected = match prior {
        Some(head) => PreviousValue::MustExistAndMatch(head.0.into()),
        None => PreviousValue::MustNotExist,
    };
    let edit = RefEdit::update(MAIN.try_into().unwrap(), commit, expected, "Save");
    use gix::lock::acquire::Fail;
    let stale = repo.git_dir().join(LOCK);
    if check(&stale)?.is_some() {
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
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    permissions::restrict(&prepared)?;
    prepared.sync_all()?;
    drop(prepared);
    #[cfg(test)]
    crate::vault::faults::hit("prepared")?;
    tx.commit(None).map_err(io_error)?;
    Ok(CommitId(commit))
}

#[cfg(test)]
mod tests;
