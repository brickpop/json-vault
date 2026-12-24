use super::*;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use crypto::decode;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};

pub(super) type Slot = (String, u32, String, String, String);
pub(super) type Envelope = (String, u32, String, String, String);

// Declaration order is authenticated. Only document keys are sorted.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    pub format: u32,
    pub vault: String,
    pub schema: u32,
    pub binding: String,
    pub suite: u32,
    #[serde(deserialize_with = "limited::<_, _, 1>")]
    pub parents: Vec<String>,
    pub slots: [Slot; 1],
    #[serde(deserialize_with = "limited::<_, _, SLOTS>")]
    pub files: Vec<(String, String)>,
    pub nonce: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
}

// Serde adds a source location to custom errors. Only this visitor can emit
// this prefix. Never expose parser diagnostics to the caller.
const TOO_MANY: &str = "descriptor count exceeded";

fn limited<'de, D, T, const MAX: usize>(d: D) -> std::result::Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    use serde::de::{Error, SeqAccess, Visitor};
    struct List<T, const N: usize>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>, const N: usize> Visitor<'de> for List<T, N> {
        type Value = Vec<T>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            write!(f, "at most {N} entries")
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<Vec<T>, A::Error> {
            let mut items = Vec::new();
            while items.len() < N {
                let Some(item) = seq.next_element()? else {
                    return Ok(items);
                };
                items.push(item);
            }
            // Detect another element without reading its contents.
            struct Excess<const N: usize>;
            impl<'de, const N: usize> Deserialize<'de> for Excess<N> {
                fn deserialize<D: serde::Deserializer<'de>>(
                    _: D,
                ) -> std::result::Result<Self, D::Error> {
                    Err(D::Error::custom(if N == SLOTS {
                        TOO_MANY
                    } else {
                        "extra parent"
                    }))
                }
            }
            seq.next_element::<Excess<N>>()?;
            Ok(items)
        }
    }
    d.deserialize_seq(List::<T, MAX>(std::marker::PhantomData))
}

fn json(v: &impl Serialize) -> Vec<u8> {
    serde_json::to_vec(v).expect("fixed wire fields")
}
pub(super) fn line(v: &impl Serialize) -> Vec<u8> {
    let mut raw = json(v);
    raw.push(b'\n');
    raw
}
fn parse<T: DeserializeOwned + Serialize>(raw: &[u8]) -> Result<T> {
    let bytes = raw.strip_suffix(b"\n").ok_or(Damaged)?;
    let v = serde_json::from_slice(bytes).map_err(|e| {
        if e.to_string().starts_with(TOO_MANY) {
            LimitExceeded
        } else {
            Damaged
        }
    })?;
    require(json(&v) == bytes)?;
    Ok(v)
}
pub(super) fn ordinal(i: usize) -> String {
    format!("{i:032x}")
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
        parent: Parent,
        files: &MemoryFiles,
    ) -> Result<()> {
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
    bounded(raw.len(), MIB)?;
    let e: Envelope = parse(raw)?;
    if e.1 != 1 {
        return Err(Unsupported);
    }
    crate::check_id(&e.0)?;
    require(e.2 == slot)?;
    decode::<24>(&e.3)?;
    require(B64.decode(&e.4).map_err(|_| Damaged)?.len() >= 16)?;
    Ok(e)
}

pub(super) fn inspect(files: &MemoryFiles, rows: usize) -> Result<Manifest> {
    bounded(files.manifest.len(), MANIFEST)?;
    bounded(files.blobs.len(), SLOTS)?;
    if files.manifest.starts_with(b"{\"format\":1,") {
        return Err(Unsupported);
    }
    let m: Manifest = parse(&files.manifest)?;
    if m.format != 2 || m.suite != 1 || m.slots[0].1 != 1 {
        return Err(Unsupported);
    }
    decode::<16>(&m.vault)?;
    decode::<32>(&m.binding)?;
    decode::<24>(&m.nonce)?;
    let tag = m.tag.as_ref().ok_or(Damaged)?;
    require(tag.len() == 22 && B64.decode(tag).map_err(|_| Damaged)?.len() == 16)?;
    for parent in &m.parents {
        decode::<32>(parent)?;
    }
    let slot = &m.slots[0];
    decode::<16>(&slot.0)?;
    decode::<16>(&slot.2)?;
    decode::<24>(&slot.3)?;
    require(slot.4.len() == 64 && B64.decode(&slot.4).map_err(|_| Damaged)?.len() == 48)?;
    for (i, (name, hash)) in m.files.iter().enumerate() {
        require(*name == ordinal(i))?;
        decode::<32>(hash)?;
    }
    let mut total = 0;
    let mut count = 0;
    for file in &files.blobs {
        crate::validation::charge(&mut total, file.len(), 64 * MIB)?;
        for raw in lines(file) {
            crate::validation::charge(&mut count, 1, rows.min(100_000))?;
            envelope(raw, &slot.0)?;
        }
    }
    Ok(m)
}
