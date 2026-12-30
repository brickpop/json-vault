use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
#[cfg(not(target_arch = "wasm32"))]
use reqwest::Url;
#[cfg(target_arch = "wasm32")]
use url::Url;
use zeroize::Zeroizing;
/// A Git HTTPS repository and its HTTP Basic password. Never stored in the vault.
pub struct Remote {
    pub(super) url: Url,
    pub(super) authorization: Zeroizing<String>,
}
impl Remote {
    /// Use HTTPS, or HTTP to literal `127.0.0.1` or `[::1]` for local development.
    /// Credentials, queries and fragments are not accepted in the URL.
    pub fn new(url: &str, key: &str) -> Result<Self> {
        let invalid = Io(io::ErrorKind::InvalidInput);
        let (scheme, rest) = url.split_once("://").ok_or(invalid)?;
        let authority = rest.split('/').next().ok_or(invalid)?;
        if authority.is_empty()
            || authority.contains('@')
            || url.contains(['?', '#', '\\'])
            || url.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(invalid);
        }
        let url = Url::parse(url).map_err(|_| invalid)?;
        let host = url.host_str().ok_or(invalid)?;
        let local = matches!(host, "127.0.0.1" | "[::1]")
            && (authority == host
                || authority
                    .strip_prefix(host)
                    .is_some_and(|s| s.starts_with(':')));
        if !(scheme == "https" || scheme == "http" && local)
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(invalid);
        }
        let credentials = Zeroizing::new(format!("x-access-token:{key}"));
        let mut authorization =
            Zeroizing::new(String::with_capacity(6 + credentials.len().div_ceil(3) * 4));
        authorization.push_str("Basic ");
        STANDARD.encode_string(credentials.as_bytes(), &mut authorization);
        Ok(Self { url, authorization })
    }
}
