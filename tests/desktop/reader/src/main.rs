//! Read a pre-existing snapshot without a client codec or writable repository API.
use json_vault_local_git::{LocalGit, Profile, Selection, Storage};
use std::{
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

const MAX_DEPTH: usize = 32;
const MAX_ENTRIES: usize = 8192;
const MAX_FILE: u64 = 8 * 1024 * 1024;
const MAX_BYTES: u64 = 64 * 1024 * 1024;

type Entry = (PathBuf, bool, u64, SystemTime, Vec<u8>);

fn bounded_read(path: &Path) -> Vec<u8> {
    use std::io::Read;
    let mut bytes = Vec::new();
    fs::File::open(path)
        .unwrap()
        .take(MAX_FILE + 1)
        .read_to_end(&mut bytes)
        .unwrap();
    assert!(bytes.len() as u64 <= MAX_FILE, "fixture file limit");
    bytes
}

fn redirected(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn inventory_with_limit(path: &Path, max_entries: usize) -> Vec<Entry> {
    fn walk(
        root: &Path,
        path: &Path,
        depth: usize,
        total: &mut u64,
        remaining: &mut usize,
        out: &mut Vec<Entry>,
    ) {
        assert!(depth <= MAX_DEPTH, "fixture depth limit");
        let meta = fs::symlink_metadata(path).unwrap();
        assert!(!redirected(&meta), "fixture contains redirect");
        let relative = path.strip_prefix(root).unwrap().to_path_buf();
        if meta.is_dir() {
            out.push((relative, true, 0, meta.modified().unwrap(), vec![]));
            // Collect only a bounded number of names before walking children.
            let mut children = Vec::new();
            for entry in fs::read_dir(path).unwrap() {
                assert!(*remaining > 0, "fixture entry limit");
                *remaining -= 1;
                children.push(entry.unwrap().path());
            }
            children.sort();
            for child in children {
                walk(root, &child, depth + 1, total, remaining, out);
            }
        } else {
            assert!(
                meta.is_file() && meta.len() <= MAX_FILE,
                "fixture file limit"
            );
            *total = total.checked_add(meta.len()).expect("fixture byte limit");
            assert!(*total <= MAX_BYTES, "fixture byte limit");
            out.push((
                relative,
                false,
                meta.len(),
                meta.modified().unwrap(),
                bounded_read(path),
            ));
        }
    }
    let mut result = Vec::new();
    let mut total = 0;
    assert!(max_entries > 0);
    let mut remaining = max_entries - 1;
    walk(path, path, 0, &mut total, &mut remaining, &mut result);
    result
}

fn inventory(path: &Path) -> Vec<Entry> {
    inventory_with_limit(path, MAX_ENTRIES)
}

fn hex(raw: &str) -> Vec<u8> {
    assert!(raw.len().is_multiple_of(2));
    (0..raw.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&raw[i..i + 2], 16).unwrap())
        .collect()
}

fn main() {
    let mut args = std::env::args_os().skip(1);
    let parent = PathBuf::from(args.next().expect("parent"));
    let name = args.next().expect("name").into_string().unwrap();
    let profile = match args.next().expect("profile").to_str().unwrap() {
        "plain" => Profile::Plain1,
        "encrypted" => Profile::Encrypted2,
        _ => panic!("profile"),
    };
    let vault = hex(&args.next().expect("vault id").into_string().unwrap());
    let vault: [u8; 16] = vault.try_into().expect("16-byte vault id");
    let revision = hex(&args.next().expect("revision").into_string().unwrap());
    let manifest = bounded_read(Path::new(&args.next().expect("expected manifest")));
    let collections = args
        .map(|path| bounded_read(Path::new(&path)))
        .collect::<Vec<_>>();
    assert!(!collections.is_empty());
    let before = inventory(&parent);
    let source = LocalGit::qualify(&parent, &name, profile).unwrap();
    let selection = source.observe(vault).unwrap();
    assert_eq!(selection.revision_id(), revision);
    let snapshot = selection.fetch().unwrap();
    assert_eq!(snapshot.profile(), profile);
    assert_eq!(snapshot.vault_id(), vault);
    assert_eq!(snapshot.revision_id(), revision);
    assert!(snapshot.manifest() == manifest, "manifest mismatch");
    if !snapshot
        .collections()
        .eq(collections.iter().map(Vec::as_slice))
    {
        eprintln!("collection mismatch");
        std::process::exit(42);
    }
    assert!(inventory(&parent) == before, "read changed repository");
    println!("desktop_reader ok");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "desktop-reader-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&path).unwrap();
        path
    }

    #[test]
    fn bounded_inventory() {
        let large = root("large");
        fs::File::create(large.join("large"))
            .unwrap()
            .set_len(MAX_FILE + 1)
            .unwrap();
        assert!(std::panic::catch_unwind(|| inventory(&large)).is_err());
        fs::remove_dir_all(large).unwrap();

        let deep = root("deep");
        let mut next = deep.clone();
        for _ in 0..=MAX_DEPTH {
            next = next.join("d");
            fs::create_dir(&next).unwrap();
        }
        assert!(std::panic::catch_unwind(|| inventory(&deep)).is_err());
        fs::remove_dir_all(deep).unwrap();

        let broad = root("breadth");
        fs::create_dir(broad.join("a")).unwrap();
        fs::write(broad.join("b"), []).unwrap();
        fs::write(broad.join("c"), []).unwrap();
        fs::write(broad.join("a").join("d"), []).unwrap();
        let error = std::panic::catch_unwind(|| inventory_with_limit(&broad, 4)).unwrap_err();
        assert_eq!(error.downcast_ref::<&str>(), Some(&"fixture entry limit"));
        fs::remove_dir_all(broad).unwrap();
    }
}
