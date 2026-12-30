use lsond::Result;
use std::path::Path;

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
    if let Some(result) = lsond::hook(&args) {
        return result;
    }
    let command = args.first().map(String::as_str).unwrap_or_default();
    match (command, args.as_slice()) {
        ("version", [_]) => {
            println!(
                "lsond {} (control schema {})",
                env!("CARGO_PKG_VERSION"),
                lsond::SCHEMA_VERSION
            );
            Ok(())
        }
        ("init", [_, state]) => lsond::init(Path::new(state)),
        ("add-vault", [_, state, name]) => {
            lsond::add_vault(Path::new(state), name, "sha256", Path::new("/usr/bin/git"))
        }
        ("add-vault", [_, state, name, format]) => {
            lsond::add_vault(Path::new(state), name, format, Path::new("/usr/bin/git"))
        }
        ("add-vault", [_, state, name, format, git]) => {
            lsond::add_vault(Path::new(state), name, format, Path::new(git))
        }
        ("issue-key", [_, state, name, label]) => lsond::issue_key(Path::new(state), name, label),
        ("revoke-key", [_, state, id]) => lsond::revoke_key(Path::new(state), id),
        ("add-origin", [_, state, name, origin]) => {
            lsond::set_origin(Path::new(state), name, origin, true)
        }
        ("remove-origin", [_, state, name, origin]) => {
            lsond::set_origin(Path::new(state), name, origin, false)
        }
        ("list", [_, state]) => lsond::list(Path::new(state)),
        ("serve", [_, state]) => serve(
            Path::new(state),
            "127.0.0.1:8080",
            Path::new("/usr/bin/git"),
        ),
        ("serve", [_, state, address]) => {
            serve(Path::new(state), address, Path::new("/usr/bin/git"))
        }
        ("serve", [_, state, address, git]) => serve(Path::new(state), address, Path::new(git)),
        _ => usage(),
    }
}

#[tokio::main]
async fn serve(root: &Path, address: &str, git: &Path) -> Result<()> {
    let server = lsond::Server::bind(root, address.parse()?, git, None).await?;
    server
        .run(hyper::HeaderMap::new(), |_, _| async {
            hyper::Response::builder()
                .status(404)
                .header("content-type", "text/plain; charset=utf-8")
                .header("cache-control", "no-store")
                .header("vary", "Origin")
                .body(bytes::Bytes::from_static(b"Not found\n"))
                .unwrap()
        })
        .await
}
