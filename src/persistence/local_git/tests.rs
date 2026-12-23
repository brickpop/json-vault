use super::*;
use crate::{Model, Type, bytes::MemoryStage};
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
fn schema() -> DbSchema {
    DbSchema::new(1)
        .add_model(Model::closed("items").primary_key("id", Type::Text))
        .build()
        .unwrap()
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
    build(s, |_| {}, change)
}
fn build(
    s: &Scratch,
    edit: impl FnOnce(&mut MemoryFiles),
    change: impl FnOnce(&mut Vec<u8>),
) -> (PathBuf, String) {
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
    let db = Database::memory(
        schema(),
        vec![
            ("items", serde_json::json!({"id":"a"})),
            ("items", serde_json::json!({"id":"b"})),
        ],
    )
    .unwrap();
    let mut files = plain::write(&db.view(), MemoryStage::new()).unwrap();
    edit(&mut files);
    let blob = object(&root, "blob", &files.blobs[0]);
    let manifest = object(&root, "blob", &files.manifest);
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
fn open(git: &LocalGit) -> Result<(Database, Head)> {
    git.open_plain("library.git", schema(), Limits::default())
}
#[test]
fn current_only_and_strict_layout() {
    let s = Scratch::new();
    let git = LocalGit::qualify(&s.0).unwrap();
    assert_eq!(fs::read_dir(&s.0).unwrap().count(), 0);
    let (root, _) = fixture(&s, |_| {});
    for i in 0..1024 {
        put(root.join(format!("objects/unrelated{i}")), b"");
    }
    put(root.join("jv-tmp/remnant"), b"");
    let (db, head) = open(&git).unwrap();
    let row = db.collection("items").unwrap().get("a").unwrap();
    let expected = serde_json::json!({"id":"a"});
    assert!(row == Some(expected));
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
    let git = LocalGit::qualify(&s.0).unwrap();
    let (root, _) = fixture(&s, |_| {});
    for name in ["", ".", "..", "a/b", "a\0b", ".VaUlT-StAgE-x"] {
        assert!(matches!(
            git.open_plain(name, schema(), Limits::default()),
            Err(GitError::InvalidInput)
        ));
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
    assert!(LocalGit::qualify(&s.0).is_err());
}
#[test]
fn wrong_tree_membership() {
    for case in 0..4 {
        let s = Scratch::new();
        let git = LocalGit::qualify(&s.0).unwrap();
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
    let git = LocalGit::qualify(&s.0).unwrap();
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
fn valid_git_graph_still_requires_matching_snapshot_hashes() {
    let s = Scratch::new();
    let git = LocalGit::qualify(&s.0).unwrap();
    build(
        &s,
        |files| files.blobs[0] = b"{\"id\":\"a\"}\n{\"id\":\"c\"}\n".to_vec(),
        |_| {},
    );
    let (objects, id) = git.parent.dir("library.git").unwrap().layout().unwrap();
    graph::load(objects, id).unwrap();
    assert!(matches!(open(&git), Err(Damaged)));
}

#[test]
fn compressed_reads_and_expansion_are_bounded() {
    let s = Scratch::new();
    let git = LocalGit::qualify(&s.0).unwrap();
    let (root, blob) = fixture(&s, |_| {});
    let (objects, _) = git.parent.dir("library.git").unwrap().layout().unwrap();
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
    let git = LocalGit::qualify(&path).unwrap();
    assert!(matches!(git.parent.lock(), Err(Busy)));
    if std::env::var_os("JV_CONTEND").is_some() {
        publication::contend(&git);
    }
    println!("child observed contention");
}

fn check_child_busy(s: &Scratch, contend: bool) {
    use std::{
        process::Command,
        time::{Duration, Instant},
    };
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args([
        "--exact",
        "persistence::local_git::tests::lock_child",
        "--ignored",
        "--nocapture",
    ])
    .env_clear()
    .stdout(std::process::Stdio::piped());
    if contend {
        cmd.env("JV_CONTEND", "1");
    }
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
    let git = LocalGit::qualify(&s.0).unwrap();
    let guard = git.parent.lock().unwrap();
    assert!(matches!(git.parent.lock(), Err(Busy)));
    check_child_busy(&s, false);
    drop(guard);
    let result = std::panic::catch_unwind(|| {
        let _guard = git.parent.lock().unwrap();
        panic!("after lock");
    });
    assert_eq!(
        result.unwrap_err().downcast_ref::<&str>(),
        Some(&"after lock")
    );
    drop(git.parent.lock().unwrap());
}

thread_local! {
    pub(super) static REQUESTS: std::cell::RefCell<Vec<ObjectId>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[test]
fn invalid_limits_precede_repository_access() {
    let s = Scratch::new();
    let git = LocalGit::qualify(&s.0).unwrap();
    fixture(&s, |_| {});
    for name in ["library.git", "absent.git"] {
        let result = git.open_plain(name, schema(), Limits::default().max_rows(0));
        assert_eq!(result.err(), Some(InvalidInput), "{name}");
        assert_eq!(REQUESTS.take().len(), 0);
    }
    let limited = git.open_plain("library.git", schema(), Limits::default().max_rows(1));
    assert_eq!(limited.err(), Some(LimitExceeded));
    assert_eq!(REQUESTS.take().len(), 4);
    open(&git).unwrap();
    assert_eq!(REQUESTS.take().len(), 4);
}

pub(super) mod publication;

#[cfg(feature = "client-codec")]
pub(super) mod encrypted;
