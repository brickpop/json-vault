use super::*;
use lsondb::{Error, RowConflict};
use std::path::PathBuf;

struct Pair {
    dir: tempfile::TempDir,
    path: PathBuf,
    a: Vault,
    b: Vault,
    remote: Remote,
    host: Host,
}
fn catalog() -> DbSchema {
    DbSchema::new(1)
        .add_model(
            Model::closed("books")
                .primary_key("id", Type::Text)
                .required("v", Type::Text),
        )
        .add_model(
            Model::closed("notes")
                .primary_key("key", Type::Text)
                .required("book", Type::reference("books")),
        )
        .build()
        .unwrap()
}
fn note(id: &str) -> Edit {
    Edit::put("notes", json!({"key":id,"book":"1"}))
}
fn edit(v: &Vault, edits: Vec<Edit>) {
    v.db().apply(v.db().view().revision(), edits).unwrap();
}
fn pair() -> Pair {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a");
    let host = Host::new("sha1");
    let remote = host.remote();
    let a = Vault::create(&path, catalog(), Options::plain(), ObjectFormat::Sha1).unwrap();
    assert!(matches!(a.fetch(&remote, &[]), Err(VaultError::NotFound)));
    put(&a, "base");
    a.save().unwrap();
    a.push(&remote).unwrap();
    let b = Vault::download(&remote, &dir.path().join("b"), catalog(), Options::plain()).unwrap();
    Pair {
        dir,
        path,
        a,
        b,
        remote,
        host,
    }
}

#[test]
fn keep_local_and_take_remote_in_one_linear_save() {
    let f = pair();
    let (a, b, path, remote) = (f.a, f.b, f.path, f.remote);
    assert!(a.fetch(&remote, &[]).unwrap().is_none());
    put(&a, "local");
    let local = a.save().unwrap();
    let before = f.host.requests();
    assert!(a.fetch(&remote, &[]).unwrap().is_none());
    assert_eq!(f.host.requests(), before);
    put(&b, "remote");
    edit(&b, vec![note("n")]);
    let tip = b.save().unwrap();
    b.push(&remote).unwrap();
    let inc = a.fetch(&remote, &[]).unwrap().unwrap();
    assert_eq!(inc.changes(), vec![note("n")]);
    let [
        RowConflict {
            collection,
            id,
            base,
            local: mine,
            remote: theirs,
        },
    ]: [RowConflict; 1] = inc
        .conflicts()
        .try_into()
        .unwrap_or_else(|_| panic!("expected one conflict"));
    assert_eq!((collection.as_str(), id.as_str()), ("books", "1"));
    assert_eq!(base, Some(json!({"id":"1","v":"base"})));
    assert_eq!(mine, Some(json!({"id":"1","v":"local"})));
    assert_eq!(theirs, Some(json!({"id":"1","v":"remote"})));
    for edits in [vec![], vec![Edit::update("books", "1", json!({"v":"x"}))]] {
        assert_eq!(a.merge(&inc, edits), Err(VaultError::Unresolved));
    }
    assert_eq!(
        a.merge(&inc, vec![Edit::delete("books", "1")]),
        Err(VaultError::Schema(Error::Reference))
    );
    assert!(a.changes().is_empty());
    a.merge(&inc, vec![Edit::put("books", mine.unwrap())])
        .unwrap();
    assert_eq!(a.changes(), vec![note("n")]);
    assert_eq!(a.head(), local);
    assert_eq!(a.push(&remote), Err(VaultError::Conflict));
    assert_eq!(
        Vault::open(&path, catalog(), Options::plain())
            .unwrap()
            .head(),
        local
    );
    let merged = a.save().unwrap();
    assert_ne!(merged, tip);
    assert_eq!(
        git(&path, &["rev-parse", "main^"]),
        format!("{tip}\n").as_bytes()
    );
    let fresh = Vault::open(&path, catalog(), Options::plain()).unwrap();
    assert_eq!(get(&fresh), "local");
    assert!(
        fresh
            .db()
            .view()
            .collection("notes")
            .unwrap()
            .get("n")
            .unwrap()
            .is_some()
    );
    assert_eq!(a.push(&remote), Ok(merged));
}

#[test]
fn pending_merge_can_commit_without_row_changes() {
    let f = pair();
    let (a, b) = (&f.a, &f.b);
    put(a, "local");
    let local = a.save().unwrap();
    put(b, "remote");
    let tip = b.save().unwrap();
    b.push(&f.remote).unwrap();

    let incoming = a.fetch(&f.remote, &[]).unwrap().unwrap();
    let mine = incoming.conflicts().remove(0).local.unwrap();
    a.merge(&incoming, vec![Edit::put("books", mine)]).unwrap();
    assert!(!a.has_changes());
    assert!(a.changes().is_empty());
    assert_eq!(a.head(), local);

    let merged = a.save().unwrap();
    assert_ne!(merged, local);
    assert_ne!(merged, tip);
    assert_eq!(
        git(&f.path, &["rev-parse", "main^"]),
        format!("{tip}\n").as_bytes()
    );
    assert_eq!(get(a), "local");
}

#[test]
fn stale_and_pending_parent() {
    let f = pair();
    let (a, b, r) = (&f.a, &f.b, &f.remote);
    let initial = a.head();
    let requests = f.host.requests();
    assert!(a.fetch(r, &[]).unwrap().is_none());
    assert_eq!(f.host.requests(), requests);
    put(b, "next");
    b.save().unwrap();
    b.push(r).unwrap();
    let fetch = || a.fetch(r, &[]).unwrap().unwrap();
    let stale = |inc| assert_eq!(a.merge(&inc, vec![]), Err(VaultError::Stale));
    let inc = fetch();
    assert_eq!(b.merge(&inc, vec![]), Err(VaultError::Stale));
    put(a, "edited");
    stale(inc);
    let inc = fetch();
    a.discard().unwrap();
    stale(inc);
    put(a, "local intermediary");
    a.save().unwrap();
    put(a, "next");
    let inc = fetch();
    a.save().unwrap();
    stale(inc);
    // Same rows but distinct commit history.
    let inc = fetch();
    assert!(inc.changes().is_empty());
    assert!(inc.conflicts().is_empty());
    a.merge(&inc, vec![]).unwrap();
    stale(inc);
    let requests = f.host.requests();
    assert!(a.fetch(r, &[]).unwrap().is_none());
    assert_eq!(f.host.requests(), requests);
    let old = a.head();
    assert_ne!(old, initial);
    a.discard().unwrap();
    assert_eq!(get(a), "next");
    assert_eq!(a.save(), Ok(old));
    a.merge(&fetch(), vec![]).unwrap();
    let fork = Host::new("sha1");
    a.push(&fork.remote()).unwrap();
    assert!(matches!(
        a.fetch(&fork.remote(), &[]),
        Err(VaultError::Unrelated)
    ));
    put(b, "third");
    let tip = b.save().unwrap();
    b.push(r).unwrap();
    let inc = fetch();
    assert!(inc.conflicts().is_empty());
    a.merge(&inc, vec![]).unwrap();
    assert_eq!(a.save(), Ok(tip));
    git(&f.path, &["fsck", "--strict"]);
    assert_eq!(
        get(&Vault::open(&f.path, catalog(), Options::plain()).unwrap()),
        "third"
    );
}

#[test]
fn repair_an_automatic_change() {
    let f = pair();
    let a = &f.a;
    edit(a, vec![Edit::delete("books", "1")]);
    edit(&f.b, vec![note("n")]);
    f.b.save().unwrap();
    f.b.push(&f.remote).unwrap();
    let inc = a.fetch(&f.remote, &[]).unwrap().unwrap();
    assert!(inc.conflicts().is_empty());
    assert_eq!(
        a.merge(&inc, vec![]),
        Err(VaultError::Schema(Error::Reference))
    );
    assert_eq!(
        a.merge(&inc, vec![Edit::update("notes", "n", json!({}))]),
        Err(VaultError::Unresolved)
    );
    assert_eq!(
        a.merge(&inc, vec![note("n"), note("n")]),
        Err(VaultError::Schema(Error::Duplicate))
    );
    a.merge(&inc, vec![Edit::delete("notes", "n")]).unwrap();
    a.save().unwrap();
    let v = Vault::open(&f.path, catalog(), Options::plain()).unwrap();
    assert!(
        v.db()
            .view()
            .collection("notes")
            .unwrap()
            .get("n")
            .unwrap()
            .is_none()
    );
    assert!(
        v.db()
            .view()
            .collection("books")
            .unwrap()
            .get("1")
            .unwrap()
            .is_none()
    );
}

#[test]
fn fetch_only_missing_objects_or_accept_a_full_pack() {
    let f = pair();
    for i in 0..10 {
        let data: String = (0..2000)
            .map(|j| format!("{:016x}", (i * 2000 + j) as u64 * 700123))
            .collect();
        put(&f.a, &data);
        f.a.save().unwrap();
    }
    f.a.push(&f.remote).unwrap();
    let copy = Vault::download(
        &f.remote,
        &f.dir.path().join("c"),
        catalog(),
        Options::plain(),
    )
    .unwrap();
    put(&f.a, "new");
    let tip = f.a.save().unwrap();
    f.a.push(&f.remote).unwrap();
    let inc = copy.fetch(&f.remote, &[]).unwrap().unwrap();
    let partial = f.host.received();
    f.host.ignore_have();
    let full = copy.fetch(&f.remote, &[]).unwrap().unwrap();
    assert_eq!(inc.changes(), full.changes());
    let all = f.host.received();
    eprintln!("incremental {partial}, full {all}");
    assert!(partial > 0 && partial * 5 < all);
    copy.merge(&full, vec![]).unwrap();
    assert_eq!(copy.save(), Ok(tip));
}

#[test]
fn interrupted_merge() {
    use std::{io::Write, process::Stdio};
    for save in [false, true] {
        let f = pair();
        edit(&f.a, vec![note("local")]);
        let mine = f.a.save().unwrap();
        put(&f.b, "host");
        let tip = f.b.save().unwrap();
        f.b.push(&f.remote).unwrap();
        let token = getrandom::u64().unwrap().to_string();
        std::fs::write(f.dir.path().join("launch"), &token).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "remote::merge::worker", "--ignored"])
            .current_dir(f.dir.path())
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(
            child.stdin.take().unwrap(),
            "{token} {} {save}",
            f.host.port()
        )
        .unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(42));
        let disk = Vault::open(&f.path, catalog(), Options::plain()).unwrap();
        assert!(
            disk.db()
                .view()
                .collection("notes")
                .unwrap()
                .get("local")
                .unwrap()
                .is_some()
        );
        if save {
            assert_eq!(get(&disk), "host");
            assert_eq!(
                git(&f.path, &["rev-parse", "main^"]),
                format!("{tip}\n").as_bytes()
            );
        } else {
            assert_eq!(disk.head(), mine);
            assert_eq!(get(&disk), "base");
        }
    }
}

#[test]
#[ignore = "launched by interrupted_merge"]
fn worker() {
    assert!(
        std::env::args()
            .skip(1)
            .eq(["--exact", "remote::merge::worker", "--ignored"])
    );
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).unwrap();
    let fields: Vec<_> = line.split_whitespace().collect();
    assert_eq!(fields[0], std::fs::read_to_string("launch").unwrap());
    let port = fields[1].parse::<u16>().unwrap();
    let remote = Remote::new(&format!("http://127.0.0.1:{port}/v.git"), "fixture").unwrap();
    let v = Vault::open(Path::new("a"), catalog(), Options::plain()).unwrap();
    let inc = v.fetch(&remote, &[]).unwrap().unwrap();
    v.merge(&inc, vec![]).unwrap();
    assert_eq!(get(&v), "host");
    if fields[2].parse::<bool>().unwrap() {
        v.save().unwrap();
    }
    std::process::exit(42);
}

fn password(p: &str) -> Options {
    Options::password(p.into())
}
fn encrypted() -> Pair {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a");
    let host = Host::new("sha1");
    let remote = host.remote();
    let a = Vault::create(&path, catalog(), password("old"), ObjectFormat::Sha1).unwrap();
    put(&a, "base");
    a.save().unwrap();
    a.push(&remote).unwrap();
    let b = Vault::download(&remote, &dir.path().join("b"), catalog(), password("old")).unwrap();
    Pair {
        dir,
        path,
        a,
        b,
        remote,
        host,
    }
}
#[test]
fn password_choices() {
    for local in [false, true] {
        for published in [false, true] {
            let Pair {
                a, b, remote, path, ..
            } = &encrypted();
            edit(a, vec![note("saved")]);
            if local {
                a.change_password("local".into()).unwrap();
            } else {
                a.save().unwrap();
            }
            edit(a, vec![note("live")]);
            put(b, "published");
            if published {
                b.change_password("host".into()).unwrap();
            } else {
                b.save().unwrap();
            }
            b.push(remote).unwrap();
            let revision = a.db().view().revision();
            if published || local {
                for list in [&[][..], &["wrong"]] {
                    assert!(matches!(a.fetch(remote, list), Err(VaultError::Password)));
                }
            }
            if local && published {
                assert!(matches!(
                    a.fetch(remote, &["host"]),
                    Err(VaultError::Password)
                ));
            }
            let inc = a.fetch(remote, &["host", "old"]).unwrap().unwrap();
            assert_eq!(a.db().view().revision(), revision);
            assert_eq!(get(a), "base");
            assert_eq!(
                (inc.changes_password(), inc.retired_password()),
                (published, local)
            );
            a.merge(&inc, vec![]).unwrap();
            let expected = if published {
                "host"
            } else if local {
                "local"
            } else {
                "old"
            };
            assert!(a.has_password(expected));
            put(b, "next");
            b.save().unwrap();
            b.push(remote).unwrap();
            let second = a.fetch(remote, &[]).unwrap().unwrap();
            assert_eq!(
                (second.changes_password(), second.retired_password()),
                (published, local && !published)
            );
            a.merge(&second, vec![]).unwrap();
            a.save().unwrap();
            for p in ["old", "local", "host"] {
                assert_eq!(a.has_password(p), p == expected);
                let opened = Vault::open(path, catalog(), password(p));
                if p != expected {
                    assert!(matches!(opened, Err(VaultError::Password)));
                    continue;
                }
                let v = opened.unwrap();
                assert_eq!(get(&v), "next");
                for id in ["saved", "live"] {
                    assert!(
                        v.db()
                            .view()
                            .collection("notes")
                            .unwrap()
                            .get(id)
                            .unwrap()
                            .is_some()
                    );
                }
            }
        }
    }
}

#[test]
fn password_only_merge() {
    let Pair {
        a, b, remote, path, ..
    } = &encrypted();
    b.change_password("intermediate".into()).unwrap();
    let tip = b.change_password("host".into()).unwrap();
    b.push(remote).unwrap();
    let inc = a.fetch(remote, &["host"]).unwrap().unwrap();
    assert!(inc.changes().is_empty() && inc.changes_password());
    assert!(a.has_password("old"));
    a.merge(&inc, vec![]).unwrap();
    assert!(a.has_password("host"));
    assert!(!a.has_password("old"));
    for p in ["old", "host"] {
        assert_eq!(a.change_password(p.into()), Err(VaultError::Password));
    }
    a.discard().unwrap();
    assert!(a.has_password("old"));
    assert!(!a.has_password("host"));
    put(a, "edited");
    a.save().unwrap();
    assert_eq!(
        get(&Vault::open(path, catalog(), password("old")).unwrap()),
        "edited"
    );
    let stale = a.fetch(remote, &["host"]).unwrap().unwrap();
    a.change_password("host".into()).unwrap();
    assert_eq!(a.merge(&stale, vec![]), Err(VaultError::Stale));
    let inc = a.fetch(remote, &["host", "old"]).unwrap().unwrap();
    assert!(inc.changes_password() && inc.retired_password());
    a.merge(&inc, vec![]).unwrap();
    a.change_password("final".into()).unwrap();
    assert_eq!(
        git(path, &["rev-parse", "main^"]),
        format!("{tip}\n").as_bytes()
    );
    for p in ["host", "old"] {
        assert!(matches!(
            Vault::open(path, catalog(), password(p)),
            Err(VaultError::Password)
        ));
    }
    assert_eq!(
        get(&Vault::open(path, catalog(), password("final")).unwrap()),
        "edited"
    );
}

#[test]
fn check_history_and_identity_before_passwords() {
    let f = encrypted();
    let other = f.dir.path().join("other");
    let different =
        Vault::create(&other, catalog(), password("unknown"), ObjectFormat::Sha1).unwrap();
    let unrelated = Host::new("sha1");
    different.push(&unrelated.remote()).unwrap();
    assert!(matches!(
        f.a.fetch(&unrelated.remote(), &["candidate"]),
        Err(VaultError::Unrelated)
    ));
    let plain = f.dir.path().join("plain");
    Vault::create(&plain, catalog(), Options::plain(), ObjectFormat::Sha1).unwrap();
    f.host.graft(&other);
    assert!(matches!(
        f.a.fetch(&f.remote, &[]),
        Err(VaultError::Damaged)
    ));
    f.host.graft(&plain);
    assert!(matches!(
        f.a.fetch(&f.remote, &[]),
        Err(VaultError::AccessMismatch)
    ));
    assert_eq!(get(&f.a), "base");
}

#[test]
fn local_rotation_preserves_review_and_rewrites_remote_rows() {
    let Pair {
        a, b, remote, path, ..
    } = &encrypted();
    a.change_password("new".into()).unwrap();
    put(b, "old key");
    let tip = b.save().unwrap();
    b.push(remote).unwrap();
    let inc = a.fetch(remote, &["old"]).unwrap().unwrap();
    assert!(inc.retired_password() && !inc.changes_password());
    assert_eq!(
        inc.changes(),
        vec![Edit::put("books", json!({"id":"1","v":"old key"}))]
    );
    assert_eq!(get(a), "base");
    a.merge(&inc, vec![]).unwrap();
    assert_ne!(a.save().unwrap(), tip);
    assert_ne!(
        git(path, &["show", "main:books/6b.jsonl"]),
        git(path, &["show", "main^:books/6b.jsonl"])
    );
    assert_eq!(
        get(&Vault::open(path, catalog(), password("new")).unwrap()),
        "old key"
    );
    assert!(matches!(
        Vault::open(path, catalog(), password("old")),
        Err(VaultError::Password)
    ));
}

#[test]
fn password_only_fast_forward() {
    let Pair {
        a,
        b,
        remote,
        path,
        dir,
        ..
    } = &encrypted();
    b.change_password("temporary".into()).unwrap();
    let tip = b.change_password("old".into()).unwrap();
    let manifest = git(&dir.path().join("b"), &["show", "main:manifest.json"]);
    b.push(remote).unwrap();
    let inc = a.fetch(remote, &["old"]).unwrap().unwrap();
    assert!(inc.changes_password() && !inc.retired_password());
    a.merge(&inc, vec![]).unwrap();
    assert!(!a.has_changes());
    assert_eq!(a.save(), Ok(tip));
    assert_eq!(git(path, &["show", "main:manifest.json"]), manifest);
    assert_eq!(
        Vault::open(path, catalog(), password("old"))
            .unwrap()
            .head(),
        tip
    );
}

#[test]
fn retry_pending_after_ref_error() {
    let f = pair();
    let Pair {
        a,
        b,
        remote,
        path,
        host,
        ..
    } = &f;
    let prior = Host::new("sha1");
    a.push(&prior.remote()).unwrap();
    put(b, "tip");
    let tip = b.save().unwrap();
    b.push(remote).unwrap();
    let before = a.head();
    let mut pack = b"PACK\0\0\0\x02".to_vec();
    pack.extend(2_000_001u32.to_be_bytes());
    host.replace_pack(pack);
    assert!(matches!(a.fetch(remote, &[]), Err(VaultError::Limits)));
    assert_eq!(a.head(), before);
    assert_eq!(get(a), "base");
    let inc = a.fetch(remote, &[]).unwrap().unwrap();
    a.merge(&inc, vec![]).unwrap();
    assert!(a.fetch(&prior.remote(), &[]).unwrap().is_none());
    let other = Vault::download(
        &prior.remote(),
        &f.dir.path().join("fork"),
        catalog(),
        Options::plain(),
    )
    .unwrap();
    put(&other, "fork");
    other.save().unwrap();
    other.push(&prior.remote()).unwrap();
    assert!(matches!(
        a.fetch(&prior.remote(), &[]),
        Err(VaultError::Unrelated)
    ));
    let lock = path.join("refs/heads/main.lock");
    std::fs::create_dir(&lock).unwrap();
    assert!(matches!(a.save(), Err(VaultError::Io(_))));
    assert_eq!(a.head(), before);
    assert_eq!(get(a), "tip");
    std::fs::remove_dir(lock).unwrap();
    assert_eq!(a.save(), Ok(tip));
}

#[test]
fn upgrade_both_sides_before_comparing() {
    let Pair {
        a, b, path, remote, ..
    } = &pair();
    let schema = DbSchema::from(&catalog())
        .version(2)
        .rename_field("books", "v", "title")
        .build()
        .unwrap();
    let local = Vault::open(path, schema.clone(), Options::plain()).unwrap();
    let book = |id: &str, title: &str| json!({"id":id,"title":title});
    edit(&local, vec![Edit::put("books", book("1", "mine"))]);
    edit(
        b,
        vec![
            Edit::delete("books", "1"),
            Edit::put("books", json!({"id":"2","v":"host"})),
        ],
    );
    let tip = b.save().unwrap();
    b.push(remote).unwrap();
    let inc = local.fetch(remote, &[]).unwrap().unwrap();
    assert_eq!(inc.changes(), vec![Edit::put("books", book("2", "host"))]);
    assert_eq!(
        inc.conflicts(),
        vec![RowConflict {
            collection: "books".into(),
            id: "1".into(),
            base: Some(book("1", "base")),
            local: Some(book("1", "mine")),
            remote: None
        }]
    );
    local.merge(&inc, vec![Edit::delete("books", "1")]).unwrap();
    let saved = local.save().unwrap();
    assert_ne!(saved, tip);
    assert_eq!(
        git(path, &["rev-parse", "main^"]),
        format!("{tip}\n").as_bytes()
    );
    let reopened = Vault::open(path, schema, Options::plain()).unwrap();
    let books = reopened.db().view().collection("books").unwrap();
    assert_eq!(books.get("1").unwrap(), None);
    assert_eq!(books.get("2").unwrap(), Some(book("2", "host")));
    assert_eq!(reopened.save(), Ok(saved));
    assert_ne!(a.head(), saved);
}

#[test]
fn repair_incomplete_pack_install() {
    use std::fs;
    for damage in ["pack", "idx", "interrupt", "discard"] {
        let f = pair();
        put(&f.b, "next");
        let tip = f.b.save().unwrap();
        f.b.push(&f.remote).unwrap();
        let inc = f.a.fetch(&f.remote, &[]).unwrap().unwrap();
        f.a.merge(&inc, vec![]).unwrap();
        let stage = fs::read_dir(f.dir.path())
            .unwrap()
            .flatten()
            .find(|e| e.file_name().to_string_lossy().starts_with(".vault-"))
            .unwrap()
            .path();
        let source = fs::read_dir(stage.join("repo/objects/pack"))
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|ext| ext == "pack"))
            .unwrap();
        let expected = ["pack", "idx"].map(|ext| fs::read(source.with_extension(ext)).unwrap());
        let dir = f.path.join("objects/pack");
        fs::create_dir_all(&dir).unwrap();
        let pack = dir.join(source.file_name().unwrap());
        let idx = pack.with_extension("idx");
        if matches!(damage, "interrupt" | "discard") {
            let prior = f.a.head();
            fs::create_dir(&idx).unwrap();
            assert!(f.a.save().is_err());
            assert_eq!(f.a.head(), prior);
            assert_eq!(fs::read(&pack).unwrap(), fs::read(&source).unwrap());
            fs::remove_dir(&idx).unwrap();
            if damage == "discard" {
                f.a.discard().unwrap();
                assert_eq!(get(&f.a), "base");
                assert_eq!(f.a.save(), Ok(prior));
                assert_eq!(
                    get(&Vault::open(&f.path, catalog(), Options::plain()).unwrap()),
                    "base"
                );
                continue;
            }
        } else {
            let original = fs::read(source.with_extension(damage)).unwrap();
            fs::write(pack.with_extension(damage), &original[..8]).unwrap();
        }
        assert_eq!(f.a.save(), Ok(tip));
        assert_eq!(
            ["pack", "idx"].map(|ext| fs::read(pack.with_extension(ext)).unwrap()),
            expected
        );
        assert_eq!(
            get(&Vault::open(&f.path, catalog(), Options::plain()).unwrap()),
            "next"
        );
    }
}

#[test]
fn push_requires_ancestry_only_when_tip_is_present() {
    let f = pair();
    put(&f.b, "foreign");
    let remote = f.b.save().unwrap();
    f.b.push(&f.remote).unwrap();
    let original = f.a.head();
    put(&f.a, "mine");
    f.a.save().unwrap();
    let loose = |id: &str| f.path.join("objects").join(&id[..2]).join(&id[2..]);
    let ancestor = loose(&original.to_string());
    let held = f.dir.path().join("held");
    std::fs::rename(&ancestor, &held).unwrap();
    // The missing host tip alone proves conflict, without reading our damaged history.
    assert_eq!(f.a.push(&f.remote), Err(VaultError::Conflict));
    // Seed just the foreign commit, leaving it outside main.
    let name = remote.to_string();
    let file = loose(&name);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::copy(
        f.dir
            .path()
            .join("b/objects")
            .join(&name[..2])
            .join(&name[2..]),
        file,
    )
    .unwrap();
    assert_eq!(f.a.push(&f.remote), Err(VaultError::Damaged));
    std::fs::rename(held, ancestor).unwrap();
    assert_eq!(f.a.push(&f.remote), Err(VaultError::Conflict));
    assert_eq!(f.host.head(), name);
}

#[test]
fn fork_beyond_last_offer() {
    use std::{io::Write, process::Stdio};
    let f = pair();
    let mut cmd = Command::new("git")
        .current_dir(&f.path)
        .args(["fast-import", "--quiet"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = cmd.stdin.take().unwrap();
    for i in 0..4100 {
        writeln!(input,"commit refs/heads/main\ncommitter Fixture <test@example.invalid> {} +0000\ndata 4\nSave",1700000000+i).unwrap();
        if i == 0 {
            writeln!(input, "from {}", f.a.head()).unwrap();
        }
        writeln!(input).unwrap();
    }
    drop(input);
    assert!(cmd.wait().unwrap().success());
    let v = Vault::open(&f.path, catalog(), Options::plain()).unwrap();
    assert_eq!(get(&v), "base");
    put(&f.b, "new");
    let tip = f.b.save().unwrap();
    f.b.push(&f.remote).unwrap();
    let inc = v.fetch(&f.remote, &[]).unwrap().unwrap();
    v.merge(&inc, vec![]).unwrap();
    assert_eq!(v.save(), Ok(tip));
    assert_eq!(get(&v), "new");
}

#[test]
fn compact_download_and_abandoned_history() {
    let f = pair();
    drop(f.b);
    let b_path = f.dir.path().join("b");
    let repack = |path: &Path| {
        let ids = compact::objects(path);
        Vault::compact(path).unwrap();
        compact::check(path, &ids);
        Vault::open(path, catalog(), Options::plain()).unwrap()
    };
    let b = repack(&b_path);
    edit(&f.a, vec![note("mine")]);
    let abandoned = f.a.save().unwrap();
    put(&b, "winner");
    b.save().unwrap();
    b.push(&f.remote).unwrap();
    let inc = f.a.fetch(&f.remote, &[]).unwrap().unwrap();
    f.a.merge(&inc, vec![]).unwrap();
    drop(inc);
    let merged = f.a.save().unwrap();
    drop(f.a);
    let a = repack(&f.path);
    git(&f.path, &["cat-file", "commit", &abandoned.to_string()]);
    assert_eq!(a.push(&f.remote), Ok(merged));
    let inc = b.fetch(&f.remote, &[]).unwrap().unwrap();
    b.merge(&inc, vec![]).unwrap();
    assert_eq!(b.save(), Ok(merged));
}

#[test]
fn comparison_base_checks_types_but_not_links() {
    let Pair {
        a, b, path, remote, ..
    } = &pair();
    let upgraded = |bad_type: bool| {
        DbSchema::from(&catalog())
            .version(2)
            .change_model("books", |m| {
                m.change_type("v", Type::array(Type::reference("books")))
            })
            .change_rows("books", move |row| {
                if !bad_type || row["v"] != "base" {
                    row["v"] = json!([row["v"]]);
                }
                Ok(())
            })
            .build()
            .unwrap()
    };
    assert!(matches!(
        Vault::open(path, upgraded(false), Options::plain()),
        Err(VaultError::Schema(Error::Reference))
    ));
    put(a, "1");
    a.save().unwrap();
    put(b, "missing");
    b.save().unwrap();
    b.push(remote).unwrap();
    assert!(matches!(
        Vault::download(
            remote,
            &path.with_file_name("bad"),
            upgraded(false),
            Options::plain()
        ),
        Err(VaultError::Schema(Error::Reference))
    ));
    let local = Vault::open(path, upgraded(false), Options::plain()).unwrap();
    assert!(matches!(
        local.fetch(remote, &[]),
        Err(VaultError::Schema(Error::Reference))
    ));
    put(b, "1");
    edit(b, vec![note("extra")]);
    b.save().unwrap();
    b.push(remote).unwrap();
    let open = |bad| Vault::open(path, upgraded(bad), Options::plain()).unwrap();
    assert!(matches!(
        open(true).fetch(remote, &[]),
        Err(VaultError::Schema(Error::Document))
    ));
    let local = open(false);
    let incoming = local.fetch(remote, &[]).unwrap().unwrap();
    local.merge(&incoming, vec![]).unwrap();
    assert!(
        local
            .db()
            .view()
            .collection("notes")
            .unwrap()
            .get("extra")
            .unwrap()
            .is_some()
    );
}

fn unique_catalog() -> DbSchema {
    DbSchema::from(&catalog())
        .version(2)
        .change_model("books", |m| m.unique("v"))
        .build()
        .unwrap()
}
fn book_edit(id: &str, value: &str) -> Edit {
    Edit::put("books", json!({"id":id,"v":value}))
}

#[test]
fn unique_merge_choices_and_repair() {
    let f = pair();
    let local = Vault::open(&f.path, unique_catalog(), Options::plain()).unwrap();
    edit(
        &local,
        vec![book_edit("1", "local"), book_edit("2", "same")],
    );
    edit(
        &f.b,
        vec![
            book_edit("1", "host"),
            book_edit("3", "same"),
            book_edit("4", "automatic"),
        ],
    );
    f.b.save().unwrap();
    f.b.push(&f.remote).unwrap();
    let view = local.db().view();
    let inc = local.fetch(&f.remote, &[]).unwrap().unwrap();
    let choices = || vec![book_edit("1", "chosen"), book_edit("4", "override")];
    assert_eq!(inc.edits(vec![]).err(), Some(VaultError::Unresolved));
    assert_eq!(
        inc.edits(vec![
            book_edit("1", "chosen"),
            Edit::update("books", "4", json!({}))
        ])
        .err(),
        Some(VaultError::Unresolved)
    );
    let mut both = choices();
    both.push(Edit::put("notes", json!({"key":"n","book":"missing"})));
    assert_eq!(
        local.merge(&inc, both),
        Err(VaultError::Schema(Error::Reference))
    );
    assert_eq!(
        local.merge(&inc, choices()),
        Err(VaultError::Schema(Error::Unique))
    );
    assert_eq!(local.db().view().revision(), view.revision());
    assert_eq!(
        view.broken(inc.edits(choices()).unwrap()).unwrap(),
        vec![lsondb::Broken::Unique {
            collection: "books".into(),
            field: "v".into(),
            ids: vec!["2".into(), "3".into()]
        }]
    );
    let mut fixed = choices();
    fixed.push(Edit::update("books", "2", json!({"v":"fixed"})));
    let preview = view.with(inc.edits(fixed.clone()).unwrap()).unwrap();
    local.merge(&inc, fixed).unwrap();
    local.save().unwrap();
    let reopened = Vault::open(&f.path, unique_catalog(), Options::plain()).unwrap();
    for (id, value) in [
        ("1", "chosen"),
        ("2", "fixed"),
        ("3", "same"),
        ("4", "override"),
    ] {
        for v in [
            preview.collection("books").unwrap(),
            reopened.db().view().collection("books").unwrap(),
        ] {
            assert!(v.get(id).unwrap().unwrap()["v"] == value);
        }
    }
}

#[test]
fn unique_host_repair_and_duplicate_base() {
    let f = pair();
    edit(&f.b, vec![book_edit("2", "base")]);
    f.b.save().unwrap();
    f.b.push(&f.remote).unwrap();
    let open = Vault::open(&f.path, unique_catalog(), Options::plain()).unwrap();
    assert!(matches!(
        open.fetch(&f.remote, &[]),
        Err(VaultError::Schema(Error::Unique))
    ));
    let path = f.dir.path().join("repair");
    assert!(matches!(
        Vault::download(&f.remote, &path, unique_catalog(), Options::plain()),
        Err(VaultError::Schema(Error::Unique))
    ));
    let repair = Vault::download(&f.remote, &path, catalog(), Options::plain()).unwrap();
    edit(&repair, vec![book_edit("2", "repaired")]);
    repair.save().unwrap();
    repair.push(&f.remote).unwrap();
    let inc = open.fetch(&f.remote, &[]).unwrap().unwrap();
    open.merge(&inc, vec![]).unwrap();
    open.save().unwrap();
    // The other device branched from the version with duplicates.
    edit(&f.b, vec![book_edit("2", "local repair")]);
    f.b.save().unwrap();
    let other = Vault::open(&f.dir.path().join("b"), unique_catalog(), Options::plain()).unwrap();
    let inc = other.fetch(&f.remote, &[]).unwrap().unwrap();
    assert_eq!(inc.conflicts().len(), 1);
    other.merge(&inc, vec![book_edit("2", "chosen")]).unwrap();
    other.save().unwrap();
}

#[test]
fn host_deletion_breaks_local_link() {
    let f = pair();
    edit(&f.a, vec![note("local")]);
    edit(&f.b, vec![Edit::delete("books", "1")]);
    f.b.save().unwrap();
    f.b.push(&f.remote).unwrap();
    let inc = f.a.fetch(&f.remote, &[]).unwrap().unwrap();
    assert!(inc.conflicts().is_empty());
    assert_eq!(
        f.a.merge(&inc, vec![]),
        Err(VaultError::Schema(Error::Reference))
    );
    assert_eq!(
        f.a.db().view().broken(inc.edits(vec![]).unwrap()).unwrap(),
        vec![lsondb::Broken::Reference {
            collection: "notes".into(),
            id: "local".into(),
            target: "books".into(),
            missing: "1".into()
        }]
    );
    f.a.merge(&inc, vec![Edit::delete("notes", "local")])
        .unwrap();
    f.a.save().unwrap();
}

#[test]
fn incoming_view_restores_unchanged_target_of_new_reference() {
    let f = pair();
    edit(&f.a, vec![Edit::delete("books", "1")]);
    f.a.save().unwrap();
    edit(&f.b, vec![note("incoming")]);
    f.b.save().unwrap();
    f.b.push(&f.remote).unwrap();

    let inc = f.a.fetch(&f.remote, &[]).unwrap().unwrap();
    assert!(inc.conflicts().is_empty());
    assert_eq!(inc.changes(), vec![note("incoming")]);
    assert_eq!(
        f.a.merge(&inc, vec![]),
        Err(VaultError::Schema(Error::Reference))
    );
    let host: &lsondb::View = inc.view();
    assert!(matches!(
        f.a.db()
            .apply(host.revision(), vec![book_edit("1", "unexpected")]),
        Err(Error::Stale)
    ));
    let book = host.collection("books").unwrap().get("1").unwrap().unwrap();
    assert_eq!(book, json!({"id":"1","v":"base"}));
    assert_eq!(
        f.a.db()
            .view()
            .collection("books")
            .unwrap()
            .get("1")
            .unwrap(),
        None
    );

    f.a.merge(&inc, vec![Edit::put("books", book)]).unwrap();
    f.a.save().unwrap();
    let reopened = Vault::open(&f.path, catalog(), Options::plain()).unwrap();
    let view = reopened.db().view();
    assert_eq!(
        view.collection("books").unwrap().get("1").unwrap(),
        Some(json!({"id":"1","v":"base"}))
    );
    assert_eq!(
        view.collection("notes").unwrap().get("incoming").unwrap(),
        Some(json!({"key":"incoming","book":"1"}))
    );
}
