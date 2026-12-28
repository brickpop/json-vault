mod assemble;
mod crypto;
mod framing;
pub(crate) mod plain;
#[cfg(test)]
mod tests;
mod wire;

use crate::{
    Database, DbSchema, Limits, State, View,
    serialization::{self, hex},
    validation::MIB,
};
use Failure::*;
use crypto::{Secret, fill};
use wire::{Manifest, Slot};
use zeroize::Zeroizing;

const MANIFEST: usize = 512 * 1024;
const SLOTS: usize = 256;

pub(crate) struct Image {
    pub(crate) manifest: Vec<u8>,
    pub(crate) blobs: Vec<Vec<u8>>,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Failure {
    InvalidLimits,
    InvalidCredential,
    Unsupported,
    Binding,
    LimitExceeded,
    UnlockFailed,
    Damaged,
    RandomUnavailable,
}
type Result<T> = std::result::Result<T, Failure>;
impl From<crate::Error> for Failure {
    fn from(error: crate::Error) -> Self {
        match error {
            crate::Error::LimitExceeded => LimitExceeded,
            crate::Error::InvalidLimits => InvalidLimits,
            _ => Damaged,
        }
    }
}
fn require(valid: bool) -> Result<()> {
    if valid { Ok(()) } else { Err(Damaged) }
}
fn bounded(size: usize, limit: usize) -> Result<()> {
    if size > limit {
        Err(LimitExceeded)
    } else {
        Ok(())
    }
}
fn credential(value: &str) -> Result<()> {
    if (1..=1024).contains(&value.len()) {
        Ok(())
    } else {
        Err(InvalidCredential)
    }
}

pub(crate) struct Keys {
    pub(crate) vault: [u8; 16],
    slot: Slot,
    key: Secret,
}
impl Keys {
    pub(crate) fn new(password: String) -> Result<Self> {
        let password = Zeroizing::new(password);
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

/// For a child, supply the parent ID, its unedited view and the exact
/// image from the same successful open. Unchanged rows reuse those bytes.
pub(crate) fn write(
    keys: &Keys,
    view: &View,
    previous: Option<([u8; 32], &View, &Image)>,
) -> Result<Image> {
    assemble::encode(keys, &view.0, previous)
}

pub(crate) fn open(
    vault: [u8; 16],
    password: String,
    schema: DbSchema,
    limits: Limits,
    parent: Option<[u8; 32]>,
    files: &Image,
) -> Result<(Database, Keys)> {
    let password = Zeroizing::new(password);
    let mut state = State::start(schema, limits, 0)?;
    credential(&password)?;
    let mut manifest = wire::inspect(files, limits.rows)?;
    if manifest.vault != hex(vault)
        || manifest.schema != state.version
        || manifest.binding != serialization::binding(&state)
    {
        return Err(Binding);
    }
    let key = crypto::unlock(password, &manifest.vault, &manifest.slots[0])?;
    manifest.verify(&key, parent, files)?;
    require(files.blobs.len() == state.tables.len())?;
    for (i, name) in state
        .tables
        .keys()
        .cloned()
        .collect::<Vec<_>>()
        .iter()
        .enumerate()
    {
        let mut previous = None;
        for raw in wire::lines(&files.blobs[i]) {
            // inspect already validated the framing of these immutable bytes.
            let (id, _, _, nonce, data): wire::Envelope =
                serde_json::from_slice(raw).map_err(|_| Damaged)?;
            require(previous.as_ref().is_none_or(|p: &String| p < &id))?;
            let payload = crypto::decrypt(&key, &nonce, &data, &manifest.row_aad(i, &id))?;
            bounded(payload.len(), MIB)?;
            let mut row = serialization::canonical(&payload, Some(&state.tables[name].model.root))
                .map_err(|e| {
                    if e == serialization::parse::Fault::Limit {
                        LimitExceeded
                    } else {
                        Damaged
                    }
                })?;
            require(state.insert(name, &mut row)?.as_ref() == id)?;
            previous = Some(id);
        }
    }
    Ok((
        Database::finish(state)?,
        Keys {
            vault,
            slot: manifest.slots[0].clone(),
            key,
        },
    ))
}
