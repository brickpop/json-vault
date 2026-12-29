#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(not(target_arch = "wasm32"))]
mod common;

#[cfg(not(target_arch = "wasm32"))]
use json_vault::{Edit, ObjectFormat, Options, Vault, VaultError};
#[cfg(not(target_arch = "wasm32"))]
use serde_json::json;

#[cfg(not(target_arch = "wasm32"))]
fn git(path: &std::path::Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(path)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap()
}

#[cfg(not(target_arch = "wasm32"))]
fn run() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let schema = common::books();
    for (name, access) in [
        ("plain.git", Options::plain()),
        ("sealed.git", Options::password("example password".into())),
    ] {
        let path = dir.path().join(name);
        let vault = Vault::create(&path, schema.clone(), access, ObjectFormat::Sha256)?;
        vault.db().apply(
            vault.db().view().revision(),
            vec![Edit::put("books", json!({"id":"b1","title":"Dune"}))],
        )?;
        vault.save()?;
        drop(vault);
        let access = if name == "plain.git" {
            Options::plain()
        } else {
            Options::password("example password".into())
        };
        let reopened = Vault::open(&path, schema.clone(), access)?;
        assert_eq!(
            reopened
                .db()
                .view()
                .collection("books")?
                .get("b1")?
                .unwrap()["title"],
            "Dune"
        );
        let part = git(&path, &["ls-tree", "-r", "--name-only", "main"])
            .lines()
            .find(|line| line.starts_with("books/") && line.ends_with(".jsonl"))
            .unwrap()
            .to_owned();
        let stored: serde_json::Value =
            serde_json::from_str(&git(&path, &["show", &format!("main:{part}")]))?;
        let manifest = git(&path, &["show", "main:manifest.json"]);
        assert!(manifest.contains("books"));
        if name == "plain.git" {
            assert_eq!(stored["title"], "Dune");
        } else {
            assert_eq!(stored["id"], "b1");
            assert!(stored.get("body").is_some());
            assert!(stored.get("title").is_none());
            assert!(!manifest.contains("Dune"));
            assert!(matches!(
                Vault::open(
                    &path,
                    schema.clone(),
                    Options::password("wrong password".into())
                ),
                Err(VaultError::Password)
            ));
        }
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    run()
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn example() {
    run().unwrap();
}
