//! Canonical, unauthenticated format 2 framing. No keys or tag verification.
use crate::{MANIFEST, SLOTS};
use Error::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Damaged,
    LimitExceeded,
    Unsupported,
}
type Result<T> = std::result::Result<T, Error>;
fn require(ok: bool) -> Result<()> {
    if ok { Ok(()) } else { Err(Damaged) }
}
fn bounded(size: usize, limit: usize) -> Result<()> {
    if size <= limit {
        Ok(())
    } else {
        Err(LimitExceeded)
    }
}

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

pub type Slot = (String, u32, String, String, String);
/// Use [`envelope()`] on untrusted bytes. Direct deserialization skips size and canonical checks.
pub type Envelope = (String, u32, String, String, String);

/// Use [`manifest()`] on untrusted bytes. Direct deserialization skips size and canonical checks.
// Declaration order is authenticated. Only document keys are sorted.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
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
pub fn ordinal(i: usize) -> String {
    format!("{i:032x}")
}
pub fn decode<const N: usize>(s: &str) -> Result<[u8; N]> {
    require(
        s.len() == 2 * N
            && s.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
    )?;
    let mut out = [0; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).map_err(|_| Damaged)?;
    }
    Ok(out)
}
pub fn envelope(raw: &[u8], slot: &str) -> Result<Envelope> {
    bounded(raw.len(), 1 << 20)?;
    let e: Envelope = parse(raw)?;
    if e.1 != 1 {
        return Err(Unsupported);
    }
    bounded(e.0.len(), 256)?;
    require(!e.0.is_empty())?;
    require(e.2 == slot)?;
    decode::<24>(&e.3)?;
    require(B64.decode(&e.4).map_err(|_| Damaged)?.len() >= 16)?;
    Ok(e)
}

pub fn manifest(raw: &[u8]) -> Result<Manifest> {
    bounded(raw.len(), MANIFEST)?;
    if raw.starts_with(b"{\"format\":1,") {
        return Err(Unsupported);
    }
    let m: Manifest = parse(raw)?;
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
    Ok(m)
}
