use super::*;
use argon2::{Algorithm, Argon2, Params, Version};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305,
    aead::{Aead, Payload},
};

pub(super) type Secret = Zeroizing<[u8; 32]>;

pub(super) fn fill(bytes: &mut [u8]) -> Result<()> {
    getrandom::fill(bytes).map_err(|_| Io(std::io::ErrorKind::Other))
}
pub(super) fn random<const N: usize>() -> Result<String> {
    let mut bytes = [0; N];
    fill(&mut bytes)?;
    Ok(hex(bytes))
}
pub(super) fn derive(password: &str, salt: &str) -> Result<Secret> {
    #[cfg(all(test, feature = "remote", not(target_arch = "wasm32")))]
    DERIVATIONS.set(DERIVATIONS.get() + 1);
    let params = Params::new(65536, 3, 4, Some(32)).map_err(|_| Damaged)?;
    let mut key = Secret::default();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), &decode::<16>(salt)?, key.as_mut())
        .map_err(|_| Damaged)?;
    Ok(key)
}
pub(super) fn seal(key: &Secret, data: &[u8], aad: &[u8]) -> Result<String> {
    let mut nonce = [0u8; 24];
    fill(&mut nonce)?;
    let cipher = XChaCha20Poly1305::new((&**key).into());
    let encrypted = cipher
        .encrypt(&nonce.into(), Payload { msg: data, aad })
        .map_err(|_| Damaged)?;
    Ok(B64.encode([nonce.as_slice(), &encrypted].concat()))
}

pub(super) fn unpack(data: &str) -> Result<Vec<u8>> {
    let raw = B64.decode(data).map_err(|_| Damaged)?;
    require(raw.len() >= 40)?;
    Ok(raw)
}
pub(super) fn decrypt(key: &Secret, raw: &[u8], aad: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    let (nonce, msg) = raw.split_first_chunk::<24>().ok_or(Damaged)?;
    XChaCha20Poly1305::new((&**key).into())
        .decrypt(nonce.into(), Payload { msg, aad })
        .map(Zeroizing::new)
        .map_err(|_| Damaged)
}
