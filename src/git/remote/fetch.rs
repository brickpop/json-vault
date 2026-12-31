use super::*;
use std::path::PathBuf;

/// A standalone pack plus a private view of the objects already on this device.
pub(crate) struct Fetched {
    pub head: CommitId,
    staging: staging::Stage,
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

// Offer the saved head and ancestors at distances 1, 2, 4, ... 4096.
// If a pending merge exists, only its own history can establish a rewind.
fn offers(
    repo: &Repository,
    head: CommitId,
    stop: Option<ObjectId>,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<Option<Vec<ObjectId>>> {
    let mut have = Vec::new();
    let mut id = head.0;
    for distance in 0..=4096usize {
        check_stop(cancel)?;
        if Some(id) == stop {
            return Ok(None);
        }
        let next = if distance == 4096 {
            None
        } else {
            parent(repo, id)?
        };
        if distance == 0 || distance.is_power_of_two() || next.is_none() {
            have.push(id);
        }
        let Some(p) = next else { break };
        id = p;
    }
    Ok(Some(have))
}

// Both histories are linear. The first intersection is their newest common
// commit. An object in the same repository need not be on either branch.
fn meet(
    left: &Repository,
    a: CommitId,
    right: &Repository,
    b: CommitId,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<CommitId> {
    use std::collections::HashSet;
    let (mut a, mut b) = (Some(a.0), Some(b.0));
    let (mut local, mut remote) = (HashSet::new(), HashSet::new());
    while a.is_some() || b.is_some() {
        check_stop(cancel)?;
        if let Some(id) = b {
            if Some(id) == a || local.contains(&id) {
                return Ok(CommitId(id));
            }
            remote.insert(id);
            b = parent(right, id)?;
        }
        if let Some(id) = a {
            if Some(id) == b || remote.contains(&id) {
                return Ok(CommitId(id));
            }
            local.insert(id);
            a = parent(left, id)?;
        }
    }
    Err(Unrelated)
}

impl Remote {
    pub(crate) fn fetch(
        &self,
        local: &Repository,
        current: impl FnOnce() -> (CommitId, Option<CommitId>),
        path: &Path,
        max: usize,
    ) -> Result<Option<Fetched>> {
        let connection = self.connect(Service::UploadPack)?;
        let (head, pending) = current();
        if connection.hash != head.0.kind() {
            return Err(Unsupported);
        }
        let id = connection.head.ok_or(NotFound)?;
        if pending == Some(CommitId(id)) {
            return Ok(None);
        }
        let Some(have) = offers(
            local,
            head,
            pending.is_none().then_some(id),
            &self.cancelled,
        )?
        else {
            return Ok(None);
        };
        let staging = staging::Stage::new(path)?;
        let pack = receive_pack(connection, id, staging.path(), max, &have, self)?;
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
        remote: &Remote,
        max: usize,
    ) -> Result<Option<(CommitId, CommitId)>> {
        let boundary = meet(local, head, repo, self.head, &remote.cancelled)?;
        let base = if let Some(previous) = pending {
            let prior = previous.repository(max)?;
            let common = meet(&prior, previous.head, repo, self.head, &remote.cancelled)?;
            if common == self.head {
                return Ok(None);
            }
            if common != previous.head {
                return Err(Unrelated);
            }
            common
        } else {
            if boundary == self.head {
                return Ok(None);
            }
            boundary
        };
        // A previous merge can still be staged. Check all the way to disk.
        history::History::walk(repo, self.head.0, Some(boundary.0), max, &remote.cancelled)?;
        Ok(Some((base, boundary)))
    }

    // Install the index last. A retry may find either or both names.
    pub fn install(
        &self,
        local: &Repository,
        boundary: CommitId,
        max: usize,
    ) -> Result<Repository> {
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
                .prefix(staging::COPY)
                .rand_bytes(staging::RANDOM)
                .tempfile_in(&target)?;
            let mut source = File::open(from)?;
            let length = source.metadata()?.len();
            if io::copy(&mut source, &mut tmp)? != length {
                return Err(Damaged);
            }
            #[cfg(test)]
            crate::vault::faults::hit("copy")?;
            tmp.as_file().sync_all()?;
            tmp.persist(dest).map_err(|e| e.error)?;
        }
        directory(&target)?;
        directory(&objects)?;
        let repo = options(max).open(local.git_dir()).map_err(io_error)?;
        history::History::walk(&repo, self.head.0, Some(boundary.0), max, &false.into())?;
        Ok(repo)
    }
}

#[test]
fn bounded_commit_reads() {
    use std::process::{Command, Stdio};
    for n in [100, 10000] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v");
        let schema = crate::DbSchema::new(1)
            .add_model(crate::Model::closed("items").primary_key("id", crate::Type::Text))
            .build()
            .unwrap();
        let start =
            crate::Vault::create(&path, schema, crate::Options::plain(), ObjectFormat::Sha1)
                .unwrap()
                .head();
        let mut cmd = Command::new("git")
            .current_dir(&path)
            .args(["fast-import", "--quiet"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = cmd.stdin.take().unwrap();
        for i in 1..n {
            writeln!(input,"commit refs/heads/main\ncommitter Fixture <test@example.invalid> {} +0000\ndata 4\nSave",1700000000+i).unwrap();
            if i == 1 {
                writeln!(input, "from {start}").unwrap();
            }
            writeln!(input).unwrap();
        }
        drop(input);
        assert!(cmd.wait().unwrap().success());
        let (repo, tip) = open(&path, 1 << 20).unwrap();
        let head = CommitId(parent(&repo, tip.0).unwrap().unwrap());
        READS.take();
        let have = offers(&repo, head, Some(tip.0), &false.into())
            .unwrap()
            .unwrap();
        assert_eq!(READS.take().len(), (n - 1).min(4096));
        assert_eq!(have.len(), if n == 100 { 9 } else { 14 });
        let shared = meet(&repo, head, &repo, tip, &false.into()).unwrap();
        assert_eq!(shared, head);
        assert!(READS.take().len() <= 2);
    }
}
