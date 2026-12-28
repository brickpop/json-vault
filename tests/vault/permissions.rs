use super::*;
use std::{
    fs,
    os::unix::{
        fs::{MetadataExt, PermissionsExt, symlink},
        net::UnixListener,
    },
};

fn mode(path: &Path) -> u32 {
    path.symlink_metadata().unwrap().mode() & 0o7777
}
fn set(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}
fn walk(path: &Path, f: &impl Fn(&Path)) {
    f(path);
    if path.is_dir() {
        for e in path.read_dir().unwrap() {
            walk(&e.unwrap().path(), f)
        }
    }
}
fn check(root: &Path) {
    walk(root, &|path| {
        let relative = path.strip_prefix(root).unwrap();
        let m = mode(path);
        assert_eq!(m & !0o700, 0, "{relative:?} {m:o}");
        if path.is_dir() {
            assert_eq!(m, 0o700, "{relative:?}");
        } else if relative.starts_with("objects") && path.file_name().unwrap().len() == 62 {
            assert_eq!(m, 0o400, "{relative:?}");
        }
    });
    for name in ["refs/heads/main", "vault.lock"] {
        assert_eq!(mode(&root.join(name)), 0o600);
    }
}
fn create(path: &Path) -> Vault {
    Vault::create(path, schema(), Options::plain(), ObjectFormat::Sha256).unwrap()
}
fn open(path: &Path) -> Vault {
    Vault::open(path, schema(), Options::plain()).unwrap()
}
#[test]
fn create_clone_and_save() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("v");
    set(tmp.path(), 0o755);
    let v = create(&source);
    check(&source);
    put(&v, "A");
    v.save().unwrap();
    check(&source);
    drop(v);
    git(
        tmp.path(),
        &["clone", "--bare", "--no-hardlinks", "v", "copy"],
    );
    let copy = tmp.path().join("copy");
    walk(&copy, &|p| {
        set(
            p,
            if p.is_dir() {
                0o755
            } else if p.starts_with(copy.join("objects")) {
                0o444
            } else {
                0o644
            },
        )
    });
    let v = open(&copy);
    assert_eq!(get(&v), "A");
    walk(&copy, &|p| assert_eq!(mode(p) & 0o077, 0, "{p:?}"));
    put(&v, "B");
    v.save().unwrap();
    check(&copy);
    assert_eq!(get(&open(&copy)), "B");
    assert_eq!(mode(tmp.path()), 0o755);
}

#[test]
fn shared_objects_keep_source_permissions() {
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("v");
    let v = create(&source);
    v.db()
        .apply(
            v.db().view().revision(),
            vec![Edit::put("empty", json!({"id":"1"}))],
        )
        .unwrap();
    v.save().unwrap();
    drop(v);
    // Save will reuse this object, exercising both the walk and the flush.
    let output = git(&source, &["rev-parse", "HEAD:empty/6b.jsonl"]);
    let id = std::str::from_utf8(&output).unwrap().trim();
    let object = format!("objects/{}/{}", &id[..2], &id[2..]);
    let original = source.join(&object);
    set(&original, 0o444);
    git(tmp.path(), &["clone", "--bare", "v", "copy"]);
    let copy = tmp.path().join("copy");
    set(&copy, 0o755);
    let shared = copy.join(object);
    assert_eq!(
        original.metadata().unwrap().ino(),
        shared.metadata().unwrap().ino()
    );
    let v = open(&copy);
    put(&v, "A");
    v.save().unwrap();
    assert_eq!(mode(&copy), 0o700);
    assert_eq!(mode(&original), 0o444);
}

#[test]
fn verify_before_repair_and_refuse_nested_links_and_sockets() {
    let tmp = tempfile::tempdir_in("/tmp").unwrap();
    let root = tmp.path().join("v");
    drop(create(&root));
    set(&root, 0o755);
    assert!(matches!(
        Vault::open(&root, schema(), Options::password("test".into())),
        Err(VaultError::AccessMismatch)
    ));
    assert_eq!(mode(&root), 0o755);
    let nested = root.join("extra/sub");
    fs::create_dir_all(&nested).unwrap();
    let outside = tmp.path().join("outside");
    fs::write(&outside, b"keep").unwrap();
    set(&outside, 0o644);
    let child = nested.join("child");
    symlink(&outside, &child).unwrap();
    let refuse = || {
        assert!(matches!(
            Vault::open(&root, schema(), Options::plain()),
            Err(VaultError::Unsupported)
        ))
    };
    refuse();
    assert_eq!(mode(&outside), 0o644);
    fs::remove_file(&child).unwrap();
    // Unix socket addresses have a much smaller limit than filesystem paths.
    let _socket = UnixListener::bind(&child).unwrap();
    refuse();
}
