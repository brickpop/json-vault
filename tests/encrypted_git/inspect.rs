use super::*;
use flate2::{Decompress, FlushDecompress, Status};
use std::{
    collections::BTreeMap,
    io::Read,
    os::unix::fs::MetadataExt,
    process::{Command, Stdio},
    time::Instant,
};

const PRIVATE: [&str; 9] = [
    PASSWORD, AUTHORS, BOOKS, LINK, TITLE, ADA, DRAFT, WAVES, TIDES,
];
const CAP: usize = 256 * 1024; // Tiny generated catalog, including loose object framing.

fn public(bytes: &[u8]) -> bool {
    !PRIVATE
        .iter()
        .any(|s| bytes.windows(s.len()).any(|w| w == s.as_bytes()))
}
pub fn clean(bytes: &[u8]) {
    assert!(public(bytes), "private fixture bytes");
}
fn compressed(bytes: &[u8]) -> bool {
    let mut decoder = Decompress::new(true);
    let mut out = Vec::with_capacity(CAP);
    matches!(
        decoder.decompress_vec(bytes, &mut out, FlushDecompress::Finish),
        Ok(Status::StreamEnd)
    ) && decoder.total_in() == bytes.len() as u64
        && public(&out)
}

#[test]
fn raw_and_compressed_controls() {
    use std::io::Write;
    for text in PRIVATE.into_iter().chain(["public"]) {
        let mut z = flate2::write::ZlibEncoder::new(vec![], flate2::Compression::default());
        z.write_all(text.as_bytes()).unwrap();
        let data = z.finish().unwrap();
        assert_eq!(public(text.as_bytes()), text == "public");
        assert_eq!(compressed(&data), text == "public");
        assert!(!compressed(&data[..data.len() - 1]));
    }
}

type Inventory = BTreeMap<PathBuf, (u64, i64, i64, Vec<u8>)>;
pub fn inventory(root: &Path) -> Inventory {
    fn walk(path: &Path, entries: &mut Inventory, depth: u8) {
        assert!(depth < 12 && entries.len() < 512);
        let meta = fs::symlink_metadata(path).unwrap();
        clean(path.file_name().unwrap().as_encoded_bytes());
        let mut data = vec![];
        if meta.is_file() {
            fs::File::open(path)
                .unwrap()
                .take(CAP as u64 + 1)
                .read_to_end(&mut data)
                .unwrap();
            assert!(data.len() <= CAP);
            clean(&data);
            let dir = path.parent().unwrap();
            let loose = dir.parent().is_some_and(|p| p.ends_with("objects"));
            let temporary = dir.ends_with("jv-tmp")
                && !(data.len() == 65
                    && data.ends_with(b"\n")
                    && data[..64].iter().all(u8::is_ascii_hexdigit));
            if loose || temporary {
                assert!(compressed(&data), "invalid or private object");
            }
        } else {
            assert!(meta.is_dir());
        }
        entries.insert(
            path.into(),
            (meta.ino(), meta.ctime(), meta.ctime_nsec(), data),
        );
        if meta.is_dir() {
            for item in fs::read_dir(path).unwrap() {
                walk(&item.unwrap().path(), entries, depth + 1);
            }
        }
    }
    let mut entries = Inventory::new();
    walk(root, &mut entries, 0);
    entries
}
pub fn tree(root: &Path) {
    inventory(root);
}

pub struct Snapshot {
    pub author: Vec<u8>,
    pub books: Vec<Vec<u8>>,
}

// Only the clean smoke fixture goes through this independent reader.
pub fn snapshot(root: &Path) -> Snapshot {
    let home = root.join("empty");
    if !home.exists() {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
    }
    let executable = git::executable();
    let git = |args: &[&str]| {
        let mut child = Command::new(&executable)
            .current_dir(root.join(REPO))
            .env_clear()
            .env("HOME", &home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ALLOW_PROTOCOL", "")
            .args([
                "--no-pager",
                "--no-replace-objects",
                "--git-dir=.",
                "-c",
                "protocol.allow=never",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "credential.helper=",
            ])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + TIMEOUT;
        while child.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("Git timeout");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let output = child.wait_with_output().unwrap();
        clean(&output.stdout);
        clean(&output.stderr);
        assert!(output.status.success());
        output.stdout
    };
    assert!(git(&["rev-parse", "--show-object-format"]) == b"sha256\n");
    assert!(
        git(&[
            "ls-tree",
            "--format=%(objectmode) %(objecttype) %(path)",
            "HEAD"
        ]) == b"100644 blob 000\n100644 blob 001\n100644 blob manifest\n"
    );
    let commit = git(&["cat-file", "commit", "HEAD"]);
    assert!(
        commit
            .split(|b| *b == b'\n')
            .any(|line| line.starts_with(b"jv-encrypted-2 "))
    );
    let manifest: Document =
        serde_json::from_slice(&git(&["cat-file", "blob", "HEAD:manifest"])).expect("manifest");
    assert!(manifest["format"] == 2);
    let author = git(&["cat-file", "blob", "HEAD:000"]);
    let books = git(&["cat-file", "blob", "HEAD:001"])
        .split_inclusive(|b| *b == b'\n')
        .map(<[u8]>::to_vec)
        .collect();
    Snapshot { author, books }
}
