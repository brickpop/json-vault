#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(not(target_arch = "wasm32"))]
#[cfg(test)]
mod common;

#[cfg(not(target_arch = "wasm32"))]
#[cfg(test)]
use json_vault::{CommitId, Edit, ObjectFormat, Options, Vault, VaultError};
#[cfg(not(target_arch = "wasm32"))]
#[cfg(test)]
use serde_json::{Value, json};

#[cfg(not(target_arch = "wasm32"))]
#[cfg(test)]
fn put(vault: &Vault, id: &str, title: &str) {
    vault
        .db()
        .apply(
            vault.db().view().revision(),
            vec![Edit::put("books", json!({"id": id, "title": title}))],
        )
        .unwrap();
}

// For one writer, the old live view is the user's desired state. The app
// pauses edits and keeps the old handle on every error.
#[cfg(not(target_arch = "wasm32"))]
#[cfg(test)]
fn recover(
    old: Vault,
    before: CommitId,
    path: &std::path::Path,
) -> Result<Vault, (VaultError, Vault)> {
    if old.head() != before {
        return match old.save() {
            Ok(_) => Ok(old),
            Err(error) => Err((error, old)),
        };
    }
    let fresh = match Vault::open(path, common::books(), Options::plain()) {
        Ok(fresh) => fresh,
        Err(error) => return Err((error, old)),
    };
    if fresh.head() == old.head() {
        drop(fresh);
        return match old.save() {
            Ok(_) => Ok(old),
            // Conflict means the head moved after reopening. Repeat the
            // entire comparison with the returned old handle.
            Err(error) => Err((error, old)),
        };
    }
    let result = reconcile(&old, &fresh);
    match result {
        Ok(()) => Ok(fresh),
        Err(error) => Err((error, old)),
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg(test)]
fn reconcile(old: &Vault, fresh: &Vault) -> Result<(), VaultError> {
    let old_rows = old.db().view().collection("books")?.find().collect()?;
    let new_rows = fresh.db().view().collection("books")?.find().collect()?;
    let old_by_id: std::collections::BTreeMap<_, _> = old_rows
        .iter()
        .map(|row| (row["id"].as_str().unwrap(), row))
        .collect();
    let new_by_id: std::collections::BTreeMap<_, _> = new_rows
        .iter()
        .map(|row| (row["id"].as_str().unwrap(), row))
        .collect();
    let mut edits = Vec::new();
    for (id, row) in &old_by_id {
        if new_by_id.get(id) != Some(row) {
            edits.push(Edit::put("books", (*row).clone()));
        }
    }
    for id in new_by_id.keys() {
        if !old_by_id.contains_key(id) {
            edits.push(Edit::delete("books", id));
        }
    }
    if !edits.is_empty() {
        fresh.db().apply(fresh.db().view().revision(), edits)?;
    }
    fresh.save().map(|_| ())
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg(test)]
fn setup() -> (tempfile::TempDir, std::path::PathBuf, Vault) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("books.git");
    let vault = Vault::create(
        &path,
        common::books(),
        Options::plain(),
        ObjectFormat::Sha256,
    )
    .unwrap();
    put(&vault, "b1", "A");
    vault.save().unwrap();
    (dir, path, vault)
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg(test)]
fn row(vault: &Vault, id: &str) -> Option<Value> {
    vault
        .db()
        .view()
        .collection("books")
        .unwrap()
        .get(id)
        .unwrap()
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg(test)]
fn save_again(vault: &Vault, path: &std::path::Path) {
    put(vault, "b3", "later");
    vault.save().unwrap();
    let reopened = Vault::open(path, common::books(), Options::plain()).unwrap();
    assert_eq!(row(&reopened, "b3").unwrap()["title"], "later");
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
#[cfg(test)]
fn edit_during_save() {
    let (_dir, path, old) = setup();
    let before = old.head();
    let writer = Vault::open(&path, common::books(), Options::plain()).unwrap();
    put(&writer, "b1", "B");
    writer.save().unwrap();
    // The attempted save held B; the user made C before learning its result.
    put(&old, "b1", "C");
    let active = recover(old, before, &path).ok().unwrap();
    save_again(&active, &path);
    let fresh = Vault::open(&path, common::books(), Options::plain()).unwrap();
    assert_eq!(row(&fresh, "b1").unwrap()["title"], "C");
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
#[cfg(test)]
fn edit_back_to_original_value() {
    let (_dir, path, old) = setup();
    let before = old.head();
    let writer = Vault::open(&path, common::books(), Options::plain()).unwrap();
    put(&writer, "b1", "B");
    writer.save().unwrap();
    put(&old, "b1", "B");
    put(&old, "b1", "A");
    assert!(old.changes().is_empty());
    let active = recover(old, before, &path).ok().unwrap();
    save_again(&active, &path);
    let fresh = Vault::open(&path, common::books(), Options::plain()).unwrap();
    assert_eq!(row(&fresh, "b1").unwrap()["title"], "A");
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
#[cfg(test)]
fn added_then_deleted_row() {
    let (_dir, path, old) = setup();
    let before = old.head();
    let writer = Vault::open(&path, common::books(), Options::plain()).unwrap();
    put(&writer, "b2", "temporary");
    writer.save().unwrap();
    put(&old, "b2", "temporary");
    old.db()
        .apply(
            old.db().view().revision(),
            vec![Edit::delete("books", "b2")],
        )
        .unwrap();
    assert!(old.changes().is_empty());
    let active = recover(old, before, &path).ok().unwrap();
    save_again(&active, &path);
    let fresh = Vault::open(&path, common::books(), Options::plain()).unwrap();
    assert_eq!(row(&fresh, "b2"), None);
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
#[cfg(test)]
fn save_did_not_land() {
    let (_dir, path, old) = setup();
    let before = old.head();
    put(&old, "b1", "B");
    std::fs::create_dir(path.join("refs/heads/main.lock")).unwrap();
    assert!(matches!(old.save(), Err(VaultError::Io(_))));
    std::fs::remove_dir(path.join("refs/heads/main.lock")).unwrap();
    let active = recover(old, before, &path).ok().unwrap();
    save_again(&active, &path);
    let fresh = Vault::open(&path, common::books(), Options::plain()).unwrap();
    assert_eq!(row(&fresh, "b1").unwrap()["title"], "B");
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn failed_reopen_keeps_original_handle() {
    let (_dir, path, old) = setup();
    let before = old.head();
    let hidden = path.with_extension("hidden");
    std::fs::rename(&path, &hidden).unwrap();
    let (error, old) = recover(old, before, &path).err().unwrap();
    assert_eq!(error, VaultError::NotFound);
    std::fs::rename(hidden, &path).unwrap();
    save_again(&old, &path);
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn advanced_head_retries_original_handle() {
    let (_dir, path, old) = setup();
    let before = old.head();
    put(&old, "b1", "B");
    old.save().unwrap();
    let active = recover(old, before, &path).ok().unwrap();
    save_again(&active, &path);
    assert_eq!(row(&active, "b1").unwrap()["title"], "B");
}

#[cfg(not(target_arch = "wasm32"))]
fn main() {}
