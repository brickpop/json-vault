use super::*;
pub(super) const MAIN: &str = "refs/heads/main";
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CommitId(pub(crate) ObjectId);
impl fmt::Display for CommitId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

pub(super) const META: usize = 64 * 1024;
pub(super) const TREE: usize = 512 * 1024;
pub(super) const MAX_ENTRIES: usize = 2049;
pub(super) const MAX_PARTS: usize = 256;
// Each SHA-256 entry takes 48 bytes including mode, name and object ID.
pub(super) const PART_TREE_BYTES: usize = MAX_PARTS * 48;
pub struct SnapshotTree {
    pub(super) head: CommitId,
    pub(super) entries: BTreeMap<String, ObjectId>,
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

pub(super) fn parse_tree(
    bytes: &[u8],
    hash: hash::Kind,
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
impl Batch<'_> {
    fn object(&mut self, value: impl objs::WriteTo) -> Result<ObjectId> {
        let mut bytes = Vec::new();
        value.write_to(&mut bytes)?;
        self.store(value.kind(), &bytes)
    }

    pub(super) fn build(
        &mut self,
        prior: Option<&SnapshotTree>,
        files: &Files,
    ) -> Result<ObjectId> {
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
                Content::Bytes(bytes) => self.store(Kind::Blob, bytes)?,
                Content::Unchanged => {
                    let id = prior.ok_or(Damaged)?.id(path)?;
                    self.reuse(id)?;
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
            let oid = self.object(Tree { entries: children })?;
            entries.push(Entry {
                mode: EntryKind::Tree.into(),
                filename: name.into(),
                oid,
            });
        }
        entries.sort();
        #[cfg(all(test, not(target_arch = "wasm32")))]
        crate::vault::faults::hit("objects")?;
        let tree = self.object(Tree { entries })?;
        let signature = actor::Signature {
            name: "JSON Vault".into(),
            email: "vault@json-vault.invalid".into(),
            #[cfg(all(not(test), target_arch = "wasm32"))]
            time: objs::date::Time {
                seconds: (js_sys::Date::now() / 1000.) as i64,
                offset: 0,
            },
            #[cfg(all(not(test), not(target_arch = "wasm32")))]
            time: gix::date::Time::now_utc(),
            #[cfg(test)]
            time: objs::date::Time {
                seconds: 1_750_000_000,
                offset: 0,
            },
        };
        let commit = self.object(objs::Commit {
            tree,
            parents: prior.into_iter().map(|tree| tree.head.0).collect(),
            author: signature.clone(),
            committer: signature,
            encoding: None,
            extra_headers: vec![],
            message: "Save\n".into(),
        })?;
        Ok(commit)
    }
}
