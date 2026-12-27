//! Private portable format 2 proof. The caller supplies independent identity,
//! schema, parent evidence and per-export authorization of public row IDs.
mod assemble;
#[cfg(target_os = "linux")]
pub(crate) use assemble::equal;
#[cfg(test)]
mod controls;
mod crypto;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) mod trace;
mod wire;

use crate::{
    Database, DbSchema, Limits, Revision, Shared, Snapshot, State, View,
    bytes::{MANIFEST, MemoryFiles, SLOTS},
    serialization::{self, hex},
    validation::MIB,
};
use Failure::*;
#[cfg(all(
    feature = "local-git",
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
pub(crate) fn decode_vault(value: &str) -> Result<[u8; 16]> {
    crypto::decode(value)
}
use crypto::{Secret, fill};
use std::sync::Arc;
use wire::{Authenticate, Manifest, Slot};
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
pub(crate) fn credential(value: &str) -> Result<()> {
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
        self.encode_snapshot(&pinned, parent, approve)
    }
    #[cfg(target_os = "linux")]
    pub(crate) fn encode_view(
        &self,
        view: &View,
        parent: [u8; 32],
        approve: impl Fn(&str, &str) -> bool,
    ) -> Result<Option<Candidate>> {
        if !Arc::ptr_eq(&view.0.origin, &self.saved.origin) {
            return Err(Binding);
        }
        self.encode_snapshot(&view.0, parent, approve)
    }
    fn encode_snapshot(
        &self,
        pinned: &Snapshot,
        parent: [u8; 32],
        approve: impl Fn(&str, &str) -> bool,
    ) -> Result<Option<Candidate>> {
        if serialization::binding(pinned) != self.manifest.binding {
            return Err(Binding);
        }
        if assemble::equal(pinned, &self.saved) {
            return Ok(None);
        }
        assemble::encode(
            &self.keys,
            pinned,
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
    authenticate(
        vault,
        Zeroizing::new(password),
        schema,
        limits,
        Source {
            parent,
            files,
            repository: None,
        },
        None,
    )
    .map(Authenticated::into_open)
}

fn slot_digest(slot: &Slot) -> String {
    wire::digest(&serde_json::to_vec(slot).expect("fixed public slot"))
}

#[cfg(any(
    target_os = "linux",
    all(feature = "local-git", any(target_os = "macos", target_os = "windows"))
))]
impl Genesis {
    pub(crate) fn slot_digest(&self) -> String {
        slot_digest(&self.0.slot)
    }
}
#[cfg(any(
    target_os = "linux",
    all(feature = "local-git", any(target_os = "macos", target_os = "windows"))
))]
impl Candidate {
    pub(crate) fn into_files(self) -> MemoryFiles {
        self.0
    }
}

pub(crate) struct Source<'a> {
    pub(crate) parent: Parent,
    pub(crate) files: &'a MemoryFiles,
    pub(crate) repository: Option<&'a str>,
}

pub(crate) struct Authenticated<'a> {
    db: Database,
    key: Secret,
    manifest: Manifest,
    vault: [u8; 16],
    files: &'a MemoryFiles,
}

pub(crate) fn authenticate<'a>(
    vault: [u8; 16],
    password: Zeroizing<String>,
    schema: DbSchema,
    limits: Limits,
    source: Source<'a>,
    expected_slot: Option<&str>,
) -> Result<Authenticated<'a>> {
    limits.validate()?;
    credential(&password)?;
    let (state, manifest) = inspect(vault, schema, limits, &source)?;
    let files = source.files;
    if expected_slot.is_some_and(|expected| expected != slot_digest(&manifest.slots[0])) {
        return Err(Binding);
    }
    let key = crypto::unlock(password, &manifest.vault, &manifest.slots[0])?;
    let (db, manifest) = verify(state, manifest, &key, source.parent, files)?;
    Ok(Authenticated {
        db,
        key,
        manifest,
        vault,
        files,
    })
}

impl Authenticated<'_> {
    #[cfg(target_os = "linux")]
    pub(crate) fn into_view(self) -> View {
        self.db.view()
    }
    #[cfg(all(
        feature = "local-git",
        any(target_os = "linux", target_os = "macos", target_os = "windows")
    ))]
    pub(crate) fn into_preview(self) -> (View, String, String) {
        drop(self.key);
        (
            self.db.view(),
            self.manifest.binding,
            slot_digest(&self.manifest.slots[0]),
        )
    }
    pub(crate) fn into_open(self) -> (Database, VerifiedBase) {
        let Self {
            db,
            key,
            manifest,
            vault,
            files,
        } = self;
        #[cfg(test)]
        trace::base_created();
        let slot = &manifest.slots[0];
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
        (db, base)
    }
}
fn inspect(
    vault: [u8; 16],
    schema: DbSchema,
    limits: Limits,
    source: &Source<'_>,
) -> Result<(State, Manifest)> {
    let state = State::start(schema, limits, 0)?;
    let manifest = wire::inspect(source.files, limits.rows)?;
    if source.repository.is_some_and(|id| id != manifest.vault)
        || manifest.vault != hex(vault)
        || manifest.schema != state.version
        || manifest.binding != serialization::binding(&state)
    {
        return Err(Binding);
    }
    Ok((state, manifest))
}

fn verify(
    mut state: State,
    mut manifest: Manifest,
    key: &Secret,
    parent: Parent,
    files: &MemoryFiles,
) -> Result<(Database, Manifest)> {
    manifest.verify(key, parent, files)?;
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
            let payload = crypto::decrypt(key, &nonce, &data, &manifest.row_aad(i, &id))?;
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
    Ok((Database::finish(state)?, manifest))
}

#[cfg(any(
    test,
    all(
        feature = "local-git",
        any(target_os = "linux", target_os = "macos", target_os = "windows")
    )
))]
impl VerifiedBase {
    pub(crate) fn verify_current(&self, source: Source<'_>) -> Result<()> {
        let (state, m) = inspect(
            self.keys.vault,
            self.saved.schema(),
            self.saved.limits,
            &source,
        )?;
        if m.slots[0] != self.keys.slot {
            return Err(Binding);
        }
        verify(state, m, &self.keys.key, source.parent, source.files)?;
        Ok(())
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn fingerprint(bytes: &[u8]) -> [u8; 32] {
    wire::fingerprint(bytes)
}
