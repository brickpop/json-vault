//! Suite 1 uses the same fixed profile as the legacy reader.
use super::*;
use argon2::{Algorithm, Argon2, Params, Version};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305,
    aead::{Aead, Payload},
};

pub(super) type Secret = Zeroizing<[u8; 32]>;

pub(super) fn fill(bytes: &mut [u8]) -> Result<()> {
    #[cfg(test)]
    if let Some(result) = trace::entropy(bytes) {
        return result;
    }
    getrandom::fill(bytes).map_err(|_| RandomUnavailable)
}
pub(super) fn random<const N: usize>() -> Result<String> {
    let mut bytes = [0; N];
    fill(&mut bytes)?;
    Ok(hex(bytes))
}
pub(super) fn decode<const N: usize>(s: &str) -> Result<[u8; N]> {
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
pub(super) fn derive(password: Zeroizing<String>, salt: &str) -> Result<Secret> {
    #[cfg(test)]
    trace::derived();
    let params = Params::new(65536, 3, 4, Some(32)).map_err(|_| Damaged)?;
    let mut key = Secret::default();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), &decode::<16>(salt)?, key.as_mut())
        .map_err(|_| Damaged)?;
    Ok(key)
}
pub(super) fn seal(key: &Secret, nonce: &str, data: &[u8], aad: &[u8]) -> Result<String> {
    let cipher = XChaCha20Poly1305::new((&**key).into());
    let encrypted = cipher
        .encrypt(&decode::<24>(nonce)?.into(), Payload { msg: data, aad })
        .map_err(|_| Damaged)?;
    Ok(B64.encode(encrypted))
}
pub(super) fn decrypt(
    key: &Secret,
    nonce: &str,
    data: &str,
    aad: &[u8],
) -> Result<Zeroizing<Vec<u8>>> {
    let cipher = XChaCha20Poly1305::new((&**key).into());
    let encrypted = B64.decode(data).map_err(|_| Damaged)?;
    cipher
        .decrypt(
            &decode::<24>(nonce)?.into(),
            Payload {
                msg: &encrypted,
                aad,
            },
        )
        .map(Zeroizing::new)
        .map_err(|_| Damaged)
}

pub(super) fn unlock(password: Zeroizing<String>, vault: &str, slot: &Slot) -> Result<Secret> {
    let derived = derive(password, &slot.2)?;
    let raw = decrypt(&derived, &slot.3, &slot.4, &wire::wrap_aad(vault, slot))
        .map_err(|_| UnlockFailed)?;
    drop(derived);
    require(raw.len() == 32)?;
    let mut key = Secret::default();
    key.copy_from_slice(&raw);
    Ok(key)
}
