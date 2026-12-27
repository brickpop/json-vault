//! Ordinary Linux application dependencies. Only setup chooses the store.
extern crate json_vault;
use std::{
    fs::{self, File},
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

#[path = "../../common/mod.rs"]
mod common;
mod journey;
mod session;
mod switch;

struct Scratch {
    path: PathBuf,
    pin: File,
    device: u64,
    inode: u64,
}

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "vault-consumer-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        // Never reuse or clean up a directory we didn't create.
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let pin = File::open(&path).unwrap();
        let metadata = pin.metadata().unwrap();
        Self {
            path,
            pin,
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _keep_inode_live = &self.pin;
        let current = fs::symlink_metadata(&self.path);
        let same = current.is_ok_and(|entry| {
            entry.is_dir() && entry.dev() == self.device && entry.ino() == self.inode
        });
        if !same {
            if !std::thread::panicking() {
                panic!("scratch directory changed");
            }
            return;
        }
        if let Err(error) = fs::remove_dir_all(&self.path)
            && !std::thread::panicking()
        {
            panic!("scratch cleanup failed: {error}");
        }
    }
}

#[test]
fn store_git() {
    let scratch = Scratch::new();
    let store = json_vault_local_git::GitStore::qualify(&scratch.path, "library.git").unwrap();
    let [_, moved, _] = journey::run(&store);
    journey::expect(&moved, true);
}

#[test]
fn store_snapshot() {
    let store = json_vault_snapshot::SnapshotStore::new().unwrap();
    let [_, moved, _] = journey::run(&store);
    journey::expect(&moved, true);
}

#[test]
fn session_git() {
    let scratch = Scratch::new();
    let saved =
        session::run(|name| json_vault_local_git::GitStore::qualify(&scratch.path, name).unwrap());
    journey::expect(&saved, true);
}

#[test]
fn session_snapshot() {
    let saved = session::run(|_| json_vault_snapshot::SnapshotStore::new().unwrap());
    journey::expect(&saved, true);
}
