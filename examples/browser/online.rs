use json_vault::{DbSchema, Edit, Model, Options, Remote, RemoteVault, Type, VaultError};
use serde_json::json;
use wasm_bindgen::prelude::*;

pub fn schema() -> DbSchema {
    DbSchema::new(1)
        .add_model(
            Model::closed("books")
                .primary_key("id", Type::Text)
                .required("title", Type::Text)
                .index("title"),
        )
        .build()
        .expect("valid book schema")
}

fn message(error: VaultError) -> JsValue {
    match error {
        VaultError::Io(_) => "offline".into(),
        VaultError::Conflict => "conflict".into(),
        _ => error.to_string().into(),
    }
}

#[wasm_bindgen]
pub struct Books(RemoteVault);

#[wasm_bindgen]
impl Books {
    /// Initialize a dedicated empty repository once.
    pub async fn create(url: String, key: String, password: String) -> Result<(), JsValue> {
        let remote = Remote::new(&url, &key).map_err(message)?;
        RemoteVault::create(remote, schema(), Options::password(password))
            .await
            .map(|_| ())
            .map_err(message)
    }

    pub async fn open(url: String, key: String, password: String) -> Result<Books, JsValue> {
        let remote = Remote::new(&url, &key).map_err(message)?;
        RemoteVault::open(remote, schema(), Options::password(password))
            .await
            .map(Books)
            .map_err(message)
    }

    pub fn edit(&self, title: String) -> Result<(), JsValue> {
        let db = self.0.db();
        let book = Edit::put("books", json!({"id":"b1", "title":title}));
        db.apply(db.view().revision(), vec![book])
            .map_err(|e| message(e.into()))?;
        Ok(())
    }

    pub async fn save(&self) -> Result<(), JsValue> {
        // Retry once on the same handle. A conflict needs fetch and merge.
        match self.0.save().await {
            Err(VaultError::Io(_)) => self.0.save().await,
            result => result,
        }
        .map(|_| ())
        .map_err(message)
    }
}
