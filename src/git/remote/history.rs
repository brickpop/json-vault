use super::*;
use gix_pack::data::entry::Header;
use std::collections::HashMap;
// A root and a collection tree have different depth and entry limits.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Item {
    Commit,
    Root,
    Folder,
    Blob,
}

/// Walk commits and their two tree levels once. Keep only IDs until upload.
#[derive(Default)]
pub(super) struct History(HashMap<ObjectId, Item>);
impl History {
    pub fn contains_commit(&self, id: ObjectId) -> bool {
        self.0.get(&id) == Some(&Item::Commit)
    }
    pub fn walk(
        repo: &Repository,
        tip: ObjectId,
        stop: Option<ObjectId>,
        max: usize,
    ) -> Result<Self> {
        let mut history = Self::default();
        let mut current = Some(tip);
        while current != stop {
            let id = current.ok_or(Conflict)?;
            if history.0.insert(id, Item::Commit).is_some() {
                return Err(Damaged);
            }
            let raw = read(repo, id, Kind::Commit, META)?;
            let commit = CommitRef::from_bytes(&raw, id.kind()).map_err(|_| Damaged)?;
            if commit.parents.len() > 1 {
                return Err(Unsupported);
            }
            current = commit.parents().next();
            history.tree(repo, commit.tree(), true, max)?;
        }
        // The peer already has everything referenced by the common tip.
        if let Some(base) = stop {
            let raw = read(repo, base, Kind::Commit, META)?;
            let mut have = Self::default();
            have.tree(
                repo,
                CommitRef::from_bytes(&raw, base.kind())
                    .map_err(|_| Damaged)?
                    .tree(),
                true,
                max,
            )?;
            history.0.retain(|id, _| !have.0.contains_key(id));
        }
        Ok(history)
    }
    fn tree(&mut self, repo: &Repository, id: ObjectId, root: bool, max: usize) -> Result<()> {
        let role = if root { Item::Root } else { Item::Folder };
        if let Some(kind) = self.0.insert(id, role) {
            return if kind == role { Ok(()) } else { Err(Damaged) };
        }
        let bytes = read(
            repo,
            id,
            Kind::Tree,
            if root { TREE } else { PART_TREE_BYTES },
        )?;
        let entries = parse_tree(&bytes, id.kind(), root)?;
        if entries.is_empty() {
            return Err(Damaged);
        }
        for (name, &oid) in &entries {
            if name.ends_with('/') {
                if entries.contains_key(name.trim_end_matches('/')) {
                    return Err(Damaged);
                }
                self.tree(repo, oid, false, max)?;
            } else if let Some(kind) = self.0.insert(oid, Item::Blob) {
                if kind != Item::Blob {
                    return Err(Damaged);
                }
            } else {
                let info = repo.find_header(oid).map_err(read_error)?;
                if info.kind() != Kind::Blob {
                    return Err(Damaged);
                }
                if info.size() > max as u64 {
                    return Err(Limits);
                }
            }
        }
        Ok(())
    }
    pub fn write(&self, repo: &Repository, out: &mut dyn Write, max: usize) -> Result<()> {
        let mut stream = pack::start(out, repo.object_hash(), self.0.len())?;
        for (&id, &item) in &self.0 {
            let (kind, header, limit) = match item {
                Item::Blob => (Kind::Blob, Header::Blob, max),
                Item::Root | Item::Folder => (Kind::Tree, Header::Tree, TREE),
                Item::Commit => (Kind::Commit, Header::Commit, META),
            };
            let bytes = read(repo, id, kind, limit)?;
            pack::entry(header, &bytes, &mut stream)?;
        }
        pack::finish(stream)
    }
}
