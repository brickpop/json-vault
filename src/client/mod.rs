//! Private portable format 2 proof. The caller supplies independent identity,
//! schema, parent evidence and per-export authorization of public row IDs.
mod assemble;
#[cfg(test)]
mod controls;
mod crypto;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod trace;
mod wire;

use crate::{
    Database, DbSchema, Limits, Revision, Shared, Snapshot, State, View,
    bytes::{MANIFEST, MemoryFiles, SLOTS},
    serialization::{self, hex},
    validation::MIB,
};
use Failure::*;
use crypto::{Secret, fill};
use std::sync::Arc;
use wire::{Manifest, Slot};
use zeroize::Zeroizing;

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
    Stale,
    DisclosureDenied,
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

#[derive(Clone, Copy)]
pub(crate) enum Parent {
    Genesis,
    Evidence([u8; 32]),
}
impl Parent {
    fn ids(self) -> Vec<String> {
        match self {
            Self::Genesis => vec![],
            Self::Evidence(id) => vec![hex(id)],
        }
    }
}

pub(crate) struct Candidate(MemoryFiles);
#[cfg_attr(not(test), allow(dead_code, reason = "private trial entry point"))]
impl Candidate {
    pub(crate) fn files(&self) -> &MemoryFiles {
        &self.0
    }
}

struct Keys {
    vault: [u8; 16],
    slot: Slot,
    key: Secret,
}
pub(crate) struct Genesis(Keys);
#[cfg_attr(not(test), allow(dead_code, reason = "private trial entry point"))]
impl Genesis {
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
        Ok(Self(Keys { vault, slot, key }))
    }
    pub(crate) fn id(&self) -> [u8; 16] {
        self.0.vault
    }
    pub(crate) fn encode(
        self,
        view: &View,
        approve: impl Fn(&str, &str) -> bool,
    ) -> Result<Candidate> {
        assemble::encode(&self.0, &view.0, None, Parent::Genesis, approve)
    }
}

pub(crate) struct VerifiedBase {
    keys: Keys,
    live: Arc<Shared>,
    saved: Snapshot,
    manifest: Manifest,
    files: MemoryFiles,
}
#[cfg_attr(not(test), allow(dead_code, reason = "private trial entry point"))]
impl VerifiedBase {
    pub(crate) fn encode(
        &self,
        expected: Revision,
        parent: [u8; 32],
        approve: impl Fn(&str, &str) -> bool,
    ) -> Result<Option<Candidate>> {
        let pinned = self.live.snapshot();
        if pinned.revision != expected {
            return Err(Stale);
        }
        if serialization::binding(&pinned) != self.manifest.binding {
            return Err(Binding);
        }
        if assemble::equal(&pinned, &self.saved) {
            return Ok(None);
        }
        assemble::encode(
            &self.keys,
            &pinned,
            Some(self),
            Parent::Evidence(parent),
            approve,
        )
        .map(Some)
    }
}

#[cfg_attr(not(test), allow(dead_code, reason = "private trial entry point"))]
pub(crate) fn open(
    vault: [u8; 16],
    password: String,
    schema: DbSchema,
    limits: Limits,
    parent: Parent,
    files: &MemoryFiles,
) -> Result<(Database, VerifiedBase)> {
    let password = Zeroizing::new(password);
    limits.validate()?;
    credential(&password)?;
    let mut state = State::start(schema, limits, 0)?;
    let mut manifest = wire::inspect(files, limits.rows)?;
    if manifest.vault != hex(vault)
        || manifest.schema != state.version
        || manifest.binding != serialization::binding(&state)
    {
        return Err(Binding);
    }
    let key = crypto::unlock(password, &manifest.vault, &manifest.slots[0])?;
    manifest.verify(&key, parent, files)?;
    let slot = &manifest.slots[0];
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
            #[cfg(test)]
            trace::decrypted();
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
    let db = Database::finish(state)?;
    let base = VerifiedBase {
        keys: Keys {
            vault,
            slot: slot.clone(),
            key,
        },
        live: db.0.clone(),
        saved: db.0.base.clone(),
        manifest,
        files: MemoryFiles {
            manifest: files.manifest.clone(),
            blobs: files.blobs.clone(),
        },
    };
    Ok((db, base))
}
