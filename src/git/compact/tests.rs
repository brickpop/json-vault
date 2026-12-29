use super::*;
use crate::{DbSchema, Edit, Model, Options, Type, Vault};
use serde_json::json;
use std::{
    cell::RefCell,
    io::Write,
    process::{Command, Stdio},
};

fn schema() -> DbSchema {
    DbSchema::new(1)
        .add_model(
            Model::closed("items")
                .primary_key("id", Type::Text)
                .required("v", Type::Text),
        )
        .build()
        .unwrap()
}
fn load(path: &Path) -> Vault {
    Vault::open(path, schema(), Options::plain()).unwrap()
}
fn save(v: &Vault, s: &str) {
    v.db()
        .apply(
            v.db().view().revision(),
            vec![Edit::put("items", json!({"id":"a","v":s}))],
        )
        .unwrap();
    v.save().unwrap();
}
fn first_pack(p: &Path) {
    let v = Vault::create(p, schema(), Options::plain(), ObjectFormat::Sha1).unwrap();
    save(&v, "old");
    drop(v);
    Vault::compact(p).unwrap();
}
fn fixture(p: &Path) {
    first_pack(p);
    save(&load(p), "current");
}
fn verify(v: &Vault, s: &str) {
    assert_eq!(
        v.db()
            .view()
            .collection("items")
            .unwrap()
            .find()
            .collect()
            .unwrap(),
        [json!({"id":"a","v":s})]
    );
}
fn single(p: &Path) {
    let names: Vec<_> = p
        .join("objects/pack")
        .read_dir()
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(names.len(), 2, "{names:?}");
    assert!(names[0].with_extension("idx").is_file() && names[0].with_extension("pack").is_file());
}

#[test]
fn exact_limits_and_duplicates() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("v");
    let v = Vault::create(&p, schema(), Options::plain(), ObjectFormat::Sha1).unwrap();
    save(&v, "old");
    save(&v, "current");
    drop(v);
    let dir = p.join("objects/pack");
    fs::create_dir_all(&dir).unwrap();
    let (repo, head) = open(&p, 1 << 20).unwrap();
    let files = Inventory::list(&dir, 40).unwrap();
    let ids = files.ids(head.0.kind(), 100).unwrap();
    let sizes = ids
        .iter()
        .map(|id| repo.find_header(*id).unwrap().size())
        .collect::<Vec<_>>();
    let exact = Budget {
        count: ids.len() as u32,
        bytes: sizes.iter().sum(),
        max: *sizes.iter().max().unwrap() as usize,
    };
    let duplicate = files.loose[0].1.clone();
    let data = fs::read(&duplicate).unwrap();
    drop(repo);
    compact(&p, exact).unwrap();
    let idx = dir.read_dir().unwrap().next().unwrap().unwrap().path();
    for ext in ["idx", "pack"] {
        fs::copy(
            idx.with_extension(ext),
            dir.join(format!("pack-{}.{ext}", "a".repeat(40))),
        )
        .unwrap();
    }
    fs::write(&duplicate, &data).unwrap();
    for smaller in [
        Budget {
            count: exact.count - 1,
            ..exact
        },
        Budget {
            bytes: exact.bytes - 1,
            ..exact
        },
        Budget {
            max: exact.max - 1,
            ..exact
        },
    ] {
        assert_eq!(
            compact(&p, smaller),
            Err(Limits),
            "max {} count {} bytes {}",
            smaller.max,
            smaller.count,
            smaller.bytes
        );
        assert_eq!(fs::read(&duplicate).unwrap(), data);
        assert_eq!(dir.read_dir().unwrap().count(), 4);
    }
    compact(&p, exact).unwrap();
    single(&p);
    assert!(!duplicate.exists());
    let (repo, _) = open(&p, 1 << 20).unwrap();
    let bytes = vec![42; exact.max + 1];
    let id = repo.write_blob(&bytes).unwrap().detach();
    let path = loose(&repo, id);
    drop(repo);
    let budget = Budget {
        count: exact.count + 1,
        bytes: exact.bytes + bytes.len() as u64,
        ..exact
    };
    assert_eq!(
        compact(
            &p,
            Budget {
                bytes: budget.bytes - 1,
                ..budget
            }
        ),
        Err(Limits)
    );
    compact(&p, budget).unwrap();
    assert!(path.exists());
    verify(&load(&p), "current");
}

#[derive(Default)]
struct Trace {
    steps: Vec<&'static str>,
    fail: usize,
    exit: bool,
}
thread_local! {static TRACE: RefCell<Trace>=RefCell::default();}
pub(super) fn stop(point: &'static str) -> Result<()> {
    TRACE.with_borrow_mut(|t| {
        t.steps.push(point);
        if t.steps.len() == t.fail {
            if t.exit {
                std::process::exit(73)
            }
            return Err(Io(io::ErrorKind::StorageFull));
        }
        Ok(())
    })
}
#[test]
#[ignore = "started by interruptions"]
fn crash() {
    assert!(
        std::env::args()
            .skip(1)
            .eq(["--exact", "git::compact::tests::crash", "--ignored"])
    );
    let mut line = String::new();
    io::stdin().read_line(&mut line).unwrap();
    let (token, n) = line.trim().split_once(' ').unwrap();
    assert_eq!(fs::read_to_string("launch").unwrap(), token);
    TRACE.replace(Trace {
        fail: n.parse().unwrap(),
        exit: true,
        ..Trace::default()
    });
    Vault::compact(Path::new("v")).unwrap();
}

// Two old indexes exercise interruption between retirements as well as publication.
fn multiple(p: &Path) {
    first_pack(p);
    let dir = p.join("objects/pack");
    let idx = dir.read_dir().unwrap().next().unwrap().unwrap().path();
    for ext in ["idx", "pack"] {
        fs::copy(
            idx.with_extension(ext),
            dir.join(format!("pack-{}.{ext}", "a".repeat(40))),
        )
        .unwrap();
    }
    assert!(
        Command::new("git")
            .current_dir(p)
            .args(["multi-pack-index", "write", "--bitmap"])
            .status()
            .unwrap()
            .success()
    );
    let index = fs::read(dir.join("multi-pack-index")).unwrap();
    let digest = crate::serialization::hex(&index[index.len() - 20..]);
    let side = dir.join(format!("multi-pack-index-{digest}"));
    assert!(side.with_extension("bitmap").is_file());
    // Git can embed the reverse index. Exercise the separate side file too.
    if !side.with_extension("rev").exists() {
        fs::write(side.with_extension("rev"), []).unwrap();
    }
    fs::write(idx.with_extension("mtimes"), []).unwrap();
    save(&load(p), "current");
}
#[test]
fn interruptions() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("v");
    multiple(&p);
    TRACE.take();
    Vault::compact(&p).unwrap();
    let steps = TRACE.take().steps;
    assert_eq!(&steps[9..13], ["delete", "delete", "delete", "folder sync"]);
    let switches = steps
        .iter()
        .copied()
        .filter(|s| *s != "delete")
        .collect::<Vec<_>>();
    assert_eq!(
        switches,
        [
            "header",
            "written",
            "indexed",
            "file sync",
            "file sync",
            "folder sync",
            "rename",
            "rename",
            "folder sync",
            "folder sync",
            "rename",
            "rename",
            "folder sync",
            "folder sync"
        ]
    );
    for fail in 1..=steps.len() {
        for exit in [false, true] {
            for save_first in [false, true] {
                let tmp = tempfile::tempdir().unwrap();
                let p = tmp.path().join("v");
                multiple(&p);
                if exit {
                    let token = crate::serialization::hex(getrandom::u64().unwrap().to_be_bytes());
                    fs::write(tmp.path().join("launch"), &token).unwrap();
                    let mut child = Command::new(std::env::current_exe().unwrap())
                        .args(["--exact", "git::compact::tests::crash", "--ignored"])
                        .current_dir(tmp.path())
                        .stdin(Stdio::piped())
                        .stdout(Stdio::null())
                        .spawn()
                        .unwrap();
                    writeln!(child.stdin.take().unwrap(), "{token} {fail}").unwrap();
                    assert_eq!(child.wait().unwrap().code(), Some(73));
                } else {
                    TRACE.replace(Trace {
                        fail,
                        ..Trace::default()
                    });
                    assert_eq!(Vault::compact(&p), Err(Io(io::ErrorKind::StorageFull)));
                    assert_eq!(TRACE.take().steps, steps[..fail]);
                }
                let v = load(&p);
                verify(&v, "current");
                if save_first {
                    save(&v, "later");
                }
                drop(v);
                Vault::compact(&p).unwrap();
                single(&p);
                for bucket in p.join("objects").read_dir().unwrap() {
                    let bucket = bucket.unwrap();
                    if bucket.file_name().len() == 2 {
                        assert!(bucket.path().read_dir().unwrap().next().is_none());
                    }
                }
                verify(&load(&p), if save_first { "later" } else { "current" });
            }
        }
    }
}

fn flip(file: &Path, at: usize) {
    let mut data = fs::read(file).unwrap();
    data[at] ^= 1;
    let old = file.with_extension("old");
    fs::rename(file, &old).unwrap();
    fs::write(file, data).unwrap();
    #[cfg(windows)]
    writable(&old).unwrap();
    fs::remove_file(old).unwrap();
}

#[test]
fn broken_objects() {
    for packed in [false, true] {
        for reachable in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let p = tmp.path().join("v");
            fixture(&p);
            let (repo, head) = open(&p, 1 << 20).unwrap();
            let id = if reachable {
                head.0
            } else {
                repo.write_blob("left behind").unwrap().detach()
            };
            let mut file = loose(&repo, id);
            drop(repo);
            let mut at = 0;
            if packed {
                Vault::compact(&p).unwrap();
                let dir = p.join("objects/pack");
                let idx = Inventory::list(&dir, 40)
                    .unwrap()
                    .packs
                    .pop()
                    .unwrap()
                    .index;
                file = idx.with_extension("pack");
                let index = inventory::load_index(&idx, id.kind()).unwrap();
                let offset = index.pack_offset_at_index(index.lookup(id).unwrap());
                drop(index);
                let mut source = io::BufReader::new(File::open(&file).unwrap());
                use io::Seek;
                source.seek(io::SeekFrom::Start(offset)).unwrap();
                at = gix_pack::data::Entry::from_read(&mut source, offset, 20)
                    .unwrap()
                    .data_offset as usize;
                drop(source);
            }
            flip(&file, at);
            let damaged = fs::read(&file).unwrap();
            if packed {
                Vault::compact(&p).unwrap();
                single(&p);
                assert_eq!(fs::read(&file).unwrap(), damaged);
                let (repo, _) = open(&p, 1 << 20).unwrap();
                repo.write_blob("another object").unwrap();
            }
            let result = Vault::compact(&p);
            if reachable {
                assert_eq!(result, Err(Damaged));
            } else {
                result.unwrap();
                verify(&load(&p), "current");
            }
            assert_eq!(fs::read(&file).unwrap(), damaged);
        }
    }
}

#[test]
fn mismatched_pack_stays() {
    for at in [11, usize::MAX] {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("v");
        fixture(&p);
        let dir = p.join("objects/pack");
        let idx = Inventory::list(&dir, 40)
            .unwrap()
            .packs
            .pop()
            .unwrap()
            .index;
        let pack = idx.with_extension("pack");
        let mut bytes = fs::read(&pack).unwrap();
        if at == 11 {
            bytes[11] += 1;
        } else {
            *bytes.last_mut().unwrap() ^= 1;
        }
        fs::write(&pack, &bytes).unwrap();
        Vault::compact(&p).unwrap();
        assert!(idx.is_file());
        assert_eq!(fs::read(pack).unwrap(), bytes);
        assert_eq!(dir.read_dir().unwrap().count(), 4);
        verify(&load(&p), "current");
    }
}

#[test]
fn lost_directory_updates() {
    for renamed in [1, 2] {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("v");
        fixture(&p);
        let dir = p.join("objects/pack");
        let prior: Vec<_> = dir.read_dir().unwrap().map(|e| e.unwrap().path()).collect();
        // Replay only the folder entries made durable at the first directory sync.
        let first = 6; // First six events through folder sync, asserted by interruptions.
        TRACE.replace(Trace {
            fail: first + renamed,
            ..Trace::default()
        });
        assert_eq!(Vault::compact(&p), Err(Io(io::ErrorKind::StorageFull)));
        let steps = TRACE.take().steps;
        assert_eq!(&steps[first..], vec!["rename"; renamed]);
        assert_eq!(steps[first - 1], "folder sync");
        let files = dir
            .read_dir()
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect::<Vec<_>>();
        for path in files {
            if prior.contains(&path) {
                continue;
            }
            if path.extension().is_some_and(|s| s == "idx") {
                fs::rename(
                    &path,
                    dir.join(format!(
                        "{MARKER}{}",
                        path.file_stem().unwrap().to_str().unwrap()
                    )),
                )
                .unwrap();
            } else if path.extension().is_some_and(|s| s == "pack") {
                fs::rename(&path, dir.join(TEMP)).unwrap();
            }
        }
        verify(&load(&p), "current");
        Vault::compact(&p).unwrap();
        single(&p);
    }
}

#[cfg(windows)]
#[test]
#[ignore = "started by blocked_pack"]
fn hold_pack() {
    use std::os::windows::fs::OpenOptionsExt;
    let pack = Inventory::list(Path::new("v/objects/pack"), 40)
        .unwrap()
        .packs
        .pop()
        .unwrap()
        .index
        .with_extension("pack");
    let _file = File::options().read(true).share_mode(1).open(pack).unwrap();
    println!("\nheld");
    io::stdout().flush().unwrap();
    io::stdin().read_line(&mut String::new()).unwrap();
}

#[cfg(windows)]
#[test]
fn blocked_pack() {
    use io::{BufRead, Read};
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("v");
    fixture(&p);
    let dir = p.join("objects/pack");
    for file in dir.read_dir().unwrap() {
        let path = file.unwrap().path();
        let mut mode = path.metadata().unwrap().permissions();
        mode.set_readonly(true);
        fs::set_permissions(path, mode).unwrap();
    }
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "git::compact::tests::hold_pack",
            "--ignored",
            "--nocapture",
        ])
        .current_dir(tmp.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = io::BufReader::new(child.stdout.take().unwrap());
    assert!(
        output
            .by_ref()
            .lines()
            .map_while(|line| line.ok())
            .any(|line| line == "held")
    );
    let result = Vault::compact(&p);
    assert!(child.wait().unwrap().success());
    assert!(matches!(result, Err(Io(_))));
    Vault::compact(&p).unwrap();
    single(&p);
    verify(&load(&p), "current");
}

#[test]
fn protected_pack_survives_marker_cleanup() {
    for ext in ["keep", "promisor"] {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("v");
        first_pack(&p);
        let dir = p.join("objects/pack");
        let name = format!("pack-{}", "b".repeat(40));
        let pack = dir.join(format!("{name}.pack"));
        let marker = dir.join(format!("{MARKER}{name}"));
        fs::write(&pack, b"protected").unwrap();
        fs::write(pack.with_extension(ext), []).unwrap();
        fs::write(&marker, []).unwrap();
        Vault::compact(&p).unwrap();
        assert!(!marker.exists());
        assert_eq!(fs::read(pack).unwrap(), b"protected");
    }
}
