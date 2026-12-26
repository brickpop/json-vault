//! Ordinary Linux application dependencies. Only setup chooses the store.
extern crate json_vault;
use std::{fs, os::unix::fs::DirBuilderExt, path::PathBuf};

#[path = "../../common/mod.rs"]
mod common;
mod journey;

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("vault-consumer-{}", std::process::id()));
        // Never reuse or clean up a directory we didn't create.
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn store_git() {
    let scratch = Scratch::new();
    let store = json_vault_local_git::GitStore::qualify(&scratch.0, "library.git").unwrap();
    let [_, moved, _] = journey::run(&store);
    journey::expect(&moved, true);
}

#[test]
fn store_snapshot() {
    let store = json_vault_snapshot::SnapshotStore::new().unwrap();
    let [_, moved, _] = journey::run(&store);
    journey::expect(&moved, true);
}
