use super::*;

#[derive(Clone, Eq, PartialEq)]
pub struct EncryptedHead {
    pub(super) head: Head,
    pub(super) slot: String,
}

/// Retain independently before publication. This metadata cannot prove dispatch.
#[derive(Clone, Eq, PartialEq)]
pub struct EncryptedReceipt {
    pub(super) inner: Receipt,
    pub(super) slot: String,
}

impl EncryptedHead {
    pub(super) fn check(&self, name: &str, vault: [u8; 16], schema: &DbSchema) -> Checked<()> {
        if self.head.name != name
            || self.head.repository != hex(vault)
            || self.head.binding
                != crate::serialization::fingerprint(schema._version, schema.models.iter())
        {
            return Err(E::Binding);
        }
        Ok(())
    }
}

impl EncryptedReceipt {
    pub fn target(&self) -> EncryptedHead {
        EncryptedHead {
            head: self.inner.target(),
            slot: self.slot.clone(),
        }
    }
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = self.inner.encode(Profile::Encrypted);
        bytes.push(0);
        bytes.extend_from_slice(self.slot.as_bytes());
        bytes
    }
    pub fn from_bytes(raw: &[u8]) -> Checked<Self> {
        if raw.len() > 1024 {
            return Err(E::InvalidInput);
        }
        let mut parts = raw.rsplitn(2, |&b| b == 0);
        let slot =
            graph::hex(parts.next().ok_or(E::InvalidInput)?, 64).map_err(|_| E::InvalidInput)?;
        let inner = Receipt::decode(parts.next().ok_or(E::InvalidInput)?, Profile::Encrypted)?;
        Ok(Self {
            inner,
            slot: slot.into(),
        })
    }
    /// Compare to the supervisor's independent inputs before authorizing a worker.
    pub fn check_origin(
        &self,
        name: &str,
        vault: [u8; 16],
        schema: &DbSchema,
        prior: Option<&EncryptedHead>,
    ) -> Checked<()> {
        files::basename(name)?;
        self.target().check(name, vault, schema)?;
        if let Some(head) = prior {
            head.check(name, vault, schema)?;
            if self.slot != head.slot {
                return Err(E::Binding);
            }
        }
        if self.inner.parent != prior.map(|h| h.head.commit) {
            return Err(E::Binding);
        }
        Ok(())
    }
}
