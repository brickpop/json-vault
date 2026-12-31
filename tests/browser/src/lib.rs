#![cfg(target_arch = "wasm32")]
mod catalog;
use catalog::*;
use lsondb::{Edit, Remote, RemoteVault, VaultError};
use wasm_bindgen::prelude::*;
fn error(e: VaultError) -> JsValue {
    format!("{e:?}").into()
}

#[wasm_bindgen]
pub struct Client(RemoteVault);
#[wasm_bindgen]
impl Client {
    pub async fn connect(
        url: String,
        key: String,
        encrypted: bool,
        create: bool,
    ) -> Result<Client, JsValue> {
        let remote = Remote::new(&url, &key).map_err(error)?;
        let options = options(encrypted);
        let result = if create {
            RemoteVault::create(remote, schema(), options).await
        } else {
            RemoteVault::open(remote, schema(), options).await
        };
        result.map(Client).map_err(error)
    }
    pub fn has(&self, id: &str) -> bool {
        has(self.0.db(), id)
    }
    pub fn put(&self, id: &str) {
        put(self.0.db(), id)
    }
    pub fn remove(&self, id: &str) {
        let db = self.0.db();
        db.apply(db.view().revision(), vec![Edit::delete("notes", id)])
            .unwrap();
    }
    pub fn fill(&self) {
        let db = self.0.db();
        for batch in 0..10 {
            let edits = (0..10000)
                .map(|i| {
                    Edit::put(
                        "notes",
                        serde_json::json!({"id":format!("{:032x}",batch*10000+i),"label":null}),
                    )
                })
                .collect();
            db.apply(db.view().revision(), edits).unwrap();
        }
    }
    pub fn changes(&self) -> usize {
        let changes = self.0.changes();
        assert_eq!(self.0.has_changes(), !changes.is_empty());
        changes.len()
    }
    pub fn head(&self) -> String {
        self.0.head().to_string()
    }
    pub fn discard(&self) -> Result<(), JsValue> {
        self.0.discard().map_err(error)
    }
    pub async fn save(&self) -> Result<String, JsValue> {
        self.0.save().await.map(|h| h.to_string()).map_err(error)
    }
}

// Stop polling the Rust future while the upload is still pending.
#[wasm_bindgen]
impl Client {
    pub async fn cancel(&self, when: js_sys::Promise) {
        use std::{
            future::{Future, poll_fn},
            pin::pin,
            task::Poll,
        };
        let mut cancel = wasm_bindgen_futures::JsFuture::from(when);
        let mut save = pin!(self.0.save());
        poll_fn(|cx| {
            if std::pin::Pin::new(&mut cancel).poll(cx).is_ready() {
                return Poll::Ready(());
            }
            assert!(save.as_mut().poll(cx).is_pending());
            Poll::Pending
        })
        .await
    }
}

// Time the same cost parameters separately from encoding and the network.
#[wasm_bindgen]
pub fn derive() {
    use argon2::{Algorithm, Argon2, Params, Version};
    let params = Params::new(65536, 3, 4, Some(32)).unwrap();
    let mut key = [0; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(b"test only", &[1; 16], &mut key)
        .unwrap();
    std::hint::black_box(key);
}

#[wasm_bindgen]
pub struct Review(lsondb::Incoming);
#[wasm_bindgen]
impl Review {
    pub fn conflicts(&self) -> usize {
        self.0.conflicts().len()
    }
    pub fn changes(&self) -> usize {
        self.0.changes().len()
    }
    pub fn rotates(&self) -> bool {
        self.0.changes_password()
    }
    pub fn retired(&self) -> bool {
        self.0.retired_password()
    }
}
fn item(value: &str) -> Edit {
    Edit::put("items", serde_json::json!({"id":"one","value":value}))
}
#[wasm_bindgen]
impl Client {
    pub async fn unlock(url: String, key: String, password: String) -> Result<Client, JsValue> {
        let remote = Remote::new(&url, &key).map_err(error)?;
        RemoteVault::open(remote, schema(), lsondb::Options::password(password))
            .await
            .map(Client)
            .map_err(error)
    }
    pub fn set(&self, value: &str) {
        let db = self.0.db();
        db.apply(db.view().revision(), vec![item(value)]).unwrap();
    }
    pub fn value(&self) -> String {
        self.0
            .db()
            .view()
            .collection("items")
            .unwrap()
            .get("one")
            .unwrap()
            .unwrap()["value"]
            .as_str()
            .unwrap()
            .to_string()
    }
    pub async fn fetch(&self, password: Option<String>) -> Result<Option<Review>, JsValue> {
        let passwords = password.as_deref().into_iter().collect::<Vec<_>>();
        self.0
            .fetch(&passwords)
            .await
            .map(|review| review.map(Review))
            .map_err(error)
    }
    pub fn merge(&self, review: &Review, value: Option<String>) -> Result<(), JsValue> {
        let edits = value.as_deref().into_iter().map(item).collect();
        self.0.merge(&review.0, edits).map_err(error)
    }
    pub fn has_password(&self, password: &str) -> bool {
        self.0.has_password(password)
    }
    pub async fn rotate(&self, password: String) -> Result<String, JsValue> {
        self.0
            .change_password(password)
            .await
            .map(|id| id.to_string())
            .map_err(error)
    }
}

#[path = "../../../examples/browser/online.rs"]
mod online;

#[wasm_bindgen]
pub async fn check_book(url: String, key: String) -> Result<(), JsValue> {
    let remote = Remote::new(&url, &key).map_err(error)?;
    let schema = online::schema();
    let v = RemoteVault::open(remote, schema, options(true))
        .await
        .map_err(error)?;
    assert_eq!(
        v.db()
            .view()
            .collection("books")
            .unwrap()
            .get("b1")
            .unwrap(),
        Some(serde_json::json!({"id":"b1", "title":"Dune"}))
    );
    Ok(())
}

#[wasm_bindgen]
pub async fn check_unique(url: String, key: String) -> Result<(), JsValue> {
    use lsondb::{Broken, DbSchema, Error};
    let remote = || Remote::new(&url, &key).map_err(error);
    let upgraded = || {
        DbSchema::from(&schema())
            .version(2)
            .change_model("notes", |m| m.unique("label"))
            .build()
            .unwrap()
    };
    let note =
        |id: &str, label: &str| Edit::put("notes", serde_json::json!({"id":id,"label":label}));
    let apply = |v: &RemoteVault, edits| v.db().apply(v.db().view().revision(), edits).unwrap();
    let old = RemoteVault::create(remote()?, schema(), options(true))
        .await
        .map_err(error)?;
    apply(&old, vec![note("a", "same"), note("b", "same")]);
    old.save().await.map_err(error)?;
    assert!(matches!(
        RemoteVault::open(remote()?, upgraded(), options(true)).await,
        Err(VaultError::Schema(Error::Unique))
    ));
    let repair = RemoteVault::open(remote()?, schema(), options(true))
        .await
        .map_err(error)?;
    apply(&repair, vec![note("b", "fixed")]);
    repair.save().await.map_err(error)?;
    let local = RemoteVault::open(remote()?, upgraded(), options(true))
        .await
        .map_err(error)?;
    apply(&local, vec![note("c", "new")]);
    apply(&repair, vec![note("d", "new")]);
    repair.save().await.map_err(error)?;
    let incoming = local.fetch(&[]).await.map_err(error)?.unwrap();
    assert!(incoming.conflicts().is_empty());
    assert_eq!(
        local.merge(&incoming, vec![]),
        Err(VaultError::Schema(Error::Unique))
    );
    let broken = local
        .db()
        .view()
        .broken(incoming.edits(vec![]).map_err(error)?)
        .unwrap();
    assert!(matches!(broken.as_slice(),[Broken::Unique{ids,..}] if ids==&["c","d"]));
    local
        .merge(&incoming, vec![note("d", "other")])
        .map_err(error)?;
    local.save().await.map_err(error)?;
    let reopened = RemoteVault::open(remote()?, upgraded(), options(true))
        .await
        .map_err(error)?;
    let notes = reopened.db().view().collection("notes").unwrap();
    assert!(notes.get("d").unwrap().unwrap()["label"] == "other");
    Ok(())
}
