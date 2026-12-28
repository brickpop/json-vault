//! One manifest and a sorted set of part files per version.
mod crypto;
mod files;
#[cfg(test)]
mod tests;
mod upgrade;
use crate::{
    Database, DbSchema, Limits, State, VaultError, View,
    files::{Content, Files},
    serialization::{self, hex},
    validation::MIB,
};
use VaultError::*;
use crypto::{Secret, decrypt, seal, unpack};
pub(crate) use files::{Digests, Parent, encode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use upgrade::Load;
use zeroize::Zeroizing;

pub(crate) const HEADER: &str = "manifest.json";
pub(crate) const MANIFEST: usize = 512 * 1024;
type Result<T> = std::result::Result<T, VaultError>;
fn require(valid: bool) -> Result<()> {
    if valid { Ok(()) } else { Err(Damaged) }
}
fn bounded(size: usize, limit: usize) -> Result<()> {
    if size > limit {
        Err(VaultError::Limits)
    } else {
        Ok(())
    }
}
pub(crate) const fn stored_limit(rows: usize, encrypted: bool) -> usize {
    let bytes = crate::validation::DATABASE_BYTES;
    // The visible JSON ID fits within one copy of the encoded document.
    if encrypted {
        7 * bytes / 3 + 72 * rows
    } else {
        bytes + rows
    }
}
fn bucket(id: &str) -> u8 {
    Sha256::digest(id.as_bytes())[0]
}
fn decode<const N: usize>(s: &str) -> Result<[u8; N]> {
    require(
        s.len() == 2 * N
            && s.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
    )?;
    let mut out = [0; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).map_err(|_| Damaged)?;
    }
    Ok(out)
}
fn credential(password: &str) -> Result<()> {
    if (1..=1024).contains(&password.len()) {
        Ok(())
    } else {
        Err(Password)
    }
}

pub(crate) struct Keys {
    vault: String,
    salt: String,
    sealed_key: String,
    key: Secret,
}
fn key_aad(vault: &str) -> Vec<u8> {
    serialization::encode(json!(["key", 1, vault, 1]))
}
fn manifest_aad(m: &Value) -> Vec<u8> {
    serialization::encode(json!(["manifest", m]))
}
impl Keys {
    pub(crate) fn new(password: Zeroizing<String>) -> Result<Self> {
        credential(&password)?;
        let vault = crypto::random::<16>()?;
        let salt = crypto::random::<16>()?;
        let mut key = Secret::default();
        crypto::fill(key.as_mut())?;
        let derived = crypto::derive(password, &salt)?;
        let sealed_key = seal(&derived, key.as_ref(), &key_aad(&vault))?;
        Ok(Self {
            vault,
            salt,
            sealed_key,
            key,
        })
    }
    fn row_aad(&self, schema: u32, name: &str, id: &str) -> Vec<u8> {
        serialization::encode(json!(["row", 1, self.vault, 1, schema, name, id]))
    }
    fn sign(&self, m: &mut Value, parent: Option<&str>) -> Result<()> {
        m["encryption"] = json!({
            "parent": parent,
            "salt": self.salt,
            "sealed_key": self.sealed_key,
            "suite": 1,
            "vault": self.vault
        });
        m["encryption"]["tag"] = json!(seal(&self.key, &[], &manifest_aad(m))?);
        Ok(())
    }
    fn unlock(m: &mut Value, password: Zeroizing<String>, parent: Option<&str>) -> Result<Self> {
        let e = m["encryption"].as_object_mut().ok_or(Damaged)?;
        supported(e.get("suite").ok_or(Damaged)?)?;
        require(e.len() == 6 && e.contains_key("parent"))?;
        let tag = e.remove("tag").ok_or(Damaged)?;
        let tag = unpack(tag.as_str().ok_or(Damaged)?)?;
        let text = |field: &str| {
            e.get(field)
                .and_then(Value::as_str)
                .map(String::from)
                .ok_or(Damaged)
        };
        let vault = text("vault")?;
        decode::<16>(&vault)?;
        let salt = text("salt")?;
        decode::<16>(&salt)?;
        let sealed_key = text("sealed_key")?;
        let raw = unpack(&sealed_key)?;
        require(raw.len() == 72 && tag.len() == 40)?;
        credential(&password)?;
        let derived = crypto::derive(password, &salt)?;
        let data = decrypt(&derived, &raw, &key_aad(&vault)).map_err(|_| Password)?;
        let mut key = Secret::default();
        key.copy_from_slice(&data);
        decrypt(&key, &tag, &manifest_aad(m))?;
        require(m["encryption"]["parent"] == json!(parent))?;
        Ok(Self {
            vault,
            salt,
            sealed_key,
            key,
        })
    }
}
fn supported(v: &Value) -> Result<()> {
    if v.as_i64().ok_or(Damaged)? != 1 {
        Err(Unsupported)
    } else {
        Ok(())
    }
}

pub(crate) struct Layout {
    pub version: u32,
    pub keys: Option<Keys>,
    binding: String,
    pub collections: BTreeMap<String, [u8; 32]>,
}
impl Layout {
    pub fn new(
        raw: &[u8],
        password: Option<Zeroizing<String>>,
        parent: Option<&str>,
    ) -> Result<Self> {
        bounded(raw.len(), MANIFEST)?;
        let bytes = raw.strip_suffix(b"\n").ok_or(Damaged)?;
        let mut m = serialization::canonical(bytes, true).map_err(|e| {
            if e == serialization::parse::Fault::Limit {
                VaultError::Limits
            } else {
                Damaged
            }
        })?;
        supported(&m["format"])?;
        let encrypted = m.get("encryption").is_some();
        if encrypted != password.is_some() {
            return Err(AccessMismatch);
        }
        let keys = password
            .map(|p| Keys::unlock(&mut m, p, parent))
            .transpose()?;
        require(m.as_object().ok_or(Damaged)?.len() == 4 + usize::from(encrypted))?;
        let version = u32::try_from(m["schema"].as_u64().ok_or(Damaged)?).map_err(|_| Damaged)?;
        require(version > 0)?;
        let binding = m["fingerprint"].as_str().ok_or(Damaged)?.to_owned();
        decode::<32>(&binding)?;
        let mut collections = BTreeMap::new();
        for (name, digest) in m["collections"].as_object().ok_or(Damaged)? {
            crate::schema::check_collection(name).map_err(|_| Damaged)?;
            collections.insert(name.clone(), decode(digest.as_str().ok_or(Damaged)?)?);
        }
        Ok(Self {
            version,
            keys,
            binding,
            collections,
        })
    }
}
