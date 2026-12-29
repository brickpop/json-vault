use super::*;
use std::path::PathBuf;

/// A standalone pack plus a private view of the objects already on this device.
pub(crate) struct Fetched {
    pub head: CommitId,
    staging: tempfile::TempDir,
    pack: PathBuf,
}

fn parent(repo: &Repository, id: ObjectId) -> Result<Option<ObjectId>> {
    let raw = read(repo, id, Kind::Commit, META)?;
    let commit = CommitRef::from_bytes(&raw, id.kind()).map_err(|_| Damaged)?;
    if commit.parents.len() > 1 {
        return Err(Unsupported);
    }
    Ok(commit.parents().next())
}

fn offers(repo: &Repository, head: CommitId) -> Result<Vec<ObjectId>> {
    let mut have = Vec::new();
    let mut current = Some(head.0);
    let mut distance = 0usize;
    while let Some(id) = current {
        current = parent(repo, id)?;
        if distance == 0 || distance.is_power_of_two() || current.is_none() {
            have.push(id);
        }
        distance += 1;
    }
    Ok(have)
}

impl Remote {
    pub(crate) fn fetch(
        &self,
        local: &Repository,
        head: CommitId,
        stage: impl FnOnce(CommitId) -> Result<Option<tempfile::TempDir>>,
        max: usize,
    ) -> Result<Option<Fetched>> {
        let connection = self.connect(Service::UploadPack)?;
        if connection.hash != head.0.kind() {
            return Err(Unsupported);
        }
        let id = connection.head.ok_or(NotFound)?;
        let Some(staging) = stage(CommitId(id))? else {
            return Ok(None);
        };
        let have = offers(local, head)?;
        let pack = receive_pack(connection, id, staging.path(), max, &have)?;
        let objects = local.git_dir().join("objects");
        let bytes = objects.as_os_str().as_encoded_bytes();
        if bytes.contains(&b'\n') {
            return Err(Unsupported);
        }
        let info = staging.path().join("objects/info");
        fs::create_dir_all(&info)?;
        fs::write(info.join("alternates"), bytes)?;
        Ok(Some(Fetched {
            head: CommitId(id),
            pack,
            staging,
        }))
    }
}

impl Fetched {
    pub fn repository(&self, max: usize) -> Result<Repository> {
        options(max).open(self.staging.path()).map_err(io_error)
    }

    pub fn base(
        &self,
        repo: &Repository,
        local: &Repository,
        head: CommitId,
        pending: Option<&Self>,
        max: usize,
    ) -> Result<Option<CommitId>> {
        let history = pack::History::walk(repo, self.head.0, None, max)?;
        if let Some(previous) = pending {
            if previous.head == self.head {
                return Ok(None);
            }
            if history.contains_commit(previous.head.0) {
                return Ok(Some(previous.head));
            }
            let prior = previous.repository(max)?;
            let mut cursor = Some(previous.head.0);
            while let Some(id) = cursor {
                if id == self.head.0 {
                    return Ok(None);
                }
                cursor = parent(&prior, id)?;
            }
            return Err(Unrelated);
        }
        let mut cursor = Some(head.0);
        while let Some(id) = cursor {
            if history.contains_commit(id) {
                return Ok((id != self.head.0).then_some(CommitId(id)));
            }
            cursor = parent(local, id)?;
        }
        Err(Unrelated)
    }

    // Install the index last. A retry may find either or both names.
    pub fn install(&self, local: &Repository, max: usize) -> Result<Repository> {
        let objects = local.git_dir().join("objects");
        let target = objects.join("pack");
        if !check(&objects)?.is_some_and(|m| m.is_dir()) {
            return Err(Damaged);
        }
        if check(&target)?.is_none() {
            fs::create_dir(&target)?;
        }
        if !check(&target)?.is_some_and(|m| m.is_dir()) {
            return Err(Damaged);
        }
        for ext in ["pack", "idx"] {
            let from = self.pack.with_extension(ext);
            let dest = target.join(from.file_name().unwrap());
            if !check(&from)?.is_some_and(|m| m.is_file()) {
                return Err(Damaged);
            }
            if check(&dest)?.is_some_and(|m| !m.is_file()) {
                return Err(Damaged);
            }
            // Only a complete, flushed file may take the final name. Leave
            // staging intact for retry even if installing the index fails.
            let mut tmp = tempfile::Builder::new()
                .prefix("tmp_pack_")
                .tempfile_in(&target)?;
            let mut source = File::open(from)?;
            let length = source.metadata()?.len();
            if io::copy(&mut source, &mut tmp)? != length {
                return Err(Damaged);
            }
            tmp.as_file().sync_all()?;
            tmp.persist(dest).map_err(|e| e.error)?;
        }
        directory(&target)?;
        directory(&objects)?;
        let repo = options(max).open(local.git_dir()).map_err(io_error)?;
        pack::History::walk(&repo, self.head.0, None, max)?;
        Ok(repo)
    }
}
