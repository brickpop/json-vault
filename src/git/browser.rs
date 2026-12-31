//! Browser packs and the Git objects retained for the next fetch.
use crate::VaultError;
use VaultError::*;
use gix_hash::{self as hash, Kind as Hash, ObjectId};
use gix_object::Kind;
use gix_pack::data::{self, decode::entry::ResolvedBase, entry::Header};
use gix_zlib as zlib;
use std::{
    collections::{BTreeMap, HashMap},
    io,
};
#[path = "pack.rs"]
mod pack;
#[cfg(test)]
#[path = "browser/tests.rs"]
mod tests;

use crate::files::{Content, Files};
use gix_actor as actor;
use gix_object::{
    self as objs, CommitRef, Tree, TreeRefIter,
    tree::{Entry, EntryKind},
};
use std::fmt;
#[path = "graph.rs"]
mod graph;
pub use graph::CommitId;
pub(crate) use graph::SnapshotTree;
pub(crate) use graph::snapshot;

#[path = "browser/http.rs"]
mod http;
#[path = "wire.rs"]
mod wire;
use graph::MAIN;
#[path = "address.rs"]
pub(crate) mod remote;
use std::sync::Arc;

type Result<T> = std::result::Result<T, VaultError>;
const MAX_COUNT: u32 = 500_000;
const OBJECT: usize = 64 << 20;
const UNPACKED: u64 = 4 << 30;
const PACK: usize = 256 << 20;

type Objects = BTreeMap<ObjectId, (Kind, Arc<Vec<u8>>)>;
pub(crate) struct Repository {
    prior: Option<Arc<Objects>>,
    pack: data::File<Vec<u8>>,
    offsets: HashMap<ObjectId, u64>,
}

impl Repository {
    fn parse(bytes: Vec<u8>, hash: Hash) -> Result<Self> {
        if bytes.len() > PACK {
            return Err(Limits);
        }
        let end = bytes
            .len()
            .checked_sub(hash.len_in_bytes())
            .ok_or(Damaged)?;
        let mut digest = hash::hasher(hash);
        digest.update(&bytes[..end]);
        if digest.try_finalize().map_err(|_| Damaged)?.as_bytes() != &bytes[end..] {
            return Err(Damaged);
        }
        let mut entries = Vec::new();
        pack::scan(
            &mut bytes.as_slice(),
            bytes.len() as u64,
            hash,
            OBJECT as u64,
            UNPACKED,
            |offset| {
                entries.push(offset);
                Ok(())
            },
        )?;
        let pack = data::File::from_data(bytes, "memory.pack".into(), hash)
            .map_err(|_| Damaged)?
            .with_alloc_limit_bytes(Some(PACK));
        let mut repo = Self {
            prior: None,
            pack,
            offsets: HashMap::new(),
        };
        // A base can appear later in the response. Resolve an entry only when
        // its base is known, without keeping the inflated history in memory.
        let mut ready = Vec::new();
        let mut by_id: HashMap<ObjectId, Vec<u64>> = HashMap::new();
        let mut by_offset: HashMap<u64, Vec<u64>> = HashMap::new();
        for &offset in &entries {
            match repo.pack.entry(offset).map_err(|_| Damaged)?.header {
                Header::RefDelta { base_id } => by_id.entry(base_id).or_default().push(offset),
                Header::OfsDelta { base_distance } => by_offset
                    .entry(offset.checked_sub(base_distance).ok_or(Damaged)?)
                    .or_default()
                    .push(offset),
                _ => ready.push((offset, 0u16)),
            }
        }
        let mut out = Vec::new();
        let mut left = entries.len();
        while let Some((offset, depth)) = ready.pop() {
            // decode_entry follows the entire base chain for each child.
            if depth > 256 {
                return Err(Limits);
            }
            let kind = repo.decode(offset, &mut out)?;
            let id = gix_object::compute_hash(hash, kind, &out).map_err(|_| Damaged)?;
            repo.offsets.entry(id).or_insert(offset);
            if let Some(children) = by_id.remove(&id) {
                ready.extend(children.into_iter().map(|pos| (pos, depth + 1)))
            }
            if let Some(children) = by_offset.remove(&offset) {
                ready.extend(children.into_iter().map(|pos| (pos, depth + 1)))
            }
            left -= 1;
        }
        if left != 0 {
            return Err(Damaged);
        }
        Ok(repo)
    }

    fn decode(&self, offset: u64, out: &mut Vec<u8>) -> Result<Kind> {
        let entry = self.pack.entry(offset).map_err(|_| Damaged)?;
        let result = self
            .pack
            .decode_entry(
                entry,
                out,
                &mut zlib::Inflate::default(),
                &|id, _| {
                    self.offsets
                        .get(id)
                        .map(|pos| self.pack.entry(*pos).map(ResolvedBase::InPack))
                        .transpose()
                },
                &mut gix_pack::cache::Never,
            )
            .map_err(|_| Damaged)?;
        if out.len() > OBJECT {
            return Err(Limits);
        }
        Ok(result.kind)
    }
}
fn read(repo: &Repository, id: ObjectId, kind: Kind, max: usize) -> Result<Vec<u8>> {
    if let Some((stored, bytes)) = repo.prior.as_ref().and_then(|objects| objects.get(&id)) {
        if *stored != kind {
            return Err(Damaged);
        }
        if bytes.len() > max {
            return Err(Limits);
        }
        return Ok(bytes.as_ref().clone());
    }
    let mut out = vec![];
    if repo.decode(*repo.offsets.get(&id).ok_or(Damaged)?, &mut out)? != kind {
        return Err(Damaged);
    }
    if out.len() > max {
        return Err(Limits);
    }
    Ok(out)
}
struct Batch<'a> {
    hash: Hash,
    records: &'a mut Objects,
    remaining: u64,
}
impl Batch<'_> {
    fn store(&mut self, kind: Kind, bytes: &[u8]) -> Result<ObjectId> {
        if bytes.len() > OBJECT {
            return Err(Limits);
        }
        let id = objs::compute_hash(self.hash, kind, bytes).map_err(|_| Damaged)?;
        let count = self.records.len();
        if let std::collections::btree_map::Entry::Vacant(slot) = self.records.entry(id) {
            if count >= MAX_COUNT as usize {
                return Err(Limits);
            }
            self.remaining = self
                .remaining
                .checked_sub(bytes.len() as u64)
                .ok_or(Limits)?;
            slot.insert((kind, Arc::new(bytes.to_owned())));
        }
        Ok(id)
    }
    fn reuse(&self, _id: ObjectId) -> Result<()> {
        Ok(())
    }
}
// Keep only the selected snapshot. Unchanged parts share storage with the
// last confirmed version while a new version awaits acknowledgement.
#[derive(Clone)]
pub(crate) struct Version {
    tree: Arc<SnapshotTree>,
    objects: Arc<Objects>,
}
impl Version {
    pub fn parent(&self) -> Option<CommitId> {
        self.tree.parent
    }
    pub fn head(&self) -> CommitId {
        self.tree.head
    }
    // Git can omit every object in a snapshot advertised as "have",
    // including complete unchanged subtrees.
    pub fn retain(repo: &Repository, tree: SnapshotTree) -> Result<Self> {
        let mut objects = Objects::new();
        let mut keep = |id, kind, max| -> Result<Arc<Vec<u8>>> {
            let bytes = if let Some((_, bytes)) = repo.prior.as_ref().and_then(|map| map.get(&id)) {
                bytes.clone()
            } else {
                Arc::new(read(repo, id, kind, max)?)
            };
            objects.insert(id, (kind, bytes.clone()));
            Ok(bytes)
        };
        let hash = tree.head.0.kind();
        let commit = keep(tree.head.0, Kind::Commit, graph::META)?;
        let root = CommitRef::from_bytes(&commit, hash)
            .map_err(|_| Damaged)?
            .tree();
        let raw = keep(root, Kind::Tree, graph::TREE)?;
        for (path, id) in graph::parse_tree(&raw, hash, true)? {
            if path.ends_with('/') {
                keep(id, Kind::Tree, graph::PART_TREE_BYTES)?;
            }
        }
        for &id in tree.entries.values() {
            keep(id, Kind::Blob, OBJECT)?;
        }
        Ok(Self {
            tree: Arc::new(tree),
            objects: Arc::new(objects),
        })
    }
    pub fn file(&self, name: &str, max: usize) -> Result<Vec<u8>> {
        let (_, bytes) = self.objects.get(&self.tree.id(name)?).ok_or(Damaged)?;
        if bytes.len() > max {
            return Err(Limits);
        }
        Ok(bytes.as_ref().clone())
    }
}
impl Repository {
    // Walk only commit links until the exact advertised boundary. A sent
    // commit is evidence only if it lies on this path.
    pub fn history(
        &mut self,
        tip: CommitId,
        base: &Version,
        sent: Option<CommitId>,
    ) -> Result<bool> {
        self.prior = Some(base.objects.clone());
        let mut current = tip;
        let mut arrived = false;
        for _ in 0..self.offsets.len() {
            let bytes = read(self, current.0, Kind::Commit, graph::META)?;
            let commit = CommitRef::from_bytes(&bytes, current.0.kind()).map_err(|_| Damaged)?;
            if commit.parents.len() > 1 {
                return Err(Unsupported);
            }
            arrived |= sent == Some(current);
            current = commit.parents().next().map(CommitId).ok_or(Unrelated)?;
            if current == base.head() {
                return Ok(arrived);
            }
        }
        Err(Damaged)
    }
}
pub(crate) struct Upload {
    pub version: Version,
    bytes: Vec<u8>,
}
struct Output {
    bytes: Vec<u8>,
    remaining: usize,
}
impl io::Write for Output {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() > self.remaining {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.remaining -= buf.len();
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
pub(crate) fn prepare(hash: Hash, prior: Option<&Version>, files: Files) -> Result<Upload> {
    let mut records = BTreeMap::new();
    let mut batch = Batch {
        hash,
        records: &mut records,
        remaining: UNPACKED,
    };
    let head = CommitId(batch.build(prior.map(|v| v.tree.as_ref()), &files)?);
    let mut output = Output {
        bytes: http::command(prior.map(Version::head), head),
        remaining: PACK,
    };
    let mut pack = pack::start(&mut output, hash, records.len())?;
    for (kind, bytes) in records.values() {
        pack::entry(
            match kind {
                Kind::Tree => Header::Tree,
                Kind::Commit => Header::Commit,
                Kind::Blob => Header::Blob,
                _ => return Err(Damaged),
            },
            bytes,
            &mut pack,
        )
        .map_err(size_error)?;
    }
    pack::finish(pack).map_err(size_error)?;
    let mut entries = BTreeMap::new();
    for (path, content) in files {
        let id = match content {
            Content::Bytes(bytes) => {
                objs::compute_hash(hash, Kind::Blob, &bytes).map_err(|_| Damaged)?
            }
            Content::Unchanged => {
                let prior = prior.ok_or(Damaged)?;
                let id = prior.tree.id(&path)?;
                records.insert(id, prior.objects.get(&id).ok_or(Damaged)?.clone());
                id
            }
        };
        entries.insert(path, id);
    }
    let tree = SnapshotTree {
        head,
        parent: prior.map(Version::head),
        entries,
    };
    Ok(Upload {
        version: Version {
            tree: Arc::new(tree),
            objects: Arc::new(records),
        },
        bytes: output.bytes,
    })
}
fn size_error(e: VaultError) -> VaultError {
    if e == Io(io::ErrorKind::FileTooLarge) {
        Limits
    } else {
        e
    }
}
