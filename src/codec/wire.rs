use super::*;
pub(super) use framing::{Envelope, Manifest, Slot, ordinal};

use serde::Serialize;
use sha2::{Digest, Sha256};

use framing::json;
pub(super) fn line(v: &impl Serialize) -> Vec<u8> {
    let mut raw = json(v);
    raw.push(b'\n');
    raw
}
pub(super) fn digest(data: &[u8]) -> String {
    hex(Sha256::digest(data))
}
pub(super) fn lines(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    data.split_inclusive(|&b| b == b'\n')
}
pub(super) fn wrap_aad(vault: &str, slot: &Slot) -> Vec<u8> {
    json(&("wrap", 2, vault, 1, &slot.0, slot.1, &slot.2))
}

impl Manifest {
    pub(super) fn row_aad(&self, i: usize, id: &str) -> Vec<u8> {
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
    pub(super) fn sign(&mut self, key: &Secret) -> Result<()> {
        self.tag = None;
        self.nonce = crypto::random::<24>()?;
        self.tag = Some(crypto::seal(key, &self.nonce, &[], &self.tag_aad())?);
        Ok(())
    }
    pub(super) fn verify(
        &mut self,
        key: &Secret,
        parent: Option<[u8; 32]>,
        files: &Image,
    ) -> Result<()> {
        let tag = self.tag.take().ok_or(Damaged)?;
        require(crypto::decrypt(key, &self.nonce, &tag, &self.tag_aad())?.is_empty())?;
        self.tag = Some(tag);
        require(
            self.parents.iter().eq(parent.map(hex).iter()) && self.files.len() == files.blobs.len(),
        )?;
        for ((_, hash), file) in self.files.iter().zip(&files.blobs) {
            require(*hash == digest(file))?;
        }
        Ok(())
    }
}

pub(super) fn inspect(files: &Image, rows: usize) -> Result<Manifest> {
    bounded(files.blobs.len(), SLOTS)?;
    let m = framing::manifest(&files.manifest)?;
    let mut total = 0;
    let mut count = 0;
    for file in &files.blobs {
        crate::validation::charge(&mut total, file.len(), 64 * MIB)?;
        for raw in lines(file) {
            crate::validation::charge(&mut count, 1, rows.min(100_000))?;
            framing::envelope(raw, &m.slots[0].0)?;
        }
    }
    Ok(m)
}
