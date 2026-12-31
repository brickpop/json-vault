//! One manifest and a sorted set of part files per version.
mod crypto;
#[cfg(all(test, feature = "remote", not(target_arch = "wasm32")))]
thread_local! {pub(crate) static DERIVATIONS:std::cell::Cell<usize>=const{std::cell::Cell::new(0)};}
mod files;
#[cfg(all(test, not(target_arch = "wasm32")))]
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
pub(crate) use upgrade::Load;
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
pub(crate) fn credential(password: &str) -> Result<()> {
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
        Self::generate(crypto::random::<16>()?, password)
    }

    pub(crate) fn rotate(&self, password: Zeroizing<String>) -> Result<Self> {
        self.check_new(&password)?;
        Self::generate(self.vault.clone(), password)
    }

    pub(crate) fn opens(&self, password: &str) -> Result<bool> {
        credential(password)?;
        let derived = crypto::derive(password, &self.salt)?;
        Ok(decrypt(&derived, &unpack(&self.sealed_key)?, &key_aad(&self.vault)).is_ok())
    }

    pub(crate) fn check_new(&self, password: &str) -> Result<()> {
        if self.opens(password)? {
            return Err(Password);
        }
        Ok(())
    }

    #[cfg(feature = "remote")]
    pub(crate) fn same(&self, other: &Self) -> bool {
        self.vault == other.vault && self.salt == other.salt && self.sealed_key == other.sealed_key
    }

    fn generate(vault: String, password: Zeroizing<String>) -> Result<Self> {
        let salt = crypto::random::<16>()?;
        let mut key = Secret::default();
        crypto::fill(key.as_mut())?;
        let derived = crypto::derive(&password, &salt)?;
        drop(password);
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
        Self::authenticate(m, parent, |vault, salt, _, raw| {
            credential(&password)?;
            let derived = crypto::derive(&password, salt)?;
            drop(password);
            let data = decrypt(&derived, raw, &key_aad(vault)).map_err(|_| Password)?;
            let mut key = Secret::default();
            key.copy_from_slice(&data);
            Ok(key)
        })
    }

    fn authenticate(
        m: &mut Value,
        parent: Option<&str>,
        open: impl FnOnce(&str, &str, &str, &[u8]) -> Result<Secret>,
    ) -> Result<Self> {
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
        let key = open(&vault, &salt, &sealed_key, &raw)?;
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
        Self::parse(Self::manifest(raw)?, |m, encrypted| {
            if encrypted != password.is_some() {
                return Err(AccessMismatch);
            }
            let keys = password.map(|p| Keys::unlock(m, p, parent)).transpose()?;
            Ok(keys)
        })
    }

    #[cfg(feature = "remote")]
    pub fn fetched<'a>(
        tip: (&[u8], Option<&str>),
        base: (&[u8], Option<&str>),
        held: &[&Keys],
        passwords: impl Iterator<Item = Result<&'a str>> + Clone,
    ) -> Result<(Self, Self)> {
        let header = |raw: &[u8]| {
            let m = Self::manifest(raw)?;
            if m.get("encryption").is_some() == held.is_empty() {
                return Err(AccessMismatch);
            }
            if let Some(k) = held.first() {
                require(m["encryption"]["vault"] == k.vault)?;
            }
            Ok(m)
        };
        let latest = header(tip.0)?;
        let old = header(base.0)?;
        let open = |m, parent: Option<&str>, extra: Option<&Keys>| {
            Self::parse(m, |m, encrypted| {
                if !encrypted {
                    return Ok(None);
                }
                Keys::authenticate(m, parent, |vault, salt, sealed, raw| {
                    if let Some(k) = held
                        .iter()
                        .copied()
                        .chain(extra)
                        .find(|k| k.salt == salt && k.sealed_key == sealed)
                    {
                        return Ok(k.key.clone());
                    }
                    for password in passwords.clone() {
                        let password = password?;
                        if credential(password).is_err() {
                            continue;
                        }
                        let derived = crypto::derive(password, salt)?;
                        if let Ok(data) = decrypt(&derived, raw, &key_aad(vault)) {
                            let mut key = Secret::default();
                            key.copy_from_slice(&data);
                            return Ok(key);
                        }
                    }
                    Err(Password)
                })
                .map(Some)
            })
        };
        let latest = open(latest, tip.1, None)?;
        let old = open(old, base.1, latest.keys.as_ref())?;
        Ok((latest, old))
    }

    fn manifest(raw: &[u8]) -> Result<Value> {
        bounded(raw.len(), MANIFEST)?;
        let bytes = raw.strip_suffix(b"\n").ok_or(Damaged)?;
        let m = serialization::canonical(bytes).map_err(|_| Damaged)?;
        supported(&m["format"])?;
        Ok(m)
    }
    fn parse(
        mut m: Value,
        unlock: impl FnOnce(&mut Value, bool) -> Result<Option<Keys>>,
    ) -> Result<Self> {
        let encrypted = m.get("encryption").is_some();
        let keys = unlock(&mut m, encrypted)?;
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
