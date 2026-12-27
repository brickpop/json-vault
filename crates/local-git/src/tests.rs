use super::*;
use json_vault_git_engine::{BytePlan, GitError, MemoryFiles, Parent, graph, hooks};
use std::{fs, os::unix::fs::DirBuilderExt, path::PathBuf};
const NAME: &str = "sample.git";
const V: [u8; 16] = [0x11; 16];

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "locked-{}",
            json_vault_git_engine::random().unwrap()
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
    fn open(&self) -> LocalGit {
        LocalGit::qualify(&self.0, NAME, Profile::Plain1).unwrap()
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
fn advance(
    profile: Profile,
    parent: &Parent,
    previous: Option<json_vault_git_engine::ObjectId>,
    n: u8,
) -> json_vault_git_engine::ObjectId {
    let plan = BytePlan::new(
        NAME,
        match profile {
            Profile::Plain1 => graph::Profile::Plain,
            Profile::Encrypted2 => graph::Profile::Encrypted,
        },
        "11".repeat(16),
        previous,
        MemoryFiles {
            manifest: vec![0xff, n],
            blobs: vec![vec![n], vec![]],
        },
    )
    .unwrap();
    let id = plan.evidence().commit;
    assert!(plan.publish(parent, |_| Ok::<_, GitError>(())).is_ok());
    id
}
fn object(d: &Scratch, id: json_vault_git_engine::ObjectId) -> PathBuf {
    let name = id.to_string();
    d.0.join(NAME)
        .join("objects")
        .join(&name[..2])
        .join(&name[2..])
}
#[test]
fn poll() {
    let d = Scratch::new();
    let parent = Parent::qualify(&d.0).unwrap();
    let source = d.open();
    let genesis = advance(Profile::Plain1, &parent, None, 0);
    let mut id = genesis;
    for n in 1..=64 {
        id = advance(Profile::Plain1, &parent, Some(id), n);
        if n != 1 && n != 64 {
            continue;
        }
        if n == 64 {
            fs::remove_file(object(&d, genesis)).unwrap();
        }
        let members = parent.load(NAME).unwrap().1.members;
        assert_eq!(members.len(), 5);
        let _scope = hooks::scope();
        let observed = source.observe(V).unwrap();
        assert_eq!(hooks::requests(), [id]);
        assert!(observed.revision_id() == id.as_bytes());
        let snapshot = observed.fetch().unwrap();
        assert_eq!(hooks::requests(), members);
        assert!(snapshot.revision_id() == id.as_bytes());
        assert!(snapshot.manifest() == [0xff, n]);
        assert!(snapshot.collections().eq([&[n][..], &[]]));
        assert_eq!(hooks::writes(), 0);
        assert!(hooks::syncs().is_empty());
    }
}

#[test]
fn missing_commit_and_tree() {
    let d = Scratch::new();
    let p = Parent::qualify(&d.0).unwrap();
    let id = advance(Profile::Plain1, &p, None, 0);
    let tree = p.load(NAME).unwrap().1.meta.tree;
    let source = d.open();
    let selected = source.observe(V).unwrap();
    fs::remove_file(object(&d, tree)).unwrap();
    assert_eq!(selected.fetch().unwrap_err(), ReadError::Damaged);
    source.observe(V).unwrap();
    fs::remove_file(object(&d, id)).unwrap();
    assert!(matches!(source.observe(V), Err(ReadError::Damaged)));
}

#[test]
fn ref_change_before_and_after_second_pin() {
    for profile in [Profile::Plain1, Profile::Encrypted2] {
        let d = Scratch::new();
        let p = Parent::qualify(&d.0).unwrap();
        let a = advance(profile, &p, None, 0);
        let source = LocalGit::qualify(&d.0, NAME, profile).unwrap();
        let old = source.observe(V).unwrap();
        let b = advance(profile, &p, Some(a), 1);
        let _scope = hooks::scope();
        assert_eq!(old.fetch().unwrap_err(), ReadError::Conflict);
        assert!(hooks::requests().is_empty());
        let selected = source.observe(V).unwrap();
        hooks::on_pin(move || {
            advance(profile, &p, Some(b), 2);
        });
        let snapshot = selected.fetch().unwrap();
        assert!(snapshot.revision_id() == b.as_bytes() && snapshot.manifest() == [0xff, 1]);
        assert!(source.observe(V).unwrap().revision_id() != b.as_bytes());
    }
}

#[test]
fn identical_replacement_before_and_after_second_pin() {
    for profile in [Profile::Plain1, Profile::Encrypted2] {
        for after in [false, true] {
            let d = Scratch::new();
            let parent = Parent::qualify(&d.0).unwrap();
            let a = advance(profile, &parent, None, 0);
            let path = d.0.join(NAME);
            let original = d.0.join("original");
            fs::rename(&path, &original).unwrap();
            // Build a distinct installation with the same exact graph and ref.
            fn copy(from: &Path, to: &Path) {
                fs::DirBuilder::new().mode(0o700).create(to).unwrap();
                for entry in fs::read_dir(from).unwrap() {
                    let entry = entry.unwrap();
                    let dest = to.join(entry.file_name());
                    if entry.file_type().unwrap().is_dir() {
                        copy(&entry.path(), &dest)
                    } else {
                        fs::copy(entry.path(), dest).unwrap();
                    }
                }
            }
            copy(&original, &path);
            let source = LocalGit::qualify(&d.0, NAME, profile).unwrap();
            let selected = source.observe(V).unwrap();
            let parked = d.0.join("parked");
            let swap = move || {
                fs::rename(&path, parked).unwrap();
                fs::rename(original, path).unwrap();
            };
            let _scope = hooks::scope();
            if after {
                hooks::on_pin(swap)
            } else {
                swap()
            }
            assert_eq!(selected.fetch().unwrap_err(), ReadError::Damaged);
            assert!(hooks::requests().is_empty());
            assert!(source.observe(V).unwrap().revision_id() == a.as_bytes());
        }
    }
}

#[test]
fn no_writer_operations() {
    for profile in [Profile::Plain1, Profile::Encrypted2] {
        let d = Scratch::new();
        let _scope = hooks::scope();
        let parent = Parent::qualify(&d.0).unwrap();
        assert_eq!(hooks::mutations(), 0);
        let id = advance(profile, &parent, None, 1);
        assert!(hooks::mutations() > 0);
        let _read = hooks::scope();
        assert!(!d.0.join(".vault-lock").try_exists().unwrap());
        let source = LocalGit::qualify(&d.0, NAME, profile).unwrap();
        let snapshot = source.observe(V).unwrap().fetch().unwrap();
        assert_eq!(snapshot.revision_id(), id.as_bytes());
        assert_eq!(hooks::mutations(), 0);
        assert!(!d.0.join(".vault-lock").try_exists().unwrap());
    }
}
