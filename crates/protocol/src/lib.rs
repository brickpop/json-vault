//! Version 1 messages for an existing encrypted format 2 vault.
//! Framing does not authenticate a device, a revision or a package.
use Error::*;
use json_vault_storage::{MANIFEST, SLOTS};
use sha2::{Digest, Sha256};

#[cfg(test)]
mod tests;

pub type Hash = [u8; 32];
type Result<T> = std::result::Result<T, Error>;
const MAX_REQUEST: usize = 80 << 20;
const MAX_CHANGES: usize = 200_000;
const HEADER: &[u8; 6] = b"JVSV\x01\x02";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Denied,
    Busy,
    Conflict,
    Closed,
    Mismatch,
    Invalid,
    Limit,
    Unknown,
    Damaged,
    Unsupported,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Binding {
    pub service: [u8; 16],
    pub installation: [u8; 16],
    pub vault: [u8; 16],
}
#[derive(Clone, Eq, PartialEq)]
pub struct Package {
    pub manifest: Vec<u8>,
    pub files: Vec<Vec<u8>>,
}
#[derive(Clone, Eq, PartialEq)]
pub enum Proof {
    Git { attempt: [u8; 16] },
    Opaque,
}
#[derive(Clone, Eq, PartialEq)]
pub struct Head {
    pub revision: Vec<u8>,
    pub parent: Option<Hash>,
    pub successor: Hash,
    pub fingerprint: Hash,
    pub proof: Proof,
}
#[derive(Clone, Eq, PartialEq)]
pub struct Snapshot {
    pub head: Head,
    pub package: Package,
}
#[derive(Clone, Eq, PartialEq)]
pub struct Change {
    pub collection: u32,
    pub id: String,
    pub line: Option<Vec<u8>>,
}
#[derive(Clone, Eq, PartialEq)]
pub struct Save {
    pub binding: Binding,
    pub expected: Vec<u8>,
    pub attempt: [u8; 16],
    pub parent: Hash,
    pub manifest: Vec<u8>,
    pub changes: Vec<Change>,
    pub fingerprint: Hash,
}
#[derive(Clone, Eq, PartialEq)]
pub struct Evidence {
    pub binding: Binding,
    pub expected: Vec<u8>,
    pub attempt: [u8; 16],
    pub digest: Hash,
}
#[derive(Clone, Eq, PartialEq)]
pub enum Outcome {
    Accepted(Head),
    Refused(Error),
}

macro_rules! redacted {
    ($($name:ident),*) => {$(
        impl std::fmt::Debug for $name {
            fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result {
                f.write_str(concat!(stringify!($name),"(..)"))
            }
        }
    )*};
}
redacted!(
    Binding, Package, Proof, Head, Snapshot, Change, Save, Evidence, Outcome
);

impl Package {
    /// Hash the complete package, including empty files, in manifest order.
    /// Callers must validate the package limits separately.
    pub fn fingerprint(&self) -> Hash {
        let mut h = Sha256::new();
        h.update(b"JVPK\x01\x02");
        h.update((self.manifest.len() as u32).to_be_bytes());
        h.update(&self.manifest);
        h.update((self.files.len() as u32).to_be_bytes());
        for file in &self.files {
            h.update((file.len() as u32).to_be_bytes());
            h.update(file);
        }
        h.finalize().into()
    }
}

fn bound(n: usize, max: usize) -> Result<()> {
    if n > max {
        Err(Limit)
    } else if n == 0 {
        Err(Invalid)
    } else {
        Ok(())
    }
}

struct Input<'a>(&'a [u8]);
impl<'a> Input<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        self.0.split_off(..n).ok_or(Invalid)
    }
    fn fixed<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?.try_into().map_err(|_| Invalid)
    }
    fn number(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.fixed()?))
    }
    fn field(&mut self, max: usize) -> Result<&'a [u8]> {
        let n = self.number()? as usize;
        bound(n, max)?;
        self.take(n)
    }
}

impl Save {
    fn validate(&self) -> Result<usize> {
        bound(self.expected.len(), 1024)?;
        bound(self.manifest.len(), MANIFEST)?;
        bound(self.changes.len(), MAX_CHANGES)?;
        let mut n = 6 + 48 + 4 + self.expected.len() + 16 + 32 + 4 + self.manifest.len() + 4 + 32;
        let mut last = None;
        for change in &self.changes {
            let key = (change.collection, &change.id);
            if change.collection as usize >= SLOTS || last.is_some_and(|prev| prev >= key) {
                return Err(Invalid);
            }
            last = Some(key);
            bound(change.id.len(), 256)?;
            n += 9 + change.id.len();
            if let Some(line) = &change.line {
                bound(line.len(), 1 << 20)?;
                n += 4 + line.len();
            }
            // Each step adds at most one bounded line to a bounded prefix.
            bound(n, MAX_REQUEST)?;
        }
        Ok(n)
    }
    pub fn encode(&self) -> Result<Vec<u8>> {
        fn field(out: &mut Vec<u8>, v: &[u8]) {
            out.extend((v.len() as u32).to_be_bytes());
            out.extend_from_slice(v);
        }
        let mut out = Vec::with_capacity(self.validate()?);
        out.extend(HEADER);
        out.extend(self.binding.service);
        out.extend(self.binding.installation);
        out.extend(self.binding.vault);
        field(&mut out, &self.expected);
        out.extend(self.attempt);
        out.extend(self.parent);
        field(&mut out, &self.manifest);
        out.extend((self.changes.len() as u32).to_be_bytes());
        for c in &self.changes {
            out.extend(c.collection.to_be_bytes());
            field(&mut out, c.id.as_bytes());
            out.push(u8::from(c.line.is_some()));
            if let Some(v) = &c.line {
                field(&mut out, v);
            }
        }
        out.extend(self.fingerprint);
        Ok(out)
    }
    pub fn decode(raw: &[u8]) -> Result<Self> {
        bound(raw.len(), MAX_REQUEST)?;
        let mut input = Input(raw);
        if input.take(HEADER.len())? != HEADER {
            return Err(Unsupported);
        }
        let binding = Binding {
            service: input.fixed()?,
            installation: input.fixed()?,
            vault: input.fixed()?,
        };
        let expected = input.field(1024)?.to_vec();
        let attempt = input.fixed()?;
        let parent = input.fixed()?;
        let manifest = input.field(MANIFEST)?.to_vec();
        let count = input.number()? as usize;
        bound(count, MAX_CHANGES)?;
        let mut changes = Vec::new();
        for _ in 0..count {
            let collection = input.number()?;
            let id = str::from_utf8(input.field(256)?)
                .map_err(|_| Invalid)?
                .to_owned();
            let line = match input.fixed()? {
                [0] => None,
                [1] => Some(input.field(1 << 20)?.to_vec()),
                _ => return Err(Invalid),
            };
            changes.push(Change {
                collection,
                id,
                line,
            });
        }
        let fingerprint = input.fixed()?;
        if !input.0.is_empty() {
            return Err(Invalid);
        }
        let save = Self {
            binding,
            expected,
            attempt,
            parent,
            manifest,
            changes,
            fingerprint,
        };
        save.validate()?;
        Ok(save)
    }
    pub fn evidence(&self) -> Result<Evidence> {
        let digest = Sha256::digest(self.encode()?).into();
        Ok(Evidence {
            binding: self.binding,
            expected: self.expected.clone(),
            attempt: self.attempt,
            digest,
        })
    }
}
