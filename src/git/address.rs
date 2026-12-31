use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
#[cfg(not(target_arch = "wasm32"))]
use reqwest::Url;
#[cfg(target_arch = "wasm32")]
use url::Url;
use zeroize::Zeroizing;
/// A Git HTTPS repository and its HTTP Basic credentials. Never stored in the vault.
pub struct Remote {
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) cancelled: std::sync::atomic::AtomicBool,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) wake: tokio::sync::watch::Sender<bool>,
    pub(super) url: Url,
    pub(super) authorization: Zeroizing<String>,
}
impl Remote {
    /// Use HTTPS, or HTTP to literal `127.0.0.1` or `[::1]` for local development.
    /// Credentials, queries and fragments are not accepted in the URL.
    /// Uses the default user name `x-access-token`.
    pub fn new(url: &str, key: &str) -> Result<Self> {
        Self::with_user(url, None, key)
    }

    /// Like [Self::new], with an optional HTTP Basic user name. A supplied
    /// name must be 1–255 UTF-8 bytes without colons or control characters.
    /// The access key authenticates to the host and cannot decrypt a vault.
    pub fn with_user(url: &str, user: Option<&str>, key: &str) -> Result<Self> {
        let invalid = Io(io::ErrorKind::InvalidInput);
        let user = user.unwrap_or("x-access-token");
        if !(1..=255).contains(&user.len())
            || user.contains(':')
            || user.chars().any(char::is_control)
        {
            return Err(invalid);
        }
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
        let credentials = Zeroizing::new(format!("{user}:{key}"));
        let mut authorization =
            Zeroizing::new(String::with_capacity(6 + credentials.len().div_ceil(3) * 4));
        authorization.push_str("Basic ");
        STANDARD.encode_string(credentials.as_bytes(), &mut authorization);
        Ok(Self {
            url,
            authorization,
            #[cfg(not(target_arch = "wasm32"))]
            cancelled: false.into(),
            #[cfg(not(target_arch = "wasm32"))]
            wake: tokio::sync::watch::Sender::new(false),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const URL: &str = "https://git.example/worth.git";

    #[test]
    fn basic_user() {
        let default = Remote::new(URL, "fixture").unwrap();
        let implicit = Remote::with_user(URL, None, "fixture").unwrap();
        assert_eq!(*default.authorization, *implicit.authorization);
        for (remote, expected) in [
            (default, "x-access-token:fixture"),
            (
                Remote::with_user(URL, Some("zoë@example.org"), "a:b").unwrap(),
                "zoë@example.org:a:b",
            ),
        ] {
            let encoded = remote.authorization.strip_prefix("Basic ").unwrap();
            assert_eq!(STANDARD.decode(encoded).unwrap(), expected.as_bytes());
        }
    }

    #[test]
    fn user_limits() {
        let name = "é".repeat(127);
        Remote::with_user(URL, Some(&format!("{name}a")), "fixture").unwrap();
        for user in ["", "a:b", "a\n", "\u{85}", &format!("{name}é")] {
            assert!(matches!(
                Remote::with_user(URL, Some(user), "fixture"),
                Err(Io(io::ErrorKind::InvalidInput))
            ));
        }
        for address in ["https://user@host/repo", "http://host/repo"] {
            assert!(Remote::with_user(address, Some("ana"), "fixture").is_err());
        }
    }
}
