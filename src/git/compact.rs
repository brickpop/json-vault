//! Offline maintenance. A marker is an index waiting to become visible or to be retired.
use super::*;
use std::{collections::HashSet, path::PathBuf};
mod delta;
mod inventory;
mod objects;
use inventory::Inventory;
use objects::Objects;

const TEMP: &str = "tmp_pack_compact";
const MARKER: &str = "tmp_pack_compact_";
const SIDES: [&str; 3] = ["rev", "bitmap", "mtimes"];

#[derive(Clone, Copy)]
struct Budget {
    count: u32,
    bytes: u64,
    max: usize,
}
impl Budget {
    fn charge(&mut self, size: u64) -> Result<()> {
        self.count = self.count.checked_sub(1).ok_or(Limits)?;
        self.bytes = self.bytes.checked_sub(size).ok_or(Limits)?;
        Ok(())
    }
}

pub(crate) fn run(path: &Path, max: usize) -> Result<()> {
    compact(
        path,
        Budget {
            count: pack::MAX_COUNT,
            bytes: pack::UNPACKED,
            max,
        },
    )
}

fn compact(path: &Path, budget: Budget) -> Result<()> {
    let _guard = lock(path)?;
    let root = Root::owned(path)?;
    check_tree(path)?;
    let (repo, head) = open(path, budget.max)?;
    let hash = repo.object_hash();
    let dir = path.join("objects/pack");
    if !dir.try_exists()? {
        fs::create_dir(&dir)?;
        directory(&path.join("objects"))?;
    }
    let len = hash.len_in_bytes() * 2;
    staging::cleanup(path);
    recover(&dir, len)?;
    let old = Inventory::list(&dir, len)?;
    if old.loose.is_empty() && old.packs.iter().filter(|p| p.retire).count() <= 1 {
        return Ok(());
    }
    let ids = old.ids(hash, budget.count)?;
    let objects = Objects::gather(&repo, head, ids, budget)?;
    let retired = old.retired(hash, &objects.ids)?;
    let name = random_name(&dir, len)?;
    let temp = dir.join(TEMP);
    let marker = dir.join(format!("{MARKER}{name}"));
    let stage = || {
        objects.write(&repo, File::create_new(&temp)?, budget.max)?;
        step("written")?;
        let digest = pack::index(&temp, &marker, hash, budget.max, &false.into())?;
        step("indexed")?;
        inventory::verify(&marker, hash, digest, &objects.ids)?;
        root.protect()?;
        for file in [&temp, &marker] {
            sync_file(file)?;
            step("file sync")?;
        }
        flush(&dir)
    };
    if let Err(e) = stage() {
        let _ = fs::remove_file(&temp);
        let _ = fs::remove_file(&marker);
        return Err(e);
    }
    drop(repo);
    // Publish the index last. Once durable it covers every file we remove.
    rename(&temp, &dir.join(format!("{name}.pack")))?;
    rename(&marker, &dir.join(format!("{name}.idx")))?;
    flush(&dir)?;
    if !old.multi.is_empty() {
        for file in old.multi {
            remove(&file)?;
        }
        flush(&dir)?;
    }
    for (id, file) in old.loose {
        if objects.ids.contains(&id) {
            remove(&file)?;
        }
    }
    for name in &retired {
        rename(
            &dir.join(format!("{name}.idx")),
            &dir.join(format!("{MARKER}{name}")),
        )?;
    }
    if !retired.is_empty() {
        flush(&dir)?;
        for name in &retired {
            remove_pack(&dir, name)?;
        }
        flush(&dir)?;
        for name in retired {
            remove(&dir.join(format!("{MARKER}{name}")))?;
        }
    }
    Ok(())
}

fn hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f'))
}
fn standard(s: &str, len: usize) -> bool {
    s.strip_prefix("pack-").is_some_and(|id| hex(id, len))
}
fn random_name(dir: &Path, len: usize) -> Result<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| Io(io::ErrorKind::Other))?;
    let name = format!("pack-{}", crate::serialization::hex(&bytes[..len / 2]));
    for ext in SIDES.into_iter().chain(["idx", "pack", "promisor", "keep"]) {
        if dir.join(format!("{name}.{ext}")).try_exists()? {
            return Err(Io(io::ErrorKind::AlreadyExists));
        }
    }
    Ok(name)
}
fn recover(dir: &Path, len: usize) -> Result<()> {
    for entry in dir.read_dir()? {
        let entry = entry?;
        let file = entry.file_name();
        if file
            .to_str()
            .is_some_and(|s| staging::matches(s, staging::COPY))
            && entry.file_type().is_ok_and(|t| t.is_file())
        {
            let _ = fs::remove_file(entry.path());
            continue;
        }
        let Some(name) = file
            .to_str()
            .and_then(|s| s.strip_prefix(MARKER))
            .filter(|n| standard(n, len))
        else {
            continue;
        };
        if !dir.join(format!("{name}.idx")).try_exists()?
            && dir.join(format!("{name}.pack")).try_exists()?
            && !dir.join(format!("{name}.keep")).try_exists()?
            && !dir.join(format!("{name}.promisor")).try_exists()?
        {
            remove_pack(dir, name)?;
            flush(dir)?;
        }
        remove(&entry.path())?;
    }
    let temp = dir.join(TEMP);
    if temp.try_exists()? {
        remove(&temp)?;
    }
    Ok(())
}
fn remove_pack(dir: &Path, name: &str) -> Result<()> {
    for ext in SIDES {
        let side = dir.join(format!("{name}.{ext}"));
        if side.try_exists()? {
            remove(&side)?;
        }
    }
    remove(&dir.join(format!("{name}.pack")))
}
// Windows only: clear the read-only attribute before deletion or rename.
#[cfg(windows)]
#[allow(clippy::permissions_set_readonly_false)]
fn writable(path: &Path) -> Result<()> {
    let mut mode = path.metadata()?.permissions();
    if mode.readonly() {
        mode.set_readonly(false);
        fs::set_permissions(path, mode)?;
    }
    Ok(())
}
fn remove(path: &Path) -> Result<()> {
    #[cfg(windows)]
    writable(path)?;
    fs::remove_file(path)?;
    step("delete")
}
fn rename(from: &Path, to: &Path) -> Result<()> {
    #[cfg(windows)]
    writable(from)?;
    fs::rename(from, to)?;
    step("rename")
}
fn flush(dir: &Path) -> Result<()> {
    directory(dir)?;
    step("folder sync")
}
fn step(_point: &'static str) -> Result<()> {
    #[cfg(test)]
    crate::vault::faults::hit(_point)?;
    #[cfg(test)]
    tests::stop(_point)?;
    Ok(())
}

#[cfg(test)]
mod tests;
