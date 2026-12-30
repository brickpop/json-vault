mod control;
mod hooks;
mod server;

use std::{error::Error, path::Path};
type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

fn usage() -> ! {
    eprintln!(
        "lsond version | init STATE | add-vault STATE NAME [sha256|sha1] [GIT] | issue-key STATE NAME LABEL | revoke-key STATE KEY_ID | add-origin STATE NAME ORIGIN | remove-origin STATE NAME ORIGIN | list STATE | serve STATE [ADDRESS] [GIT]"
    );
    std::process::exit(2)
}

fn main() {
    if let Err(error) = run() {
        eprintln!("lsond: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = args.first().map(String::as_str).unwrap_or_default();
    match (command, args.as_slice()) {
        ("version", [_]) => {
            println!(
                "lsond {} (control schema {})",
                env!("CARGO_PKG_VERSION"),
                control::SCHEMA_VERSION
            );
            Ok(())
        }
        ("init", [_, state]) => control::init(Path::new(state)),
        ("add-vault", [_, state, name]) => {
            control::add_vault(Path::new(state), name, "sha256", Path::new("/usr/bin/git"))
        }
        ("add-vault", [_, state, name, format]) => {
            control::add_vault(Path::new(state), name, format, Path::new("/usr/bin/git"))
        }
        ("add-vault", [_, state, name, format, git]) => {
            control::add_vault(Path::new(state), name, format, Path::new(git))
        }
        ("issue-key", [_, state, name, label]) => control::issue_key(Path::new(state), name, label),
        ("revoke-key", [_, state, id]) => control::revoke_key(Path::new(state), id),
        ("add-origin", [_, state, name, origin]) => {
            control::set_origin(Path::new(state), name, origin, true)
        }
        ("remove-origin", [_, state, name, origin]) => {
            control::set_origin(Path::new(state), name, origin, false)
        }
        ("list", [_, state]) => control::list(Path::new(state)),
        ("serve", [_, state]) => server::serve(
            Path::new(state),
            "127.0.0.1:8080",
            Path::new("/usr/bin/git"),
        ),
        ("serve", [_, state, address]) => {
            server::serve(Path::new(state), address, Path::new("/usr/bin/git"))
        }
        ("serve", [_, state, address, git]) => {
            server::serve(Path::new(state), address, Path::new(git))
        }
        ("hook-pre", [_, state, name, git, key_id]) => {
            hooks::pre_receive(Path::new(state), name, Path::new(git), key_id)
        }
        ("hook-update", [_, state, name, reference, old, new]) => {
            hooks::update(Path::new(state), name, reference, old, new)
        }
        _ => usage(),
    }
}
