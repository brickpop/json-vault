use super::*;
pub(super) use framing::{Envelope, Manifest, Slot, ordinal};
use json_vault_storage::framing;
use serde::Serialize;
use sha2::{Digest, Sha256};

fn json(v: &impl Serialize) -> Vec<u8> {
    serde_json::to_vec(v).expect("fixed wire fields")
}
pub(super) fn line(v: &impl Serialize) -> Vec<u8> {
    let mut raw = json(v);
    raw.push(b'\n');
    raw
}
impl From<framing::Error> for Failure {
    fn from(error: framing::Error) -> Self {
        match error {
            framing::Error::LimitExceeded => LimitExceeded,
            framing::Error::Unsupported => Unsupported,
            framing::Error::Damaged => Damaged,
        }
    }
}

pub(super) fn digest(data: &[u8]) -> String {
    hex(fingerprint(data))
}
pub(super) fn fingerprint(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}
pub(super) fn lines(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    data.split_inclusive(|&b| b == b'\n')
}
pub(super) fn wrap_aad(vault: &str, slot: &Slot) -> Vec<u8> {
    json(&("wrap", 2, vault, 1, &slot.0, slot.1, &slot.2))
}

pub(super) trait Authenticate {
    fn row_aad(&self, i: usize, id: &str) -> Vec<u8>;
    fn tag_aad(&self) -> Vec<u8>;
    fn sign(&mut self, key: &Secret) -> Result<()>;
    fn verify(&mut self, key: &Secret, parent: Parent, files: &MemoryFiles) -> Result<()>;
}
impl Authenticate for Manifest {
    fn row_aad(&self, i: usize, id: &str) -> Vec<u8> {
        json(&(
            "row",
            self.format,
            &self.vault,
            self.suite,
            self.schema,
            ordinal(i),
            id,
            1,
            &self.slots[0].0,
        ))
    }
    fn tag_aad(&self) -> Vec<u8> {
        debug_assert!(self.tag.is_none());
        json(&("manifest", self))
    }
    fn sign(&mut self, key: &Secret) -> Result<()> {
        self.tag = None;
        self.nonce = crypto::random::<24>()?;
        self.tag = Some(crypto::seal(key, &self.nonce, &[], &self.tag_aad())?);
        Ok(())
    }
    fn verify(&mut self, key: &Secret, parent: Parent, files: &MemoryFiles) -> Result<()> {
        let tag = self.tag.take().ok_or(Damaged)?;
        require(crypto::decrypt(key, &self.nonce, &tag, &self.tag_aad())?.is_empty())?;
        self.tag = Some(tag);
        require(self.parents == parent.ids() && self.files.len() == files.blobs.len())?;
        for ((_, hash), file) in self.files.iter().zip(&files.blobs) {
            require(*hash == digest(file))?;
        }
        Ok(())
    }
}

pub(super) fn envelope(raw: &[u8], slot: &str) -> Result<Envelope> {
    Ok(framing::envelope(raw, slot)?)
}
pub(super) fn inspect(files: &MemoryFiles, rows: usize) -> Result<Manifest> {
    bounded(files.manifest.len(), MANIFEST)?;
    bounded(files.blobs.len(), SLOTS)?;
    let m = framing::manifest(&files.manifest)?;
    let mut total = 0;
    let mut count = 0;
    for file in &files.blobs {
        crate::validation::charge(&mut total, file.len(), 64 * MIB)?;
        for raw in lines(file) {
            crate::validation::charge(&mut count, 1, rows.min(100_000))?;
            envelope(raw, &m.slots[0].0)?;
        }
    }
    Ok(m)
}
