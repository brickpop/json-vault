use super::*;

#[test]
fn unauthenticated_metadata_never_reaches_parts() {
    use crate::{ObjectFormat, Options, Vault, git};
    let files = fixture("notes-encrypted");
    let original: Value = serde_json::from_slice(&files[HEADER]).unwrap();
    let check = |m: Value, expected: VaultError| {
        let dir = tempfile::tempdir().unwrap();
        let repo = git::init(dir.path(), ObjectFormat::Sha256, MANIFEST).unwrap();
        let mut image = Files::from([(HEADER.into(), Content::Bytes(line(m)))]);
        for (name, bytes) in &files {
            if name != HEADER {
                image.insert(name.clone(), Content::Bytes(bytes.clone()));
            }
        }
        let options = Options::password(password().to_string());
        git::publish(&repo, None, &image, &options.author, &git::Flushed::new()).unwrap();
        drop(repo);
        git::READS.take();
        assert_eq!(
            Vault::open(dir.path(), notes(), options).err(),
            Some(expected)
        );
        assert_eq!(git::READS.take().len(), 3);
    };
    for (field, value, error) in [
        ("/format", json!(2), Unsupported),
        ("/encryption/suite", json!(-1), Unsupported),
        ("/encryption/parent", json!("01".repeat(32)), Damaged),
        ("/schema", json!(2), Damaged),
        ("/fingerprint", json!("00".repeat(32)), Damaged),
        ("/collections/notes", json!("00".repeat(32)), Damaged),
        ("/encryption/tag", json!("A".repeat(54)), Damaged),
        ("/encryption/salt", json!("00".repeat(16)), Password),
        ("/encryption/vault", json!("00".repeat(16)), Password),
        ("/encryption/sealed_key", json!("A".repeat(96)), Password),
        ("/encryption/salt", json!("ab"), Damaged),
        ("/encryption/sealed_key", json!(true), Damaged),
        ("/encryption/tag", json!("AA"), Damaged),
    ] {
        let mut m = original.clone();
        *m.pointer_mut(field).unwrap() = value;
        check(m, error);
    }
    for field in ["suite", "sealed_key", "parent", "salt", "vault", "tag"] {
        let mut m = original.clone();
        m["encryption"].as_object_mut().unwrap().remove(field);
        check(m, Damaged);
    }
    let mut m = original.clone();
    m["encryption"]["unknown"] = json!(0);
    check(m, Damaged);
    let mut m = original;
    m.as_object_mut().unwrap().remove("encryption");
    check(m, AccessMismatch);
    assert_eq!(
        Layout::new(&files[HEADER], None, None).err(),
        Some(AccessMismatch)
    );
}

fn git(dir: &Path, args: &[&str]) -> Vec<u8> {
    let output = std::process::Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn text_repository(root: &Path) -> crate::Vault {
    use crate::{Edit, Options, Vault};
    let work = root.join("work");
    fs::create_dir(&work).unwrap();
    git(&work, &["init", "-b", "main"]);
    let original = fixture("text-plain");
    for (name, bytes) in &original {
        let p = work.join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, bytes).unwrap();
    }
    git(&work, &["-c", "core.autocrlf=false", "add", "."]);
    git(
        &work,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "Test",
        ],
    );
    git(root, &["clone", "--bare", "work", "copy"]);
    let copy = root.join("copy");
    let v = Vault::open(&copy, text(), Options::plain()).unwrap();
    let id = "a21";
    let mut row = v.db().collection("a-b").unwrap().get(id).unwrap().unwrap();
    row["n"] = json!(1);
    v.db()
        .apply(v.db().view().revision(), vec![Edit::put("a-b", row)])
        .unwrap();
    v.save().unwrap();
    drop(v);
    Vault::open(&copy, text(), Options::plain()).unwrap()
}
#[test]
fn git_directory_order() {
    let tmp = tempfile::tempdir().unwrap();
    let v = text_repository(tmp.path());
    assert_eq!(
        v.db()
            .collection("a-b")
            .unwrap()
            .get("a21")
            .unwrap()
            .unwrap()["n"],
        1
    );
    assert!(v.db().collection("a").unwrap().get("x").unwrap().is_some());
}

#[test]
#[ignore = "requires jq 1.7+, tar and sha256sum"]
fn shell_rebuild() {
    let tmp = tempfile::tempdir().unwrap();
    let v = text_repository(tmp.path());
    let work = tmp.path().join("work");
    for (path, db) in [
        (
            &work,
            &load(fixture("text-plain"), text(), false, None).unwrap(),
        ),
        (&tmp.path().join("copy"), v.db()),
    ] {
        let output=std::process::Command::new("bash").current_dir(path)
.args(["-ec",r#"set -o pipefail
git archive main a-b | tar -xO | jq -Rrs 'split("\n") | map(select(length > 0)) | sort_by(fromjson."schlüssel")[]'
"#]).output().unwrap();
        assert!(output.status.success());
        let expected: Vec<u8> = db.view().0.tables["a-b"]
            .rows
            .values()
            .flat_map(|r| line(r.document.clone()))
            .collect();
        assert_eq!(output.stdout, expected);
    }
    let output = std::process::Command::new("bash")
        .current_dir(work)
        .args([
            "-ec",
            "export LC_ALL=C; cd a-b; sha256sum *.jsonl | sha256sum",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let m: Value = serde_json::from_slice(&fixture("text-plain")[HEADER]).unwrap();
    assert_eq!(
        &output.stdout[..64],
        m["collections"]["a-b"].as_str().unwrap().as_bytes()
    );
}

#[test]
fn unlisted_and_misnamed_parts_precede_blob_reads() {
    use crate::{ObjectFormat, Options, Vault, git};
    for (extra, error) in [
        ("notes/00.jsonl", VaultError::Limits),
        ("notes/FF.jsonl", Damaged),
        ("extra/00.jsonl", Damaged),
        ("notes.jsonl", Damaged),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let repo = git::init(tmp.path(), ObjectFormat::Sha256, MANIFEST).unwrap();
        let mut files: Files = fixture("notes-plain")
            .into_iter()
            .map(|(k, v)| (k, Content::Bytes(v)))
            .collect();
        files.insert(extra.into(), Content::Bytes(b"unused".to_vec()));
        let mut options = Options::plain();
        if error == VaultError::Limits {
            options.limits = options.limits.max_rows(2);
        }
        git::publish(&repo, None, &files, &options.author, &git::Flushed::new()).unwrap();
        let ids: Vec<_> = files
            .iter()
            .filter(|(p, _)| p.as_str() != HEADER)
            .map(|(_, data)| {
                let Content::Bytes(bytes) = data else {
                    panic!()
                };
                repo.write_blob(bytes).unwrap().detach()
            })
            .collect();
        drop(repo);
        git::READS.take();
        assert_eq!(Vault::open(tmp.path(), notes(), options).err(), Some(error));
        assert!(git::READS.take().iter().all(|id| !ids.contains(id)));
    }
}
