#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(not(target_arch = "wasm32"))]
mod common;

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "common/host.rs"]
mod host;

#[cfg(all(test, not(target_arch = "wasm32")))]
use lsondb::VaultError;
#[cfg(not(target_arch = "wasm32"))]
use lsondb::{Edit, ObjectFormat, Options, Remote, Vault};
#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;

#[cfg(not(target_arch = "wasm32"))]
fn run(
    old_path: &Path,
    fresh_path: &Path,
    remote: &Remote,
    current_password: &str,
    fresh_password: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let schema = common::books();
    let old = Vault::open(
        old_path,
        schema.clone(),
        Options::password(current_password.into()),
    )?;
    // This example requires common::books() and all books to fit the 64 MiB
    // result limit. For another schema, collect every collection from this
    // view and apply related rows together before saving and pushing once.
    let view = old.db().view();
    let rows = view.collection("books")?.find().collect()?;
    let fresh = Vault::create(
        fresh_path,
        schema,
        Options::password(fresh_password.into()),
        ObjectFormat::Sha1,
    )?;
    fresh.db().apply(
        fresh.db().view().revision(),
        rows.into_iter()
            .map(|row| Edit::put("books", row))
            .collect(),
    )?;
    fresh.save()?;
    if fresh.push(remote)? != fresh.head() {
        return Err(std::io::Error::other("new repository did not confirm the save").into());
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let remote = Remote::new(
        &std::env::var("LSONDB_NEW_URL")?,
        &std::env::var("LSONDB_NEW_TOKEN")?,
    )?;
    run(
        Path::new(&std::env::var("LSONDB_OLD_PATH")?),
        Path::new(&std::env::var("LSONDB_NEW_PATH")?),
        &remote,
        &std::env::var("LSONDB_CURRENT_PASSWORD")?,
        &std::env::var("LSONDB_FRESH_PASSWORD")?,
    )
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn example() {
    use serde_json::json;

    let dir = tempfile::tempdir().unwrap();
    let old_path = dir.path().join("old");
    let fresh_path = dir.path().join("fresh");
    let old_host = host::Host::new("sha1");
    let new_host = host::Host::new("sha1");
    let old_remote = Remote::new(&old_host.url(), "fixture").unwrap();
    let new_remote = Remote::new(&new_host.url(), "fixture").unwrap();
    let old = Vault::create(
        &old_path,
        common::books(),
        Options::password("former password".into()),
        ObjectFormat::Sha1,
    )
    .unwrap();
    old.db()
        .apply(
            old.db().view().revision(),
            vec![
                Edit::put("books", json!({"id":"b1","title":"Dune"})),
                Edit::put("books", json!({"id":"b2","title":"Pride"})),
            ],
        )
        .unwrap();
    old.save().unwrap();
    old.push(&old_remote).unwrap();
    old.change_password("current password".into()).unwrap();
    old.push(&old_remote).unwrap();
    drop(old);

    run(
        &old_path,
        &fresh_path,
        &new_remote,
        "current password",
        "fresh password",
    )
    .unwrap();
    let restored = Vault::download(
        &new_remote,
        &dir.path().join("restored"),
        common::books(),
        Options::password("fresh password".into()),
    )
    .unwrap();
    assert_eq!(
        restored
            .db()
            .view()
            .collection("books")
            .unwrap()
            .find()
            .collect()
            .unwrap(),
        vec![
            json!({"id":"b1","title":"Dune"}),
            json!({"id":"b2","title":"Pride"}),
        ]
    );
    assert!(matches!(
        Vault::open(
            &fresh_path,
            common::books(),
            Options::password("former password".into())
        ),
        Err(VaultError::Password)
    ));
    let history = std::process::Command::new("git")
        .args([
            "-C",
            fresh_path.to_str().unwrap(),
            "rev-list",
            "--count",
            "main",
        ])
        .output()
        .unwrap();
    assert!(history.status.success());
    assert_eq!(history.stdout, b"2\n");
    assert!(old_path.exists());
    std::fs::remove_dir_all(&old_path).unwrap();
    drop(old_host);
    assert!(!old_path.exists());
}
