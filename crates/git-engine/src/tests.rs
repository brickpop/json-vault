use super::*;
use flate2::{Compression, write::ZlibEncoder};
use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt, symlink},
    path::PathBuf,
};

pub(super) struct Scratch(pub(super) PathBuf);
impl Scratch {
    pub(super) fn new() -> Self {
        let path = std::env::temp_dir().join(format!("jv-{}", getrandom::u64().unwrap()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
fn put(path: PathBuf, data: &[u8]) {
    fs::OpenOptions::new()
        .mode(0o600)
        .write(true)
        .create_new(true)
        .open(path)
        .unwrap()
        .write_all(data)
        .unwrap();
}
fn path(root: &Path, id: &str) -> PathBuf {
    root.join("objects").join(&id[..2]).join(&id[2..])
}
fn object(root: &Path, kind: &str, data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let raw = [format!("{kind} {}\0", data.len()).as_bytes(), data].concat();
    let id = format!("{:x}", Sha256::digest(&raw));
    let dest = path(root, &id);
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(dest.parent().unwrap())
        .unwrap();
    let mut z = ZlibEncoder::new(vec![], Compression::fast());
    z.write_all(&raw).unwrap();
    put(dest, &z.finish().unwrap());
    id
}
fn fixture(s: &Scratch, change: impl FnOnce(&mut Vec<u8>)) -> (PathBuf, String) {
    let root = s.0.join("library.git");
    for d in [
        "refs/heads",
        "refs/tags",
        "objects/info",
        "objects/pack",
        "jv-tmp",
    ] {
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(root.join(d))
            .unwrap();
    }
    put(root.join("config"), files::CONFIG);
    put(root.join("HEAD"), b"ref: refs/heads/vault\n");
    let blob = object(&root, "blob", b"opaque");
    let manifest = object(&root, "blob", b"manifest");
    let mut tree = vec![];
    for (name, id) in [("000", &blob), ("manifest", &manifest)] {
        tree.extend(format!("100644 {name}\0").as_bytes());
        tree.extend(
            gix_hash::ObjectId::from_hex(id.as_bytes())
                .unwrap()
                .as_bytes(),
        );
    }
    change(&mut tree);
    let tree = object(&root, "tree", &tree);
    // This parent is deliberately missing.
    let commit = format!(
        "tree {tree}\nparent {}\nauthor Vault <vault@invalid> 0 +0000\ncommitter Vault <vault@invalid> 0 +0000\n\njv-plain-1 {} {}\n",
        "1".repeat(64),
        "2".repeat(32),
        "3".repeat(32)
    );
    let id = object(&root, "commit", commit.as_bytes());
    put(root.join("refs/heads/vault"), format!("{id}\n").as_bytes());
    (root, blob)
}
fn open(git: &Parent) -> Result<(graph::Graph, ObjectId)> {
    git.load("library.git").map(|(id, g)| (g, id))
}
#[test]
fn current_only_and_strict_layout() {
    let s = Scratch::new();
    let git = Parent::qualify(&s.0).unwrap();
    assert_eq!(fs::read_dir(&s.0).unwrap().count(), 0);
    let (root, _) = fixture(&s, |_| {});
    for i in 0..1024 {
        put(root.join(format!("objects/unrelated{i}")), b"");
    }
    put(root.join("jv-tmp/remnant"), b"");
    let (db, head) = open(&git).unwrap();
    assert_eq!(db.files.blobs[0], b"opaque");
    assert_eq!(head, open(&git).unwrap().1);
    for f in ["HEAD", "config", "refs/heads/vault"] {
        let p = root.join(f);
        let old = fs::read(&p).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&p)
            .unwrap()
            .set_len(10_000_000)
            .unwrap();
        assert!(open(&git).is_err());
        fs::write(p, old).unwrap();
    }
    for f in [
        "packed-refs",
        "refs/heads/extra",
        "refs/tags/tag",
        "objects/info/alternates",
        "objects/pack/x",
    ] {
        put(root.join(f), b"");
        assert!(open(&git).is_err());
        fs::remove_file(root.join(f)).unwrap();
    }
    assert_eq!(head, open(&git).unwrap().1);
}
#[test]
fn unsafe_paths_and_types() {
    let s = Scratch::new();
    let git = Parent::qualify(&s.0).unwrap();
    let (root, _) = fixture(&s, |_| {});
    for name in ["", ".", "..", "a/b", "a\0b", ".VaUlT-StAgE-x"] {
        assert!(matches!(git.load(name), Err(GitError::InvalidInput)));
    }
    let p = root.join("HEAD");
    fs::set_permissions(&p, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(open(&git).is_err());
    fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
    fs::hard_link(&p, s.0.join("alias")).unwrap();
    assert!(open(&git).is_err());
    fs::remove_file(&p).unwrap();
    symlink(s.0.join("alias"), &p).unwrap();
    assert!(open(&git).is_err());
    fs::remove_file(&p).unwrap();
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &p,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::RUSR,
        0,
    )
    .unwrap();
    assert!(open(&git).is_err());
    fs::set_permissions(&s.0, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(Parent::qualify(&s.0).is_err());
}
#[test]
fn wrong_tree_membership() {
    for case in 0..4 {
        let s = Scratch::new();
        let git = Parent::qualify(&s.0).unwrap();
        fixture(&s, |tree| match case {
            0 => tree.truncate(43),
            1 => tree.extend_from_within(..43),
            2 => tree[9] = b'1',
            _ => tree[5] = b'5',
        });
        assert!(open(&git).is_err());
    }
}
#[test]
fn corrupt_loose_objects() {
    let s = Scratch::new();
    let git = Parent::qualify(&s.0).unwrap();
    let (root, id) = fixture(&s, |_| {});
    let p = path(&root, &id);
    let good = fs::read(&p).unwrap();
    let other = object(&root, "blob", b"other");
    for bad in [
        good[1..].to_vec(),
        good[..good.len() - 1].to_vec(),
        [&good[..], b"x"].concat(),
        fs::read(path(&root, &other)).unwrap(),
    ] {
        fs::write(&p, bad).unwrap();
        assert!(matches!(open(&git), Err(Damaged)));
    }
    fs::write(p, good).unwrap();
    open(&git).unwrap();
}

#[test]
fn compressed_reads_and_expansion_are_bounded() {
    let s = Scratch::new();
    let git = Parent::qualify(&s.0).unwrap();
    let (root, blob) = fixture(&s, |_| {});
    let (objects, _) = git.0.dir("library.git").unwrap().layout().unwrap();
    let id = graph::id(blob.as_bytes()).unwrap();
    let size = fs::metadata(path(&root, &blob)).unwrap().len();
    let mut store = loose::Store {
        objects,
        remaining: size * 2,
    };
    assert!(matches!(store.load(id, Kind::Blob, 1), Err(LimitExceeded)));
    assert!(matches!(store.load(id, Kind::Tree, 100), Err(Damaged)));
    assert!(matches!(
        store.load(id, Kind::Blob, 100),
        Err(LimitExceeded)
    ));
    fs::OpenOptions::new()
        .write(true)
        .open(path(&root, &blob))
        .unwrap()
        .set_len(80 * 1024 * 1024)
        .unwrap();
    assert!(matches!(open(&git), Err(LimitExceeded)));
}

fn supervised_dir() -> PathBuf {
    use std::io::Read;
    let mut id = [0; 8];
    std::io::stdin().read_exact(&mut id).unwrap();
    let dir = std::env::current_dir().unwrap();
    assert!(dir.ends_with(format!("jv-{}", u64::from_le_bytes(id))));
    dir
}

fn start_child(s: &Scratch, cmd: &mut std::process::Command) -> std::process::Child {
    let id =
        s.0.file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .strip_prefix("jv-")
            .unwrap()
            .parse::<u64>()
            .unwrap();
    let mut child = cmd
        .current_dir(&s.0)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(&id.to_le_bytes())
        .unwrap();
    child
}

#[test]
#[ignore = "only launched under a held lock"]
fn lock_child() {
    let path = supervised_dir();
    let git = Parent::qualify(&path).unwrap();
    assert!(matches!(git.lock(), Err(Busy)));
    println!("child observed contention");
}

fn check_child_busy(s: &Scratch) {
    use std::{
        process::Command,
        time::{Duration, Instant},
    };
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", "tests::lock_child", "--ignored", "--nocapture"])
        .env_clear()
        .stdout(std::process::Stdio::piped());
    let mut child = start_child(s, &mut cmd);
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("lock probe timed out");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("child observed contention"));
}
#[test]
fn lock_excludes_other_descriptions_and_processes() {
    let s = Scratch::new();
    let git = Parent::qualify(&s.0).unwrap();
    let guard = git.lock().unwrap();
    assert!(matches!(git.lock(), Err(Busy)));
    check_child_busy(&s);
    drop(guard);
    let result = std::panic::catch_unwind(|| {
        let _guard = git.lock().unwrap();
        panic!("after lock");
    });
    assert_eq!(
        result.unwrap_err().downcast_ref::<&str>(),
        Some(&"after lock")
    );
    drop(git.lock().unwrap());
}

#[test]
fn saves_preserve_the_storage_profile() {
    use graph::Profile::{Encrypted, Plain};
    use std::collections::BTreeMap;
    fn inventory(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut files = BTreeMap::new();
        for entry in fs::read_dir(root).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files.extend(inventory(&path));
                files.insert(path, vec![]);
            } else {
                files.insert(path.clone(), fs::read(path).unwrap());
            }
        }
        files
    }
    for (from, to) in [(Plain, Encrypted), (Encrypted, Plain)] {
        let s = Scratch::new();
        let git = Parent::qualify(&s.0).unwrap();
        let plan = |profile, parent| {
            BytePlan::new(
                "library.git",
                profile,
                "11".repeat(16),
                parent,
                MemoryFiles {
                    manifest: vec![1],
                    blobs: vec![vec![2]],
                },
            )
            .unwrap()
        };
        let genesis = plan(from, None);
        let id = genesis.evidence().commit;
        assert!(genesis.publish(&git, |_| Ok::<_, GitError>(())).is_ok());
        let before = inventory(&s.0);
        let _scope = hooks::scope();
        let mut verified = false;
        let result = plan(to, Some(id)).publish(&git, |g| {
            assert_eq!(g.meta.profile, from);
            verified = true;
            Ok::<_, GitError>(())
        });
        assert!(verified);
        assert!(matches!(result, Err(SwitchError::Rejected(Conflict))));
        assert_eq!(hooks::writes(), 0);
        assert!(hooks::syncs().is_empty());
        assert_eq!(before, inventory(&s.0));
    }
}

#[test]
fn private_creation_and_acl_mask() {
    use rustix::fs::{XattrFlags, fgetxattr_query, fsetxattr};
    use std::os::unix::fs::MetadataExt;
    // A named user and owning group have full permissions before masking.
    let acl = |owner: u16, mask: u16| {
        let mut bytes = 2u32.to_le_bytes().to_vec();
        for (tag, mode, id) in [
            (1u16, owner, u32::MAX),
            (2, 7, 12345),
            (4, 7, u32::MAX),
            (16, mask, u32::MAX),
            (32, 0, u32::MAX),
        ] {
            bytes.extend(tag.to_le_bytes());
            bytes.extend(mode.to_le_bytes());
            bytes.extend(id.to_le_bytes());
        }
        bytes
    };
    let s = Scratch::new();
    let parent = fs::File::open(&s.0).unwrap();
    let access = "system.posix_acl_access";
    let set = |file: &fs::File, key: &str, mask| {
        fsetxattr(
            file,
            key,
            &acl(
                if file.metadata().unwrap().is_dir() {
                    7
                } else {
                    6
                },
                mask,
            ),
            XattrFlags::empty(),
        )
        .unwrap()
    };
    set(&parent, access, 0);
    set(&parent, "system.posix_acl_default", 7);
    let git = Parent::qualify(&s.0).unwrap();
    let guard = git.lock().unwrap();
    let dir = guard.0.mkdir("private").unwrap();
    let file = dir.create("data").unwrap();
    for (f, mode) in [(&dir.0, 0o700), (&file, 0o600)] {
        assert_eq!(f.metadata().unwrap().mode() & 0o7777, mode);
        assert!(fgetxattr_query(f, access).unwrap() > 0);
    }
    dir.file("data").unwrap();
    set(&file, access, 4);
    assert_eq!(file.metadata().unwrap().mode() & 0o7777, 0o640);
    assert!(matches!(dir.file("data"), Err(UnsupportedStorage)));
    set(&parent, access, 4);
    assert!(matches!(Parent::qualify(&s.0), Err(UnsupportedStorage)));
    assert!(git.0.check().is_err());
}

#[test]
fn preserves_occupied_leaves() {
    let s = Scratch::new();
    let git = Parent::qualify(&s.0).unwrap();
    let guard = git.lock().unwrap();
    let d = &guard.0;
    let source = d.mkdir("source").unwrap();
    let dest = d.mkdir("existing").unwrap();
    assert_eq!(d.install("source", d, "existing"), Err(Exists));
    files::same(&dest.0, &d.dir("existing").unwrap().0).unwrap();
    files::same(&source.0, &d.dir("source").unwrap().0).unwrap();
    symlink("missing", s.0.join("dangling")).unwrap();
    put(s.0.join("object"), b"preserve");
    put(s.0.join("new"), b"candidate");
    for name in ["dangling", "object"] {
        assert_eq!(d.install("new", d, name), Err(Exists));
    }
    assert_eq!(
        fs::read_link(s.0.join("dangling")).unwrap(),
        Path::new("missing")
    );
    assert_eq!(fs::read(s.0.join("object")).unwrap(), b"preserve");
    assert_eq!(fs::read(s.0.join("new")).unwrap(), b"candidate");
}

#[test]
fn reserved_names() {
    for name in [".Vault-lock", ".VAULT-STAGE-x", "a/b", ".."] {
        assert_eq!(basename(name), Err(InvalidInput));
    }
}
