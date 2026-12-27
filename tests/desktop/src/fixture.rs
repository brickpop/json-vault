//! Independent loose Git fixtures for the read-only consumer.
use flate2::{Compression, write::ZlibEncoder};
use sha2::{Digest, Sha256};
use std::{fs, io::Write, path::Path};

const CONFIG: &[u8] =
    b"[core]\nrepositoryformatversion = 1\nbare = true\n[extensions]\nobjectformat = sha256\n";
const VAULT: &str = "01010101010101010101010101010101";

fn mkdir(path: &Path) {
    if let Some(parent) = path.parent()
        && !parent.exists()
    {
        mkdir(parent);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(path).unwrap();
    }
    #[cfg(not(unix))]
    fs::create_dir(path).unwrap();
}
fn put(path: &Path, bytes: &[u8]) {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).unwrap().write_all(bytes).unwrap();
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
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
fn repo(
    parent: &Path,
    name: &str,
    profile: &str,
    manifest: &[u8],
    collections: &[&[u8]],
) -> String {
    let root = parent.join(name);
    for sub in [
        "objects/info",
        "objects/pack",
        "refs/heads",
        "refs/tags",
        "jv-tmp",
    ] {
        mkdir(&root.join(sub));
    }
    put(&root.join("config"), CONFIG);
    put(&root.join("HEAD"), b"ref: refs/heads/vault\n");
    let mut tree = Vec::new();
    for (n, data) in collections.iter().enumerate() {
        tree.extend(format!("100644 {n:03}\0").as_bytes());
        tree.extend(object(&root, "blob", data));
    }
    tree.extend(b"100644 manifest\0");
    tree.extend(object(&root, "blob", manifest));
    let tree = hex(&object(&root, "tree", &tree));
    let who = "Vault <vault@invalid> 0 +0000";
    let attempt = "cd".repeat(16);
    let commit =
        format!("tree {tree}\nauthor {who}\ncommitter {who}\n\n{profile} {VAULT} {attempt}\n");
    let id = hex(&object(&root, "commit", commit.as_bytes()));
    put(&root.join("refs/heads/vault"), format!("{id}\n").as_bytes());
    id
}

pub fn invoke(parent: &Path, reader: &Path) {
    let fixtures = parent.join("reader-fixtures");
    let expected = parent.join("reader-expected");
    mkdir(&fixtures);
    mkdir(&expected);
    for (name, profile, label, manifest, first, second, expected_revision) in [
        (
            "plain.git",
            "plain",
            "jv-plain-1",
            b"{\"format\":1}\n".as_slice(),
            b"{\"first\":1}\n".as_slice(),
            b"{\"second\":2}\n".as_slice(),
            "4b2f3b7dd0220a5d39357ccbc60843f95863b509a4e30ff57da7a8fc853050fb",
        ),
        (
            "encrypted.git",
            "encrypted",
            "jv-encrypted-2",
            include_bytes!("../../../src/client/tests/genesis.json").as_slice(),
            include_bytes!("../../../src/client/tests/genesis.jsonl").as_slice(),
            b"second-ciphertext".as_slice(),
            "798df9960fd6d57de8f83290bfed771efa7346444bfd1cec9b3875848782cd6d",
        ),
    ] {
        let id = repo(&fixtures, name, label, manifest, &[first, second]);
        assert_eq!(id, expected_revision, "fixture revision changed");
        let prefix = expected.join(profile);
        mkdir(&prefix);
        let paths = ["manifest", "000", "001"].map(|n| prefix.join(n));
        for (path, data) in paths.iter().zip([manifest, first, second]) {
            put(path, data);
        }
        let output = std::process::Command::new(reader)
            .args([
                fixtures.as_os_str(),
                name.as_ref(),
                profile.as_ref(),
                VAULT.as_ref(),
                id.as_ref(),
            ])
            .args(&paths)
            .output()
            .unwrap();
        assert!(
            output.status.success() && output.stdout == b"desktop_reader ok\n",
            "reader failed"
        );
        // A reversed independent expectation must not pass.
        let reversed = std::process::Command::new(reader)
            .args([
                fixtures.as_os_str(),
                name.as_ref(),
                profile.as_ref(),
                VAULT.as_ref(),
                id.as_ref(),
            ])
            .args([&paths[0], &paths[2], &paths[1]])
            .output()
            .unwrap();
        assert!(
            order_mismatch(&reversed),
            "reader did not reject reversed collections at the comparison"
        );
        let unrelated = std::process::Command::new(reader)
            .args([
                fixtures.as_os_str(),
                name.as_ref(),
                profile.as_ref(),
                VAULT.as_ref(),
                id.as_ref(),
            ])
            .arg(prefix.join("missing"))
            .args([&paths[1], &paths[2]])
            .output()
            .unwrap();
        assert!(
            !unrelated.status.success() && !order_mismatch(&unrelated),
            "unrelated failure passed order control"
        );
    }
    assert!(!fixtures.join(".vault-lock").exists());
}

fn order_mismatch(result: &std::process::Output) -> bool {
    result.status.code() == Some(42)
        && result.stdout.is_empty()
        && result.stderr == b"collection mismatch\n"
}
