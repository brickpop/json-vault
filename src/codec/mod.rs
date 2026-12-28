mod assemble;
mod crypto;
mod files;
mod framing;
pub(crate) mod plain;
#[cfg(test)]
pub(crate) mod tests;
mod upgrade;
mod wire;

use files::filename;
pub(crate) use files::{HEADER, Layout, Parent, encode, take_manifest};

use crate::{
    Database, DbSchema, Limits, State, VaultError, View,
    files::{Content, Files},
    serialization::{self, hex},
    validation::MIB,
};
use VaultError::*;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use upgrade::Load;
pub(crate) const fn stored_limit(rows: usize, encrypted: bool) -> usize {
    let bytes = crate::validation::DATABASE_BYTES;
    if encrypted {
        // Base64 ciphertext needs 4/3 of the document bytes. The exposed
        // JSON IDs fit in one more copy. Allow 144 bytes per row for
        // the tag, rounding, key ID, nonce and JSON framing.
        7 * bytes / 3 + rows * 144
    } else {
        bytes + rows
    }
}
use crypto::{Secret, fill};
use wire::{Manifest, Slot};
use zeroize::Zeroizing;

pub(crate) const MANIFEST: usize = 512 * 1024;
const SLOTS: usize = 2048;

pub(crate) struct Image {
    pub(crate) manifest: Vec<u8>,
    blobs: Vec<Arc<Vec<u8>>>,
}
pub(super) fn version(manifest: &[u8]) -> Result<u32> {
    bounded(manifest.len(), MANIFEST)?;
    serde_json::from_slice::<serde_json::Value>(manifest)
        .ok()
        .and_then(|v| v["schema"].as_u64())
        .and_then(|n| n.try_into().ok())
        .ok_or(Damaged)
}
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
fn credential(value: &str) -> Result<()> {
    if (1..=1024).contains(&value.len()) {
        Ok(())
    } else {
        Err(Password)
    }
}

pub(crate) struct Keys {
    pub(crate) vault: [u8; 16],
    slot: Slot,
    key: Secret,
}
impl Keys {
    pub(crate) fn new(password: Zeroizing<String>) -> Result<Self> {
        credential(&password)?;
        let mut vault = [0; 16];
        fill(&mut vault)?;
        let mut slot = (
            crypto::random::<16>()?,
            1,
            crypto::random::<16>()?,
            String::new(),
            String::new(),
        );
        let mut key = Secret::default();
        fill(key.as_mut())?;
        slot.3 = crypto::random::<24>()?;
        let derived = crypto::derive(password, &slot.2)?;
        slot.4 = crypto::seal(
            &derived,
            &slot.3,
            key.as_ref(),
            &wire::wrap_aad(&hex(vault), &slot),
        )?;
        Ok(Self { vault, slot, key })
    }
}

pub(crate) fn open(
    password: Zeroizing<String>,
    schema: DbSchema,
    limits: Limits,
    parent: Option<&str>,
    files: &Image,
) -> Result<(Database, Keys)> {
    limits.validate()?;
    credential(&password)?;
    let mut m = wire::inspect(files, limits.rows)?;
    let key = crypto::unlock(password, &m.vault, &m.slots[0])?;
    m.verify(&key, parent, files)?;
    let mut load = Load::new(schema, limits, m.schema, &m.binding)?;
    for ((name, _), data) in m.files.iter().zip(&files.blobs) {
        load.collection(name)?;
        let mut previous = String::new();
        for raw in wire::lines(data) {
            let (id, _, _, nonce, data): wire::Envelope =
                serde_json::from_slice(raw).map_err(|_| Damaged)?;
            let payload = crypto::decrypt(&key, &nonce, &data, &m.row_aad(name, &id))?;
            load.row(name, &payload, Some(&id), &mut previous)?;
        }
    }
    Ok((
        load.finish()?,
        Keys {
            vault: framing::decode(&m.vault)?,
            slot: m.slots[0].clone(),
            key,
        },
    ))
}

fn inventory(raw: &[u8]) -> Result<(Vec<String>, bool)> {
    bounded(raw.len(), MANIFEST)?;
    #[derive(serde::Deserialize)]
    struct Format {
        format: u64,
    }
    let format = serde_json::from_slice::<Format>(raw)
        .map_err(|_| Damaged)?
        .format;
    if !matches!(format, 1 | 2) {
        return Err(Unsupported);
    }
    if format == 2 {
        let m = framing::manifest(raw)?;
        Ok((m.files.into_iter().map(|(name, _)| name).collect(), true))
    } else {
        let m = plain::manifest(raw)?;
        let names = m["files"]
            .as_array()
            .ok_or(Damaged)?
            .iter()
            .map(|f| f["collection"].as_str().map(str::to_owned).ok_or(Damaged))
            .collect::<Result<_>>()?;
        Ok((names, false))
    }
}
