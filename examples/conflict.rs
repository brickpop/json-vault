#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(not(target_arch = "wasm32"))]
mod common;

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "common/host.rs"]
mod host;

#[cfg(not(target_arch = "wasm32"))]
use lsondb::{Edit, ObjectFormat, Options, Remote, Vault, VaultError};
#[cfg(not(target_arch = "wasm32"))]
use serde_json::json;

#[cfg(not(target_arch = "wasm32"))]
fn put(vault: &Vault, title: &str) -> Result<(), Box<dyn std::error::Error>> {
    vault.db().apply(
        vault.db().view().revision(),
        vec![Edit::put("books", json!({"id":"b1","title":title}))],
    )?;
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn run(url: &str, token: &str) -> Result<(), Box<dyn std::error::Error>> {
    let remote = Remote::new(url, token)?;
    let dir = tempfile::tempdir()?;
    let first = Vault::create(
        &dir.path().join("first"),
        common::books(),
        Options::plain(),
        ObjectFormat::Sha1,
    )?;
    put(&first, "base")?;
    first.save()?;
    first.push(&remote)?;
    let second = Vault::download(
        &remote,
        &dir.path().join("second"),
        common::books(),
        Options::plain(),
    )?;

    put(&first, "mine")?;
    first.save()?;
    first.push(&remote)?;
    put(&second, "theirs")?;
    second.save()?;
    assert_eq!(second.push(&remote), Err(VaultError::Conflict));

    let incoming = second.fetch(&remote, &[])?.expect("first device saved");
    let conflicts = incoming.conflicts();
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].base, Some(json!({"id":"b1","title":"base"})));
    assert_eq!(
        conflicts[0].local,
        Some(json!({"id":"b1","title":"theirs"}))
    );
    assert_eq!(conflicts[0].remote, Some(json!({"id":"b1","title":"mine"})));
    // After showing both rows, the user chooses the fetched version.
    let chosen = conflicts[0].remote.clone().expect("chosen row");
    second.merge(&incoming, vec![Edit::put("books", chosen.clone())])?;
    second.save()?;
    second.push(&remote)?;
    drop(second);
    let reopened = Vault::open(
        &dir.path().join("second"),
        common::books(),
        Options::plain(),
    )?;
    assert_eq!(
        reopened.db().view().collection("books")?.get("b1")?,
        Some(chosen.clone())
    );
    let downloaded = Vault::download(
        &remote,
        &dir.path().join("confirmed"),
        common::books(),
        Options::plain(),
    )?;
    assert_eq!(downloaded.head(), reopened.head());
    assert_eq!(
        downloaded.db().view().collection("books")?.get("b1")?,
        Some(chosen)
    );
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    run(
        &std::env::var("LSONDB_SYNC_URL")?,
        &std::env::var("LSONDB_SYNC_TOKEN")?,
    )
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn example() {
    let host = host::Host::new("sha1");
    run(&host.url(), "fixture").unwrap();
}
