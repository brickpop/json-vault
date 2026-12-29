//! A damaged vault folder (disk error, truncated copy, sync tool) must be refused with an
//! error, never a panic, a hang or unbounded memory. `just test` runs a short pass;
//! `just corrupt` runs more seeds and cases.
#![cfg(not(target_arch = "wasm32"))]
use json_vault::{DbSchema, Edit, Model, ObjectFormat, Options, Type, Vault};
use serde_json::{Value, json};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};
#[path = "corruption/mutate.rs"]
mod mutate;
#[path = "corruption/pack.rs"]
mod pack;
use mutate::{Rng, guarded, mutations, rounds, seed, size};

// Peak heap use per open, counted by the allocator. Argon2 alone takes 64 MiB.
struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
fn add(n: usize) {
    PEAK.fetch_max(LIVE.fetch_add(n, Relaxed) + n, Relaxed);
}
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            add(l.size());
        }
        p
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc_zeroed(l) };
        if !p.is_null() {
            add(l.size());
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) };
        LIVE.fetch_sub(l.size(), Relaxed);
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        let q = unsafe { System.realloc(p, l, new) };
        if !q.is_null() {
            if new >= l.size() {
                add(new - l.size());
            } else {
                LIVE.fetch_sub(l.size() - new, Relaxed);
            }
        }
        q
    }
}
#[global_allocator]
static ALLOCATOR: Counting = Counting;
const MEMORY: usize = 256 << 20;

fn schema() -> DbSchema {
    DbSchema::new(1)
        .add_model(
            Model::closed("notes")
                .primary_key("id", Type::Text)
                .required("text", Type::Text),
        )
        .add_model(Model::closed("tags").primary_key("id", Type::Text))
        .build()
        .unwrap()
}
fn options(encrypted: bool) -> Options {
    if encrypted {
        Options::password("corruption-test".into())
    } else {
        Options::plain()
    }
}
fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().into()
}

/// Every row of every collection, in ID order.
fn rows(v: &Vault) -> Vec<Value> {
    let view = v.db().view();
    ["notes", "tags"]
        .into_iter()
        .flat_map(|c| {
            view.collection(c)
                .unwrap()
                .find()
                .iter()
                .unwrap()
                .collect::<Vec<_>>()
        })
        .collect()
}

/// A vault with a few saves, so the history has several commits and delta candidates.
fn build(path: &Path, encrypted: bool, collect: bool) {
    let v = Vault::create(path, schema(), options(encrypted), ObjectFormat::Sha256).unwrap();
    let body = "The quick brown fox jumps over the lazy dog. ".repeat(40);
    for i in 0..if collect { 12 } else { 3 } {
        let edits = (0..6)
            .map(|n| {
                Edit::put(
                    "notes",
                    json!({"id": format!("n{n}"), "text": format!("{body}{i}")}),
                )
            })
            .chain([Edit::put("tags", json!({"id": format!("t{i}")}))])
            .collect();
        v.db().apply(v.db().view().revision(), edits).unwrap();
        v.save().unwrap();
    }
    drop(v);
    if collect {
        git(path, &["gc", "--prune=now", "--quiet"]);
    }
}

fn files_of(root: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        for e in fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                pending.push(p);
            } else {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}
fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let target = to.join(e.file_name());
        if e.path().is_dir() {
            copy(&e.path(), &target);
        } else {
            fs::copy(e.path(), target).unwrap();
        }
    }
}
// Git writes objects read-only. Windows will not delete those.
fn writable(path: &Path) {
    #[cfg(windows)]
    {
        let mut permissions = fs::metadata(path).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(path, permissions).unwrap();
    }
    #[cfg(not(windows))]
    let _ = path;
}
fn replace(path: &Path, bytes: Option<&[u8]>) {
    writable(path);
    fs::remove_file(path).unwrap();
    if let Some(bytes) = bytes {
        fs::write(path, bytes).unwrap();
    }
}

enum Verdict {
    Refused,
    /// Opened, with these rows.
    Opened(Vec<Value>),
}
/// Open on a guarded thread and measure memory. Returns what an app would see.
fn open(case: &str, path: &Path, encrypted: bool) -> Verdict {
    let path = path.to_owned();
    PEAK.store(LIVE.load(Relaxed), Relaxed);
    let base = LIVE.load(Relaxed);
    let verdict = guarded(case, move || {
        match Vault::open(&path, schema(), options(encrypted)) {
            Ok(v) => Verdict::Opened(rows(&v)),
            Err(_) => Verdict::Refused,
        }
    });
    let used = PEAK.load(Relaxed).saturating_sub(base);
    assert!(used < MEMORY, "{} MiB used: {case}", used >> 20);
    verdict
}

#[test]
fn corruption() {
    let (rounds, long) = rounds();
    damaged_folders(rounds, long);
    pack::hostile_packs(long);
}

fn damaged_folders(rounds: u64, long: bool) {
    for (name, encrypted, collect) in [
        ("plain", false, false),
        ("encrypted", true, false),
        ("packed", false, true),
    ] {
        // Every open of an encrypted vault pays for Argon2, so only the long run covers it.
        if encrypted && !long {
            continue;
        }
        let mut tmp = tempfile::tempdir().unwrap();
        tmp.disable_cleanup(true);
        eprintln!("{name} corruption files: {}", tmp.path().display());
        let good = tmp.path().join("good");
        build(&good, encrypted, collect);
        let expected = match open(name, &good, encrypted) {
            Verdict::Opened(rows) => rows,
            Verdict::Refused => panic!("the undamaged {name} vault does not open"),
        };
        let files = files_of(&good);
        if collect {
            assert!(
                files
                    .iter()
                    .any(|f| f.extension().is_some_and(|e| e == "pack"))
            );
            assert!(
                files
                    .iter()
                    .any(|f| f.extension().is_some_and(|e| e == "idx"))
            );
        }
        let contents: Vec<Vec<u8>> = files.iter().map(|f| fs::read(f).unwrap()).collect();
        for round in 0..rounds {
            for (n, file) in files.iter().enumerate() {
                let relative = file.strip_prefix(&good).unwrap();
                let label = format!("{name}/{}", relative.display());
                let mut rng = Rng::new(seed(round, &label));
                let mut cases = mutations(&contents[n], &mut rng, size(long, encrypted));
                // Content from another file of the same vault, and a folder in its place.
                let other = rng.below(files.len());
                cases.push((
                    format!("content of file {other}"),
                    Some(contents[other].clone()),
                ));
                if long {
                    cases.push(("folder".into(), Some(vec![])));
                }
                for (how, bytes) in cases {
                    let case = format!("{label}: {how}, round {round}");
                    let copy_path = tmp.path().join("case");
                    let _ = fs::remove_dir_all(&copy_path);
                    copy(&good, &copy_path);
                    let target = copy_path.join(relative);
                    if how == "folder" {
                        replace(&target, None);
                        fs::create_dir(&target).unwrap();
                    } else {
                        replace(&target, bytes.as_deref());
                    }
                    // Opened is fine only if it returns exactly the saved rows
                    // (damage in an unused file). Other rows would be silent corruption.
                    if let Verdict::Opened(got) = open(&case, &copy_path, encrypted) {
                        assert_eq!(got, expected, "opened with other rows: {case}");
                    }
                }
            }
        }
        tmp.disable_cleanup(false);
    }
}
