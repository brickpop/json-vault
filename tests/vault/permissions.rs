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
    let check = || {
        assert_eq!(mode(&source), 0o700);
        assert_eq!(mode(&source.join("vault.lock")), 0o600);
        assert_eq!(mode(&source.join("refs/heads/main")), 0o600);
        let id = v.head().to_string();
        assert_eq!(
            mode(&source.join("objects").join(&id[..2]).join(&id[2..])),
            0o400
        );
    };
    check();
    put(&v, "A");
    v.save().unwrap();
    check();
    drop(v);
    git(
        tmp.path(),
        &["clone", "--bare", "--no-hardlinks", "v", "copy"],
    );
    let copy = tmp.path().join("copy");
    set(&copy, 0o755);
    let config = copy.join("config");
    set(&config, 0o644);
    let v = open(&copy);
    assert_eq!(get(&v), "A");
    assert_eq!(mode(&copy), 0o700);
    assert_eq!(mode(&config), 0o644);
    put(&v, "B");
    v.save().unwrap();
    assert_eq!(mode(&copy.join("vault.lock")), 0o600);
    assert_eq!(mode(&config), 0o644);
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
    let output = git(&source, &["rev-parse", "HEAD:empty/6b.jsonl"]);
    let id = std::str::from_utf8(&output).unwrap().trim();
    let object = format!("objects/{}/{}", &id[..2], &id[2..]);
    let original = source.join(&object);
    assert_eq!(mode(&original), 0o400);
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
fn refuse_nested_links_and_sockets() {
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

#[test]
fn plain_folder_precedes_tree_checks() {
    let tmp = tempfile::tempdir().unwrap();
    symlink("missing", tmp.path().join("link")).unwrap();
    assert!(matches!(
        Vault::open(tmp.path(), schema(), Options::plain()),
        Err(VaultError::NotFound)
    ));
}

#[test]
fn wrong_password_preserves_root_mode() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("v");
    drop(
        Vault::create(
            &path,
            schema(),
            Options::password("right".into()),
            ObjectFormat::Sha256,
        )
        .unwrap(),
    );
    set(&path, 0o755);
    assert!(matches!(
        Vault::open(&path, schema(), Options::password("wrong".into())),
        Err(VaultError::Password)
    ));
    assert_eq!(mode(&path), 0o755);
}

#[test]
fn save_refuses_linked_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("v");
    let vault = create(&root);
    let lock = root.join("vault.lock");
    let target = tmp.path().join("outside");
    fs::remove_file(&lock).unwrap();
    symlink(&target, lock).unwrap();
    assert_eq!(vault.save(), Err(VaultError::Unsupported));
    assert!(!target.exists());
}
