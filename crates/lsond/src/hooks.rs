use crate::{Result, control};
use std::{
    fs,
    io::{self, BufRead, Read},
    path::Path,
    process::{Command, Stdio},
};

const MAX_RECEIVED: u64 = 4 * 1024 * 1024 * 1024;
const MAX_UNPACKED: u64 = 64 * 1024 * 1024 * 1024;
const MAX_OBJECTS: u64 = 2_000_000;

fn is_zero(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b == b'0')
}
fn id(id: &str) -> bool {
    matches!(id.len(), 40 | 64) && id.bytes().all(|b| b.is_ascii_hexdigit())
}
pub fn pre_receive(state: &Path, name: &str, git_path: &Path, key_id: &str) -> Result<()> {
    control::valid_name(name)?;
    let state = control::state(state)?;
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("LSOND_TEST_PRE_READY").filter(|_| {
        std::env::var("LSOND_TEST_PRE_VAULT")
            .ok()
            .is_none_or(|vault| vault == name)
    }) {
        let path = Path::new(&path);
        let tmp = path.with_extension("starting");
        fs::write(&tmp, unsafe { libc::getpgrp() }.to_string())?;
        fs::rename(tmp, path)?;
        let release = path.with_extension("continue");
        for _ in 0..500 {
            if release.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        if !release.exists() {
            return Err("test pause timed out".into());
        }
    }
    let control = control::open(&state)?;
    if !control::id_matches(&control, name, key_id)? {
        return Err("access denied".into());
    }
    let mut input = String::new();
    io::stdin().take(256).read_to_string(&mut input)?;
    let lines: Vec<&str> = input.lines().collect();
    if lines.len() != 1 || !input.ends_with('\n') {
        return Err("one update required".into());
    }
    let parts: Vec<&str> = lines[0].split(' ').collect();
    if parts.len() != 3
        || parts[2] != "refs/heads/main"
        || !id(parts[0])
        || !id(parts[1])
        || is_zero(parts[1])
    {
        return Err("invalid ref update".into());
    }
    let (old, new) = (parts[0], parts[1]);
    let current = Command::new(git_path)
        .args(["rev-parse", "--verify", "--quiet", "refs/heads/main"])
        .output()?;
    let present = if current.status.success() {
        Some(String::from_utf8(current.stdout)?.trim().to_owned())
    } else if current.status.code() == Some(1) {
        None
    } else {
        return Err("cannot read ref".into());
    };
    if present.as_deref() != (if is_zero(old) { None } else { Some(old) }) {
        return Err("stale ref".into());
    }
    let mut commits = Command::new(git_path);
    commits.args(["rev-list", "--reverse", "--topo-order", "--parents", new]);
    if !is_zero(old) {
        commits.arg(format!("^{old}"));
    }
    let mut child = commits
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut previous = if is_zero(old) {
        None
    } else {
        Some(old.to_owned())
    };
    let mut count = 0u64;
    for line in io::BufReader::new(child.stdout.take().unwrap()).lines() {
        let line = line?;
        let mut parts = line.split(' ');
        let commit = parts.next().ok_or("missing commit")?;
        if !id(commit) {
            return Err("invalid commit".into());
        }
        let parents: Vec<&str> = parts.collect();
        match &previous {
            Some(parent) if parents != [parent.as_str()] => return Err("invalid parent".into()),
            None if !parents.is_empty() => return Err("invalid root".into()),
            _ => {}
        }
        previous = Some(commit.to_owned());
        count += 1;
        if count > MAX_OBJECTS {
            return Err("too many commits".into());
        }
    }
    if !child.wait()?.success() || count == 0 || previous.as_deref() != Some(new) {
        return Err("invalid history".into());
    }
    object_budget(git_path, old, new)?;
    #[cfg(debug_assertions)]
    if std::env::var_os("LSOND_TEST_FAIL_PRE").is_some() {
        return Err("injected pre-receive failure".into());
    }
    Ok(())
}

fn object_budget(git_path: &Path, old: &str, new: &str) -> Result<()> {
    let mut walk = Command::new(git_path);
    walk.args(["rev-list", "--objects", "--no-object-names", new]);
    if !is_zero(old) {
        walk.arg(format!("^{old}"));
    }
    let mut walk = walk.stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let mut batch = Command::new(git_path)
        .args(["cat-file", "--batch-check=%(objectsize)"])
        .stdin(Stdio::from(walk.stdout.take().unwrap()))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut total = 0u64;
    let mut count = 0u64;
    for line in io::BufReader::new(batch.stdout.take().unwrap()).lines() {
        let size: u64 = line?.parse()?;
        count += 1;
        total = total.checked_add(size).ok_or("size overflow")?;
        if count > MAX_OBJECTS || total > MAX_UNPACKED {
            let _ = batch.kill();
            let _ = walk.kill();
            return Err("upload limit exceeded".into());
        }
    }
    if !batch.wait()?.success() || !walk.wait()?.success() {
        return Err("object scan failed".into());
    }
    Ok(())
}

fn sync_dirs(path: &Path) -> Result<()> {
    for item in fs::read_dir(path)? {
        let item = item?;
        let kind = item.file_type()?;
        if kind.is_symlink() {
            return Err("linked repository object".into());
        }
        if kind.is_dir() {
            fs::File::open(item.path())?.sync_all()?;
        } else if !kind.is_file() {
            return Err("special repository object".into());
        }
    }
    fs::File::open(path)?.sync_all()?;
    Ok(())
}

pub fn update(state: &Path, name: &str, reference: &str, _old: &str, _new: &str) -> Result<()> {
    control::valid_name(name)?;
    if reference != "refs/heads/main" {
        return Err("invalid ref".into());
    }
    let repo = control::state(state)?
        .join("repos")
        .join(format!("{name}.git"));
    #[cfg(debug_assertions)]
    if std::env::var_os("LSOND_TEST_FAIL_UPDATE").is_some() {
        return Err("injected update flush failure".into());
    }
    sync_dirs(&repo.join("objects"))?;
    Ok(())
}

pub fn flush_refs(state: &Path, name: &str) -> Result<()> {
    control::valid_name(name)?;
    #[cfg(debug_assertions)]
    if std::env::var_os("LSOND_TEST_FAIL_LAST_FLUSH").is_some() {
        return Err("injected final flush failure".into());
    }
    let repo = control::state(state)?
        .join("repos")
        .join(format!("{name}.git"));
    let head = repo.join("refs/heads/main");
    if head.try_exists()? {
        fs::File::open(&head)?.sync_all()?;
    }
    fs::File::open(repo.join("refs/heads"))?.sync_all()?;
    Ok(())
}

pub const MAX_BODY: u64 = MAX_RECEIVED;

#[test]
fn ref_lookup_errors_prevent_acknowledgement() {
    let state = tempfile::tempdir().unwrap();
    let heads = state.path().join("repos/demo.git/refs/heads");
    fs::create_dir_all(&heads).unwrap();
    flush_refs(state.path(), "demo").unwrap();
    std::os::unix::fs::symlink("main", heads.join("main")).unwrap();
    assert!(flush_refs(state.path(), "demo").is_err());
}

#[test]
fn sync_only_object_directories() {
    let dir = tempfile::tempdir().unwrap();
    let bucket = dir.path().join("ab");
    fs::create_dir(&bucket).unwrap();
    // An entry below the bucket would fail a recursive walk.
    std::os::unix::fs::symlink("ignored", bucket.join("ignored")).unwrap();
    sync_dirs(dir.path()).unwrap();
    std::os::unix::fs::symlink("ab", dir.path().join("cd")).unwrap();
    assert!(sync_dirs(dir.path()).is_err());
}
