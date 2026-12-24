//! Independent loose Git objects. No client, engine or Git CLI.
use super::*;
use flate2::{Compression, write::ZlibEncoder};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

pub const NAME: &str = "library.git";
const REF: &str = "refs/heads/vault";
type Id = [u8; 32];

pub fn hex(id: &Id) -> String {
    id.iter().fold(String::new(), |mut s, b| {
        use std::fmt::Write;
        write!(s, "{b:02x}").unwrap();
        s
    })
}

fn mkdir(path: &Path) {
    fs::DirBuilder::new().mode(0o700).create(path).unwrap();
}
fn put(path: &Path, bytes: &[u8]) {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap()
        .write_all(bytes)
        .unwrap();
}
fn object_path(repo: &Path, id: &Id) -> PathBuf {
    let name = hex(id);
    repo.join("objects").join(&name[..2]).join(&name[2..])
}
fn object(repo: &Path, kind: &str, bytes: &[u8]) -> Id {
    let header = format!("{kind} {}\0", bytes.len());
    let id = Sha256::new()
        .chain_update(header.as_bytes())
        .chain_update(bytes)
        .finalize()
        .into();
    let path = object_path(repo, &id);
    if !path.exists() {
        let bucket = path.parent().unwrap();
        if !bucket.exists() {
            mkdir(bucket);
        }
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(header.as_bytes()).unwrap();
        encoder.write_all(bytes).unwrap();
        put(&path, &encoder.finish().unwrap());
    }
    id
}
fn commit(
    repo: &Path,
    profile: Profile,
    manifest: &[u8],
    files: &[&[u8]],
    parent: Option<Id>,
) -> Id {
    let mut tree = vec![];
    for (n, file) in files.iter().enumerate() {
        tree.extend(format!("100644 {n:03}\0").as_bytes());
        tree.extend(object(repo, "blob", file));
    }
    tree.extend(b"100644 manifest\0");
    tree.extend(object(repo, "blob", manifest));
    let tree = hex(&object(repo, "tree", &tree));
    let label = match profile {
        Profile::Plain1 => "jv-plain-1",
        Profile::Encrypted2 => "jv-encrypted-2",
    };
    let attempt = if parent.is_some() { "ab" } else { "cd" }.repeat(16);
    let parent = parent
        .map(|p| format!("parent {}\n", hex(&p)))
        .unwrap_or_default();
    let who = "Vault <vault@invalid> 0 +0000";
    let vault = "01".repeat(16);
    object(
        repo,
        "commit",
        format!(
            "tree {tree}\n{parent}author {who}\ncommitter {who}\n\n{label} {vault} {attempt}\n"
        )
        .as_bytes(),
    )
}

pub struct Repo {
    pub parent: PathBuf,
    pub a: Id,
    pub b: Id,
    repo: PathBuf,
    last: PathBuf,
}
impl Repo {
    pub fn new(profile: Profile, manifest: &[u8], files: &[&[u8]]) -> Self {
        let parent = std::env::temp_dir().join(format!(
            "locked-{}-{:032x}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        mkdir(&parent);
        let repo = parent.join(NAME);
        mkdir(&repo);
        for sub in [
            "objects",
            "objects/info",
            "objects/pack",
            "refs",
            "refs/heads",
            "refs/tags",
            "jv-tmp",
        ] {
            mkdir(&repo.join(sub));
        }
        put(&repo.join("config"),b"[core]\nrepositoryformatversion = 1\nbare = true\n[extensions]\nobjectformat = sha256\n");
        put(&repo.join("HEAD"), b"ref: refs/heads/vault\n");
        let a = commit(&repo, profile, manifest, files, None);
        let b = commit(&repo, profile, b"next", &[b"changed"], Some(a));
        put(&repo.join(REF), format!("{}\n", hex(&a)).as_bytes());
        let last = object_path(&repo, &object(&repo, "blob", files.last().unwrap()));
        Self {
            parent,
            repo,
            a,
            b,
            last,
        }
    }
    pub fn source(&self, profile: Profile) -> LocalGit {
        LocalGit::qualify(&self.parent, NAME, profile).unwrap()
    }
    pub fn advance(&self) {
        fs::write(self.repo.join(REF), format!("{}\n", hex(&self.b))).unwrap();
    }
    pub fn remove_pin(&self) {
        fs::remove_file(self.repo.join(REF)).unwrap();
    }
    pub fn substitute(&self) {
        let wrong = object_path(&self.repo, &object(&self.repo, "blob", b"changed"));
        fs::copy(wrong, &self.last).unwrap();
    }
    pub fn deny(&self) {
        fs::set_permissions(&self.repo, fs::Permissions::from_mode(0o755)).unwrap();
    }
    pub fn replace(&self) {
        // Leave the pinned directory and its contents alone. Install a distinct identical tree.
        fn copy(src: &Path, to: &Path) {
            mkdir(to);
            for item in fs::read_dir(src).unwrap() {
                let entry = item.unwrap();
                let target = to.join(entry.file_name());
                if entry.file_type().unwrap().is_dir() {
                    copy(&entry.path(), &target)
                } else {
                    put(&target, &fs::read(entry.path()).unwrap());
                }
            }
        }
        let old = self.parent.join("detached");
        fs::rename(&self.repo, &old).unwrap();
        copy(&old, &self.repo);
    }
    pub fn unchanged<T>(&self, read: impl FnOnce() -> T) -> T {
        let before = inventory(&self.parent);
        let result = read();
        assert!(before == inventory(&self.parent), "read modified storage");
        result
    }
}
impl Drop for Repo {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.parent).unwrap();
    }
}
type Entry = (PathBuf, u64, i64, i64, Vec<u8>);
fn inventory(root: &Path) -> Vec<Entry> {
    let m = fs::metadata(root).unwrap();
    let bytes = if m.is_file() {
        fs::read(root).unwrap()
    } else {
        vec![]
    };
    let mut entries = vec![(root.to_owned(), m.ino(), m.ctime(), m.ctime_nsec(), bytes)];
    if m.is_dir() {
        for entry in fs::read_dir(root).unwrap() {
            entries.extend(inventory(&entry.unwrap().path()));
        }
        entries.sort_unstable();
    }
    entries
}
