use super::*;
use gix_pack::data::entry::Header;
use std::io::Seek;

type Group = Vec<(ObjectId, Kind)>;

#[derive(Default)]
pub(super) struct Objects {
    pub ids: HashSet<ObjectId>,
    paths: BTreeMap<String, Group>,
    other: Group,
}

impl Objects {
    fn add(
        &mut self,
        repo: &Repository,
        id: ObjectId,
        kind: Kind,
        path: &str,
        budget: &mut Budget,
    ) -> Result<bool> {
        if !self.ids.insert(id) {
            return Ok(false);
        }
        let header = repo.find_header(id).map_err(read_error)?;
        if header.kind() != kind {
            return Err(Damaged);
        }
        budget.charge(header.size())?;
        if header.size() > budget.max as u64 {
            return Err(Limits);
        }
        self.paths
            .entry(path.to_owned())
            .or_default()
            .push((id, kind));
        Ok(true)
    }

    fn tree(
        &mut self,
        repo: &Repository,
        id: ObjectId,
        path: &str,
        budget: &mut Budget,
    ) -> Result<()> {
        if !self.add(repo, id, Kind::Tree, path, budget)? {
            return Ok(());
        }
        let root = path == "/";
        let entries = parse_tree(
            &read(
                repo,
                id,
                Kind::Tree,
                if root { TREE } else { PART_TREE_BYTES },
            )?,
            id.kind(),
            root,
        )?;
        for (name, oid) in entries {
            let key = format!("{path}{name}");
            if name.ends_with('/') {
                self.tree(repo, oid, &key, budget)?;
            } else {
                self.add(repo, oid, Kind::Blob, &key, budget)?;
            }
        }
        Ok(())
    }

    pub fn gather(
        repo: &Repository,
        head: CommitId,
        mut all: HashSet<ObjectId>,
        mut budget: Budget,
    ) -> Result<Self> {
        let mut objects = Self::default();
        let mut current = Some(head.0);
        while let Some(id) = current {
            if !objects.add(repo, id, Kind::Commit, "", &mut budget)? {
                return Err(Damaged);
            }
            let raw = read(repo, id, Kind::Commit, META)?;
            let commit = CommitRef::from_bytes(&raw, id.kind()).map_err(|_| Damaged)?;
            if commit.parents.len() > 1 {
                return Err(Unsupported);
            }
            current = commit.parents().next();
            objects.tree(repo, commit.tree(), "/", &mut budget)?;
        }
        all.retain(|id| !objects.ids.contains(id));
        // The pack header needs a final count before we start writing.
        for id in all {
            let header = match repo.find_header(id).map_err(read_error) {
                Ok(h) => h,
                Err(Damaged) => continue,
                Err(e) => return Err(e),
            };
            budget.charge(header.size())?;
            if header.size() > budget.max as u64 {
                continue;
            }
            let kind = header.kind();
            match read(repo, id, kind, budget.max) {
                Ok(_) => {
                    objects.ids.insert(id);
                    objects.other.push((id, kind));
                }
                Err(Damaged) => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(objects)
    }

    pub fn write(&self, repo: &Repository, file: File, max: usize) -> Result<()> {
        let mut stream = pack::start(file, repo.object_hash(), self.ids.len())?;
        step("header")?;
        for (path, group) in self
            .paths
            .iter()
            .map(|(k, v)| (Some(k), v))
            .chain([(None, &self.other)])
        {
            let mut base: Option<(u64, Vec<u8>)> = None;
            for &(id, kind) in group {
                let bytes = read(repo, id, kind, max)?;
                let offset = stream.inner.stream_position()?;
                if let Some((at, full)) = &base {
                    let patch = if path.is_some_and(|p| p.matches('/').count() == 2)
                        && kind == Kind::Blob
                    {
                        delta::lines::delta(full, &bytes)
                    } else {
                        delta::patch(full, &bytes)
                    };
                    // gix decodes a delta in two object buffers plus its instructions.
                    let scratch = 2 * full.len().max(bytes.len()) as u64 + patch.len() as u64;
                    if scratch <= max as u64 && (patch.len() as u64) * 2 < bytes.len() as u64 {
                        pack::entry(
                            Header::OfsDelta {
                                base_distance: offset - at,
                            },
                            &patch,
                            &mut stream,
                        )?;
                        continue;
                    }
                }
                let header = match kind {
                    Kind::Tree => Header::Tree,
                    Kind::Blob => Header::Blob,
                    Kind::Commit => Header::Commit,
                    Kind::Tag => Header::Tag,
                };
                pack::entry(header, &bytes, &mut stream)?;
                if path.is_some() {
                    base = Some((offset, bytes));
                }
            }
        }
        pack::finish(stream)
    }
}
