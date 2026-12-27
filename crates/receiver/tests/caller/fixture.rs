//! Independent synthetic packages and loose Git genesis for the external caller.
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305,
    aead::{Aead, Payload},
};
use flate2::{Compression, write::ZlibEncoder};
use json_vault_protocol::{Head, Package, Proof, Snapshot};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::Write,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

pub const VAULT: [u8; 16] = [1; 16];
pub const NAME: &str = "library.git";
const GENESIS: &[u8] = include_bytes!("../../../../src/client/tests/genesis.json");
const AUTHORS: &[u8] = include_bytes!("../../../../src/client/tests/authors.jsonl");
const BOOKS_A: &[u8] = include_bytes!("../../../../src/client/tests/genesis.jsonl");
const BOOKS_B: &[u8] = include_bytes!("../../../../src/client/tests/child.jsonl");
const CHILD: &str = include_str!("../../../../src/client/tests/child.json");

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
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
fn object(repo: &Path, kind: &str, data: &[u8]) -> [u8; 32] {
    let header = format!("{kind} {}\0", data.len());
    let id: [u8; 32] = Sha256::new()
        .chain_update(header.as_bytes())
        .chain_update(data)
        .finalize()
        .into();
    let name = hex(&id);
    let bucket = repo.join("objects").join(&name[..2]);
    if !bucket.exists() {
        mkdir(&bucket);
    }
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(header.as_bytes()).unwrap();
    encoder.write_all(data).unwrap();
    put(&bucket.join(&name[2..]), &encoder.finish().unwrap());
    id
}

pub struct Fixture {
    pub root: PathBuf,
    pub initial: Snapshot,
    pin: File,
    device: u64,
    inode: u64,
}
impl Fixture {
    fn installed(root: PathBuf, initial: Snapshot) -> Self {
        let pin = File::open(&root).unwrap();
        let metadata = pin.metadata().unwrap();
        Self {
            root,
            initial,
            pin,
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    }
    pub fn git() -> Self {
        let root = private_root("git");
        let repo = root.join(NAME);
        mkdir(&repo);
        for path in [
            "objects",
            "refs",
            "refs/heads",
            "refs/tags",
            "jv-tmp",
            "objects/info",
            "objects/pack",
        ] {
            mkdir(&repo.join(path));
        }
        put(&repo.join("config"), b"[core]\nrepositoryformatversion = 1\nbare = true\n[extensions]\nobjectformat = sha256\n");
        put(&repo.join("HEAD"), b"ref: refs/heads/vault\n");
        let package = genesis();
        let mut tree = Vec::new();
        for (i, file) in package.files.iter().enumerate() {
            tree.extend(format!("100644 {i:03}\0").as_bytes());
            tree.extend(object(&repo, "blob", file));
        }
        tree.extend(b"100644 manifest\0");
        tree.extend(object(&repo, "blob", &package.manifest));
        let tree = hex(&object(&repo, "tree", &tree));
        let who = "Vault <vault@invalid> 0 +0000";
        let commit = format!(
            "tree {tree}\nauthor {who}\ncommitter {who}\n\njv-encrypted-2 {} {}\n",
            hex(&VAULT),
            "cd".repeat(16)
        );
        let id = object(&repo, "commit", commit.as_bytes());
        assert_eq!(
            hex(&id),
            "ae8e07ac9f31509b18a01359e60ded78f6c260fa72ad3c90d76fe6a3adfa48a3"
        );
        put(
            &repo.join("refs/heads/vault"),
            format!("{}\n", hex(&id)).as_bytes(),
        );
        let head = Head {
            revision: id.to_vec(),
            parent: None,
            successor: id,
            fingerprint: package.fingerprint(),
            proof: Proof::Git {
                attempt: [0xcd; 16],
            },
        };
        Self::installed(root, Snapshot { head, package })
    }
    pub fn opaque() -> Self {
        let root = private_root("opaque");
        let package = genesis();
        let head = Head {
            revision: b"opaque-A".to_vec(),
            parent: None,
            successor: Sha256::digest(&package.manifest).into(),
            fingerprint: package.fingerprint(),
            proof: Proof::Opaque,
        };
        Self::installed(root, Snapshot { head, package })
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _keep_pin_live = &self.pin;
        let same = fs::symlink_metadata(&self.root).is_ok_and(|entry| {
            entry.is_dir() && entry.dev() == self.device && entry.ino() == self.inode
        });
        if !same {
            if !std::thread::panicking() {
                panic!("fixture root changed");
            }
            return;
        }
        if let Err(error) = fs::remove_dir_all(&self.root)
            && !std::thread::panicking()
        {
            panic!("fixture cleanup failed: {error}");
        }
    }
}
fn private_root(label: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!(
        "jvd-caller-{label}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    mkdir(&path);
    path
}
fn genesis() -> Package {
    Package {
        manifest: GENESIS.to_vec(),
        files: vec![AUTHORS.to_vec(), BOOKS_A.to_vec()],
    }
}

pub fn child(parent: [u8; 32], nonce: u8) -> Package {
    sealed_child(parent, nonce, BOOKS_B)
}
pub fn deletion(parent: [u8; 32], nonce: u8) -> Package {
    let first = BOOKS_B.split_inclusive(|&b| b == b'\n').next().unwrap();
    sealed_child(parent, nonce, first)
}
fn sealed_child(parent: [u8; 32], nonce: u8, books: &[u8]) -> Package {
    let raw = CHILD.strip_suffix('\n').unwrap();
    let old_parent = "07".repeat(32);
    let old_nonce = "0b".repeat(24);
    assert!(raw.contains(&old_parent) && raw.contains(&old_nonce));
    let raw = raw
        .replacen(&old_parent, &hex(&parent), 1)
        .replacen(&old_nonce, &hex(&[nonce; 24]), 1)
        .replacen(
            &hex(&Sha256::digest(BOOKS_B)),
            &hex(&Sha256::digest(books)),
            1,
        );
    let tag_at = raw.rfind(",\"tag\":\"").unwrap();
    let unsigned = format!("{}}}", &raw[..tag_at]);
    let aad = format!("[\"manifest\",{unsigned}]");
    let key = [4; 32];
    let nonce_bytes = [nonce; 24];
    let cipher = XChaCha20Poly1305::new((&key).into());
    let tag = cipher
        .encrypt(
            (&nonce_bytes).into(),
            Payload {
                msg: b"",
                aad: aad.as_bytes(),
            },
        )
        .unwrap();
    let sealed = format!(
        "{},\"tag\":\"{}\"}}\n",
        &raw[..tag_at],
        URL_SAFE_NO_PAD.encode(tag)
    );
    let package = Package {
        manifest: sealed.into_bytes(),
        files: vec![AUTHORS.to_vec(), books.to_vec()],
    };
    verify_child(&package, parent, nonce);
    package
}
fn verify_child(package: &Package, parent: [u8; 32], nonce: u8) {
    let value: serde_json::Value = serde_json::from_slice(&package.manifest).unwrap();
    assert_eq!(value["parents"][0], hex(&parent));
    assert_eq!(value["nonce"], hex(&[nonce; 24]));
    for (entry, file) in value["files"]
        .as_array()
        .unwrap()
        .iter()
        .zip(&package.files)
    {
        assert_eq!(entry[1], hex(&Sha256::digest(file)));
    }
    let first = BOOKS_B.split_inclusive(|&b| b == b'\n').next().unwrap();
    let old_first = BOOKS_A.split_inclusive(|&b| b == b'\n').next().unwrap();
    let second = package.files[1].strip_prefix(first).unwrap();
    let old_second = BOOKS_A.strip_prefix(old_first).unwrap();
    assert!(
        first != old_first
            && (second.is_empty() || second == old_second)
            && AUTHORS == package.files[0]
    );
    let sealed = std::str::from_utf8(&package.manifest)
        .unwrap()
        .trim_end_matches('\n');
    let at = sealed.rfind(",\"tag\":\"").unwrap();
    let unsigned = format!("{}}}", &sealed[..at]);
    let aad = format!("[\"manifest\",{unsigned}]");
    let tag = URL_SAFE_NO_PAD
        .decode(value["tag"].as_str().unwrap())
        .unwrap();
    let cipher = XChaCha20Poly1305::new((&[4; 32]).into());
    assert_eq!(
        cipher
            .decrypt(
                (&[nonce; 24]).into(),
                Payload {
                    msg: &tag,
                    aad: aad.as_bytes()
                }
            )
            .unwrap(),
        b""
    );
}

pub fn changed_line() -> Vec<u8> {
    BOOKS_B
        .split_inclusive(|&b| b == b'\n')
        .next()
        .unwrap()
        .to_vec()
}
pub fn verify_git_head(before: &Head, after: &Head, package: &Package) {
    let Proof::Git { attempt } = &after.proof else {
        panic!("expected Git proof")
    };
    let mut tree = Vec::new();
    for (i, file) in package.files.iter().enumerate() {
        tree.extend(format!("100644 {i:03}\0").as_bytes());
        tree.extend(git_hash("blob", file));
    }
    tree.extend(b"100644 manifest\0");
    tree.extend(git_hash("blob", &package.manifest));
    let who = "Vault <vault@invalid> 0 +0000";
    let commit = format!(
        "tree {}\nparent {}\nauthor {who}\ncommitter {who}\n\njv-encrypted-2 {} {}\n",
        hex(&git_hash("tree", &tree)),
        hex(&before.successor),
        hex(&VAULT),
        hex(attempt)
    );
    let expected = git_hash("commit", commit.as_bytes());
    assert!(after.revision.as_slice() == expected && after.successor == expected);
    assert!(after.parent == Some(before.successor));
    assert!(after.fingerprint == package.fingerprint());
}

pub fn verify_opaque_head(before: &Head, after: &Head, package: &Package) {
    assert!(matches!(&after.proof, Proof::Opaque));
    let revision: &[u8] = if before.revision == b"opaque-A" {
        b"\x901"
    } else {
        b"\x903"
    };
    assert!(after.revision.as_slice() == revision);
    assert!(after.parent == Some(before.successor));
    let expected: [u8; 32] = Sha256::digest(&package.manifest).into();
    assert!(after.successor == expected);
    assert!(after.fingerprint == package.fingerprint());
}

fn git_hash(kind: &str, data: &[u8]) -> [u8; 32] {
    let header = format!("{kind} {}\0", data.len());
    Sha256::new()
        .chain_update(header.as_bytes())
        .chain_update(data)
        .finalize()
        .into()
}
