//! Serve LSON DB vaults over Git smart HTTP.
//!
//! Dispatch Git hooks before parsing your own commands. Start Tokio only for serving.
//!
//! ```no_run
//! use std::path::Path;
//!
//! fn main() -> lsond::Result<()> {
//!     let args: Vec<_> = std::env::args().skip(1).collect();
//!     if let Some(result) = lsond::hook(&args) {
//!         return result;
//!     }
//!     tokio::runtime::Runtime::new()?.block_on(async {
//!         let server = lsond::Server::bind(
//!             Path::new("state"), "127.0.0.1:8080".parse()?, Path::new("/usr/bin/git"), None,
//!         ).await?;
//!         println!("{}", server.origin());
//!         server.run(hyper::HeaderMap::new(), |req, keys| async move {
//!             let status = match req.uri.path() {
//!                 "/private" => match keys.valid("family", &req.headers).await {
//!                     Ok(true) => 204,
//!                     Ok(false) => 401,
//!                     Err(_) => 503,
//!                 },
//!                 _ => 404,
//!             };
//!             hyper::Response::builder().status(status).body(bytes::Bytes::new()).unwrap()
//!         }).await
//!     })
//! }
//! ```
mod control;
mod hooks;
mod server;

use std::error::Error;
pub type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

pub use control::{
    SCHEMA_VERSION, add_vault, check_git, init, issue_key, list, revoke_key, set_origin,
};
pub use server::{DeviceKeys, Server};

/// Pass arguments without the executable name before parsing application commands.
/// A recognized hook must exit with its result, even if its arguments are invalid.
pub fn hook(args: &[String]) -> Option<Result<()>> {
    use std::path::Path;
    Some(match (args.first()?.as_str(), args) {
        ("hook-pre", [_, state, name, git, key_id]) => {
            hooks::pre_receive(Path::new(state), name, Path::new(git), key_id)
        }
        ("hook-update", [_, state, name, reference, old, new]) => {
            hooks::update(Path::new(state), name, reference, old, new)
        }
        ("hook-pre" | "hook-update", _) => Err("invalid hook arguments".into()),
        _ => return None,
    })
}
