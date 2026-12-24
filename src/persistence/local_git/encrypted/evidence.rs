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
    /// Observed identity. Compare with independent evidence before trusting it.
    pub fn vault_id(&self) -> [u8; 16] {
        client::decode_vault(&self.head.repository).expect("validated vault identifier")
    }

    /// Sensitive baseline metadata for independent retention.
    pub fn to_bytes(&self) -> Vec<u8> {
        let h = &self.head;
        format!(
            "jv-head-1\0{}\0{}\0{}\0{}\0{}\0{}",
            Profile::Encrypted.label(),
            h.name,
            h.repository,
            h.binding,
            h.commit,
            self.slot
        )
        .into_bytes()
    }

    /// Parse the record strictly. Syntax alone cannot establish provenance.
    pub fn from_bytes(raw: &[u8]) -> Checked<Self> {
        if raw.len() > 1024 {
            return Err(E::InvalidInput);
        }
        let mut fields = raw.split(|&b| b == 0);
        let mut next = || fields.next().ok_or(E::InvalidInput);
        if next()? != b"jv-head-1" || next()? != Profile::Encrypted.label().as_bytes() {
            return Err(E::InvalidInput);
        }
        let name = std::str::from_utf8(next()?).map_err(|_| E::InvalidInput)?;
        engine::basename(name)?;
        let checked = |bytes, n| {
            graph::hex(bytes, n)
                .map(str::to_owned)
                .map_err(|_| E::InvalidInput)
        };
        let repository = checked(next()?, 32)?;
        let binding = checked(next()?, 64)?;
        let commit = graph::id(next()?).map_err(|_| E::InvalidInput)?;
        let slot = checked(next()?, 64)?;
        if fields.next().is_some() {
            return Err(E::InvalidInput);
        }
        Ok(Self {
            head: Head {
                name: name.into(),
                repository,
                binding,
                commit,
            },
            slot,
        })
    }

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
        engine::basename(name)?;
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

#[test]
fn head_vector_and_strict_decoding() {
    let fields = [
        "jv-head-1",
        "jv-encrypted-2",
        "library.git",
        "000102030405060708090a0b0c0d0e0f",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
    ];
    let bytes = fields.join("\0").into_bytes();
    let h = EncryptedHead::from_bytes(&bytes).unwrap();
    assert_eq!(
        h.vault_id(),
        [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]
    );
    assert_eq!(h.head.name, fields[2]);
    assert_eq!(h.head.binding, fields[4]);
    assert_eq!(h.head.commit.to_string(), fields[5]);
    assert_eq!(h.slot, fields[6]);
    assert!(h.to_bytes() == bytes);
    assert_eq!(format!("{h:?}"), "Encrypted(..)");
    for n in 0..bytes.len() {
        assert_eq!(EncryptedHead::from_bytes(&bytes[..n]), Err(E::InvalidInput));
    }
    for (i, bad) in [
        (0, "jv-receipt-1"),
        (1, "jv-plain-1"),
        (2, "../vault"),
        (2, ""),
        (3, "00"),
        (4, "ff"),
        (5, "ff"),
        (6, "ff"),
    ] {
        let mut f = fields;
        f[i] = bad;
        assert_eq!(
            EncryptedHead::from_bytes(f.join("\0").as_bytes()),
            Err(E::InvalidInput)
        );
    }
    for i in 3..=6 {
        let mut f = fields;
        let upper = f[i].to_uppercase();
        f[i] = &upper;
        assert_eq!(
            EncryptedHead::from_bytes(f.join("\0").as_bytes()),
            Err(E::InvalidInput)
        );
    }
    for bad in [
        vec![0; 1025],
        [bytes.as_slice(), b"\0"].concat(),
        [bytes.as_slice(), b"\0extra"].concat(),
    ] {
        assert_eq!(EncryptedHead::from_bytes(&bad), Err(E::InvalidInput));
    }
    assert_eq!(Receipt::from_bytes(&bytes), Err(InvalidInput));
    assert_eq!(EncryptedReceipt::from_bytes(&bytes), Err(E::InvalidInput));
}
