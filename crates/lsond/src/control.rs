use crate::Result;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use lsondb::{DbSchema, Edit, Model, ObjectFormat, Options, Type, Vault, View};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
};

pub const SCHEMA_VERSION: u32 = 1;

fn schema() -> DbSchema {
    DbSchema::new(SCHEMA_VERSION)
        .add_model(
            Model::closed("access")
                .primary_key("id", Type::Text)
                .required("hash", Type::Text)
                .index("hash")
                .required("label", Type::Text)
                .required("vault", Type::Text),
        )
        .add_model(
            Model::closed("config")
                .primary_key("id", Type::Text)
                .required("kind", Type::Text)
                .required("vault", Type::Text)
                .required("value", Type::Text),
        )
        .build()
        .expect("fixed control schema")
}

pub fn state(state: &Path) -> Result<PathBuf> {
    let path = state.canonicalize()?;
    if !path.is_dir() {
        return Err("state is not a directory".into());
    }
    Ok(path)
}
pub fn open(state: &Path) -> Result<Vault> {
    Ok(Vault::open(
        &state.join("control.git"),
        schema(),
        Options::plain(),
    )?)
}
#[derive(Default)]
pub struct Cache(Mutex<Option<(String, Arc<View>)>>);

impl Cache {
    pub fn load(&self, root: &Path) -> Result<Arc<View>> {
        let mut cached = self.0.lock().expect("control cache");
        let file = match File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(root.join("control.git/refs/heads/main"))
        {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // A packed ref needs Git's lookup on each request.
                *cached = None;
                return Ok(Arc::new(open(root)?.db().view()));
            }
            Err(e) => return Err(e.into()),
        };
        if !file.metadata()?.is_file() {
            return Err("expected regular control ref".into());
        }
        let mut raw = String::new();
        file.take(66).read_to_string(&mut raw)?;
        let head = raw.strip_suffix('\n').unwrap_or(&raw);
        if head.len() != 64 || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid control ref".into());
        }
        if let Some((id, view)) = &*cached
            && id == head
        {
            return Ok(view.clone());
        }
        // An administrator may have saved again since the ref read.
        *cached = None;
        let vault = open(root)?;
        let view = Arc::new(vault.db().view());
        *cached = Some((vault.head().to_string(), view.clone()));
        Ok(view)
    }
}

fn apply(vault: &Vault, edit: Edit) -> Result<()> {
    vault.db().apply(vault.db().view().revision(), vec![edit])?;
    #[cfg(debug_assertions)]
    if std::env::var_os("LSOND_TEST_FAIL_CONTROL").is_some() {
        return Err("injected control save failure".into());
    }
    vault.save()?;
    #[cfg(debug_assertions)]
    if std::env::var_os("LSOND_TEST_FAIL_CONTROL_FINAL").is_some() {
        return Err("injected control final reply loss".into());
    }
    Ok(())
}
pub fn valid_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 63
        || !name.as_bytes()[0].is_ascii_lowercase()
        || !name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    {
        return Err("invalid vault name".into());
    }
    Ok(())
}
fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn vault_id(name: &str) -> String {
    format!("vault-{name}")
}
fn origin_id(name: &str, origin: &str) -> String {
    format!("origin-{name}-{}", digest(origin.as_bytes()))
}
fn config(view: &View, id: &str) -> Result<Option<Value>> {
    Ok(view.collection("config")?.get(id)?)
}
pub fn known(view: &View, name: &str) -> Result<bool> {
    Ok(config(view, &vault_id(name))?.is_some())
}
pub fn allowed_origin(view: &View, name: &str, origin: &str) -> Result<bool> {
    Ok(config(view, &origin_id(name, origin))?
        .as_ref()
        .is_some_and(|row| row["value"] == origin && row["vault"] == name))
}
pub fn key_id(view: &View, name: &str, key: &str) -> Result<Option<String>> {
    let raw = match URL_SAFE_NO_PAD.decode(key) {
        Ok(raw) if raw.len() == 32 => raw,
        _ => return Ok(None),
    };
    let hash = digest(&raw);
    let rows = view
        .collection("access")?
        .find()
        .where_eq("hash", &hash)
        .collect()?;
    Ok(rows
        .into_iter()
        .find(|row| row["vault"] == name)
        .and_then(|row| row["id"].as_str().map(str::to_owned)))
}
pub fn id_matches(vault: &Vault, name: &str, id: &str) -> Result<bool> {
    Ok(vault
        .db()
        .view()
        .collection("access")?
        .get(id)?
        .as_ref()
        .is_some_and(|row| row["vault"] == name))
}

pub(super) fn owned_folder(state: &Path) -> io::Result<File> {
    let folder = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(state)?;
    // SAFETY: geteuid has no arguments or preconditions.
    if folder.metadata()?.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::other(
            "state folder must belong to the current user",
        ));
    }
    Ok(folder)
}

pub(super) struct FolderLock {
    pub file: File,
    serving: bool,
}

impl FolderLock {
    pub fn acquire(file: File) -> Result<Self> {
        file.try_lock()?;
        Ok(Self {
            file,
            serving: false,
        })
    }

    pub fn start_serving(&mut self) {
        self.serving = true;
    }
}

impl Drop for FolderLock {
    fn drop(&mut self) {
        // Before serving, an unrelated child between fork and exec can delay
        // release. Once serving, Git children must keep the lock via fd 3.
        if !self.serving {
            let _ = self.file.unlock();
        }
    }
}

/// Prepare a new or empty folder for private server state.
pub fn init(state: &Path) -> Result<()> {
    if let Err(error) = fs::DirBuilder::new().mode(0o700).create(state)
        && error.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(error.into());
    }
    let folder = owned_folder(state)?;
    let lock = FolderLock::acquire(folder)?;
    let folder = &lock.file;
    let require_empty = || -> Result<()> {
        if fs::read_dir(state)?.next().transpose()?.is_some() {
            return Err("init needs an empty state folder".into());
        }
        Ok(())
    };
    require_empty()?;
    folder.set_permissions(fs::Permissions::from_mode(0o700))?;
    // Another user could have written before the permission change.
    require_empty()?;
    fs::create_dir(state.join("repos"))?;
    fs::create_dir(state.join("hooks"))?;
    Vault::create(
        &state.join("control.git"),
        schema(),
        Options::plain(),
        ObjectFormat::Sha256,
    )?;
    let root = state.canonicalize()?;
    folder.sync_all()?;
    #[cfg(debug_assertions)]
    if std::env::var_os("LSOND_TEST_FAIL_INIT_SYNC").is_some() {
        return Err("state parent sync failed".into());
    }
    File::open(root.parent().ok_or("state needs a parent")?)?.sync_all()?;
    Ok(())
}

const STAGE: &str = ".lsond-stage-";
const RANDOM: usize = 16;

fn clean_stages(repos: &Path) -> Result<()> {
    for entry in fs::read_dir(repos)? {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(id) = name.to_str().and_then(|n| n.strip_prefix(STAGE))
            && id.len() == RANDOM
            && id.bytes().all(|b| b.is_ascii_alphanumeric())
            && entry.file_type()?.is_dir()
        {
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

fn git(path: &Path) -> Command {
    let mut cmd = Command::new(path);
    cmd.env_clear()
        .env("HOME", "/nonexistent")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null");
    cmd
}

/// Check that the Git executable reports version 2.39 or newer.
pub fn check_git(path: &Path) -> Result<()> {
    let output = git(path).arg("version").output()?;
    let found = std::str::from_utf8(&output.stdout)?.trim();
    let version = found.strip_prefix("git version ").and_then(|v| {
        let mut parts = v.split('.');
        Some((
            parts.next()?.parse::<u32>().ok()?,
            parts.next()?.parse::<u32>().ok()?,
        ))
    });
    if !output.status.success() || version.is_none_or(|v| v < (2, 39)) {
        return Err(format!("Git 2.39 or newer required, found {found}").into());
    }
    Ok(())
}

// Only adopt the empty structure produced by git init --template=.
// Even unreachable objects and broken loose refs prevent adoption.
fn sync_empty_repo(path: &Path) -> Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        match entry.file_name().to_str() {
            Some("HEAD" | "config") if kind.is_file() => File::open(entry.path())?.sync_all()?,
            Some("objects" | "refs") if kind.is_dir() => {
                for sub in fs::read_dir(entry.path())? {
                    let sub = sub?;
                    if !sub.file_type()?.is_dir()
                        || !matches!(
                            (entry.file_name().to_str(), sub.file_name().to_str()),
                            (Some("objects"), Some("info" | "pack"))
                                | (Some("refs"), Some("heads" | "tags"))
                        )
                    {
                        return Err("unexpected repository entry".into());
                    }
                    sync_empty_dir(&sub.path())?;
                }
                File::open(entry.path())?.sync_all()?;
            }
            Some("info" | "branches") if kind.is_dir() => sync_empty_dir(&entry.path())?,
            _ => return Err("unexpected repository entry".into()),
        }
    }
    File::open(path)?.sync_all()?;
    Ok(())
}

fn sync_empty_dir(path: &Path) -> Result<()> {
    if fs::read_dir(path)?.next().transpose()?.is_some() {
        return Err("repository directory is not empty".into());
    }
    File::open(path)?.sync_all()?;
    Ok(())
}

fn provision(repos: &Path, path: &Path, format: &str, executable: &Path) -> Result<()> {
    let stage = match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => None,
        Ok(_) => return Err("expected repository directory".into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let stage = tempfile::Builder::new()
                .prefix(STAGE)
                .rand_bytes(RANDOM)
                .tempdir_in(repos)?;
            let status = git(executable)
                .args([
                    "init",
                    "--quiet",
                    "--bare",
                    "--template=",
                    "--initial-branch=main",
                    &format!("--object-format={format}"),
                ])
                .arg(stage.path())
                .status()?;
            if !status.success() {
                return Err("git init failed".into());
            }
            Some(stage)
        }
        Err(e) => return Err(e.into()),
    };
    let repo = stage.as_ref().map_or(path, |dir| dir.path());
    let actual = git(executable)
        .arg("--git-dir")
        .arg(repo)
        .args(["rev-parse", "--is-bare-repository", "--show-object-format"])
        .output()?;
    if !actual.status.success() || actual.stdout != format!("true\n{format}\n").as_bytes() {
        return Err("repository format differs".into());
    }
    let head = git(executable)
        .arg("--git-dir")
        .arg(repo)
        .args(["symbolic-ref", "--no-recurse", "HEAD"])
        .output()?;
    if !head.status.success() || head.stdout != b"refs/heads/main\n" {
        return Err("repository HEAD must point to main".into());
    }
    let refs = git(executable)
        .arg("--git-dir")
        .arg(repo)
        .args(["for-each-ref", "--format=%(refname)"])
        .output()?;
    if !refs.status.success() || !refs.stdout.is_empty() {
        return Err("repository has refs".into());
    }
    #[cfg(debug_assertions)]
    if std::env::var_os("LSOND_TEST_FAIL_STAGE_SYNC").is_some() {
        return Err("repository sync failed".into());
    }
    sync_empty_repo(repo)?;
    if let Some(stage) = stage {
        // The repos lock covers the absence check through publication.
        fs::rename(stage.path(), path)?;
        let _ = stage.keep();
    }
    Ok(())
}

fn confirm(vault: &Vault) -> Result<()> {
    #[cfg(debug_assertions)]
    if std::env::var_os("LSOND_TEST_FAIL_BARRIER").is_some() {
        return Err("control barrier failed".into());
    }
    vault.save()?;
    Ok(())
}

/// Create a named vault using the sha1 or sha256 Git object format.
pub fn add_vault(state: &Path, name: &str, format: &str, git: &Path) -> Result<()> {
    valid_name(name)?;
    if name == "control" {
        return Err("vault name `control` is reserved".into());
    }
    let state = self::state(state)?;
    if !matches!(format, "sha256" | "sha1") {
        return Err("invalid object format".into());
    }
    let git = git.canonicalize()?;
    check_git(&git)?;
    let repos = state.join("repos");
    let directory = File::open(&repos)?;
    directory.lock()?;
    clean_stages(&repos)?;
    let control = open(&state)?;
    if known(&control.db().view(), name)? {
        confirm(&control)?;
        return Err("vault already exists".into());
    }
    let path = repos.join(format!("{name}.git"));
    provision(&repos, &path, format, &git)?;
    #[cfg(debug_assertions)]
    if std::env::var_os("LSOND_TEST_FAIL_REPO_SYNC").is_some() {
        return Err("injected repository directory sync failure".into());
    }
    directory.sync_all()?;
    let mut vault = open(&state)?;
    for attempt in 0..3 {
        if apply(
            &vault,
            Edit::put(
                "config",
                json!({"id":vault_id(name), "kind":"vault", "vault":name, "value":format}),
            ),
        )
        .is_ok()
        {
            break;
        }
        vault = open(&state)?;
        if known(&vault.db().view(), name)? {
            // The ref moved. A clean save retries its directory flush.
            confirm(&vault)?;
            break;
        }
        if attempt == 2 {
            return Err("control save failed; retry add-vault".into());
        }
    }

    Ok(())
}
/// Issue an access key and print its ID and secret to standard output once.
pub fn issue_key(state: &Path, name: &str, label: &str) -> Result<()> {
    valid_name(name)?;
    if label.is_empty() || label.len() > 128 {
        return Err("invalid device label".into());
    }
    let vault = open(&self::state(state)?)?;
    if !known(&vault.db().view(), name)? {
        return Err("unknown vault".into());
    }
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw)?;
    let key = URL_SAFE_NO_PAD.encode(raw);
    let mut id_bytes = [0u8; 16];
    getrandom::fill(&mut id_bytes)?;
    let id = id_bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    apply(
        &vault,
        Edit::put(
            "access",
            json!({"id":id, "hash":digest(&raw), "label":label, "vault":name}),
        ),
    )?;
    println!("{id} {key}");
    Ok(())
}
/// Revoke the access key with the given ID.
pub fn revoke_key(state: &Path, id: &str) -> Result<()> {
    let vault = open(&self::state(state)?)?;
    if vault.db().view().collection("access")?.get(id)?.is_none() {
        return Err("unknown key ID".into());
    }
    apply(&vault, Edit::delete("access", id))
}
pub(super) fn validate_origin(origin: &str) -> Result<()> {
    let url = url::Url::parse(origin)?;
    let loopback = matches!(url.host_str(), Some("127.0.0.1" | "[::1]"));
    if !(url.scheme() == "https" || url.scheme() == "http" && loopback)
        || url.origin().ascii_serialization() != origin
    {
        return Err("invalid origin".into());
    }
    Ok(())
}
/// Register a canonical browser origin when add is true, or remove its registration.
pub fn set_origin(state: &Path, name: &str, origin: &str, add: bool) -> Result<()> {
    valid_name(name)?;
    validate_origin(origin)?;
    let vault = open(&self::state(state)?)?;
    if !known(&vault.db().view(), name)? {
        return Err("unknown vault".into());
    }
    let id = origin_id(name, origin);
    if add {
        apply(
            &vault,
            Edit::put(
                "config",
                json!({"id":id,"kind":"origin","vault":name,"value":origin}),
            ),
        )
    } else if config(&vault.db().view(), &id)?.is_some() {
        apply(&vault, Edit::delete("config", &id))
    } else {
        Err("unknown origin".into())
    }
}
/// Print vaults, registered origins and key IDs to standard output without secrets.
pub fn list(state: &Path) -> Result<()> {
    let vault = open(&self::state(state)?)?;
    for row in vault.db().view().collection("config")?.find().collect()? {
        if row["kind"] == "vault" {
            println!(
                "vault {} {}",
                row["vault"].as_str().unwrap(),
                row["value"].as_str().unwrap()
            );
        }
        if row["kind"] == "origin" {
            println!(
                "origin {} {}",
                row["vault"].as_str().unwrap(),
                row["value"].as_str().unwrap()
            );
        }
    }
    for row in vault.db().view().collection("access")?.find().collect()? {
        println!(
            "key {} {} {}",
            row["id"].as_str().unwrap(),
            row["vault"].as_str().unwrap(),
            row["label"]
                .as_str()
                .unwrap()
                .replace('\\', "\\\\")
                .replace('\r', "\\r")
                .replace('\n', "\\n")
        );
    }
    Ok(())
}
