//! Repack under the upload lock. No old object is retired until the
//! replacement index and pack have both reached disk.
use super::*;
use gix_hash::Kind;
use gix_pack::{data, index};
use std::sync::atomic::AtomicBool;

const STAGE: &str = "lsond-stage";
const MARKER: &str = "lsond-retire";
const PACK_LIMIT: usize = 50;
const SAMPLE_LIMIT: usize = 6700 / 256;

fn step(_name: &str) {
    #[cfg(debug_assertions)]
    if std::env::var("LSOND_TEST_REPACK").as_deref() == Ok(_name) {
        std::process::exit(73);
    }
}

fn standard(path: &Path) -> Option<Kind> {
    let id = path.file_stem()?.to_str()?.strip_prefix("pack-")?;
    if !id
        .bytes()
        .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
    {
        return None;
    }
    match id.len() {
        40 => Some(Kind::Sha1),
        64 => Some(Kind::Sha256),
        _ => None,
    }
}

fn index(path: &Path, kind: Kind) -> Result<index::File> {
    let file = index::File::at(path, kind)?;
    let pack = data::File::at(path.with_extension("pack"), kind)?;
    let stop = AtomicBool::new(false);
    file.verify_checksum(&mut gix_utils::progress::Discard, &stop)?;
    if pack.num_objects() != file.num_objects()
        || pack.verify_checksum(&mut gix_utils::progress::Discard, &stop)? != file.pack_checksum()
    {
        return Err("pack and index differ".into());
    }
    Ok(file)
}

fn remove(path: &Path) -> io::Result<bool> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        result => result.map(|_| true),
    }
}

// Both an interrupted installation and an interrupted retirement have
// a marker instead of a visible index. Keep the marker until removal is durable.
fn finish(dir: &fs::File, marker: &Path) -> Result<()> {
    if marker.with_extension("idx").try_exists()? {
        fs::remove_file(marker)?;
        return Ok(dir.sync_all()?);
    }
    for ext in ["rev", "bitmap", "mtimes", "pack"] {
        if remove(&marker.with_extension(ext))? {
            step(if ext == "pack" { "pack-removed" } else { ext });
        }
    }
    dir.sync_all()?;
    step("remove-sync");
    fs::remove_file(marker)?;
    step("unmarked");
    dir.sync_all()?;
    step("finished");
    Ok(())
}

fn sampled(objects: &Path) -> Result<bool> {
    let entries = match fs::read_dir(objects.join("17")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        r => r?,
    };
    let mut count = 0;
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_file() && matches!(entry.file_name().len(), 38 | 62) {
            count += 1;
            if count > SAMPLE_LIMIT {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn bytes_needed(objects: &Path) -> Result<u64> {
    let mut total = min_free();
    for dir in objects.read_dir()? {
        let dir = dir?;
        let name = dir.file_name();
        if name != "pack" && !name.as_encoded_bytes().iter().all(u8::is_ascii_hexdigit) {
            continue;
        }
        if !dir.file_type()?.is_dir() {
            continue;
        }
        for entry in dir.path().read_dir()? {
            total = total.saturating_add(entry?.metadata()?.len());
        }
    }
    Ok(total)
}

struct Plan {
    pack: PathBuf,
    stage: PathBuf,
    old: Vec<PathBuf>,
}

// Git writes temporary packs here even when given a separate output directory.
// Only run without live writers, under the service or vault lock.
pub(super) fn clean(objects: &Path) -> Result<()> {
    let stage = objects.join(STAGE);
    if stage.try_exists()? {
        fs::remove_dir_all(stage)?;
    }
    let pack = objects.join("pack");
    match pack.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Ok(meta) if !meta.is_dir() => {
            return Err(io::Error::other("expected pack directory").into());
        }
        Err(e) => return Err(e.into()),
        Ok(_) => {}
    }
    let entries = pack.read_dir()?;
    for entry in entries {
        let entry = entry?;
        if entry.file_name().as_encoded_bytes().starts_with(b"tmp_") && entry.file_type()?.is_file()
        {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

fn prepare(objects: &Path) -> Result<Option<Plan>> {
    let pack = objects.join("pack");
    let stage = objects.join(STAGE);
    if stage.try_exists()? {
        fs::remove_dir_all(&stage)?;
    }
    if pack.join("multi-pack-index").try_exists()?
        || pack.join("multi-pack-index.d").try_exists()?
    {
        return Err("multi-pack index present".into());
    }
    let mut old = Vec::new();
    for entry in pack.read_dir()? {
        let entry = entry?;
        let path = entry.path();
        if !entry.file_type()?.is_file() || standard(&path).is_none() {
            continue;
        }
        match path.extension().and_then(|ext| ext.to_str()) {
            Some(MARKER) => finish(&fs::File::open(&pack)?, &path)?,
            Some("idx")
                if !path.with_extension("keep").try_exists()?
                    && !path.with_extension("promisor").try_exists()? =>
            {
                old.push(path)
            }
            _ => (),
        }
    }
    let due = old.len() >= PACK_LIMIT || sampled(objects)?;
    #[cfg(debug_assertions)]
    let due = due || std::env::var_os("LSOND_TEST_REPACK").is_some();
    if !due {
        return Ok(None);
    }
    if body::free_bytes(objects)? < bytes_needed(objects)? {
        return Err("insufficient free space for repack".into());
    }
    fs::create_dir(&stage)?;
    Ok(Some(Plan { pack, stage, old }))
}

impl Plan {
    fn install(self) -> Result<()> {
        step("written");
        let mut indexes = self.stage.read_dir()?.filter_map(|entry| match entry {
            Ok(e) if e.path().extension().is_some_and(|x| x == "idx") => Some(Ok(e.path())),
            Ok(_) => None,
            Err(e) => Some(Err(e)),
        });
        let staged = indexes.next().ok_or("missing staged index")??;
        if indexes.next().is_some() {
            return Err("multiple staged indexes".into());
        }
        let kind = standard(&staged).ok_or("invalid staged name")?;
        let new = self.pack.join(staged.file_name().unwrap());
        let marker = new.with_extension(MARKER);
        let dir = fs::File::open(&self.pack)?;
        let verified = index(&staged, kind)?;
        if new.try_exists()? {
            if index(&new, kind)?.pack_checksum() != verified.pack_checksum() {
                return Err("pack name collision".into());
            }
        } else {
            if new.with_extension("pack").try_exists()? {
                return Err("unindexed pack".into());
            }
            fs::File::open(&staged)?.sync_all()?;
            fs::File::open(staged.with_extension("pack"))?.sync_all()?;
            step("files");
            fs::rename(&staged, &marker)?;
            step("marker");
            dir.sync_all()?;
            step("marker-sync");
            fs::rename(staged.with_extension("pack"), new.with_extension("pack"))?;
            step("pack");
            fs::rename(&marker, &new)?;
            step("index");
        }
        dir.sync_all()?;
        step("published");
        fs::remove_dir_all(&self.stage)?;
        let mut incomplete = false;
        for old in self.old {
            if old == new {
                continue;
            }
            let covered = match index(&old, kind) {
                Ok(idx) => {
                    (0..idx.num_objects()).all(|i| verified.lookup(idx.oid_at_index(i)).is_some())
                }
                Err(error) => {
                    eprintln!("lsond old pack: {error}");
                    false
                }
            };
            if !covered {
                eprintln!("lsond retaining {}", old.display());
                incomplete = true;
                continue;
            }
            let marker = old.with_extension(MARKER);
            fs::rename(old, &marker)?;
            step("retire");
            dir.sync_all()?;
            step("retire-sync");
            finish(&dir, &marker)?;
        }
        if incomplete {
            return Err("incomplete pack coverage".into());
        }
        Ok(())
    }
}

async fn command(state: &State, name: &str, guard: &Arc<Guard>, args: &[&str]) -> Result<()> {
    let mut command = Command::new(&state.git);
    command
        .args([
            "-c",
            "core.fsync=all",
            "-c",
            "gc.packRefs=false",
            "-c",
            "pack.writeReverseIndex=false",
            "-c",
            "pack.threads=1",
            "-c",
            "pack.windowMemory=256m",
        ])
        .args(args)
        .current_dir(state.root.join("repos").join(format!("{name}.git")))
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    supervise(state, &mut command);
    let mut child = command.spawn()?;
    let pid = child.id().ok_or("maintenance child ID")?;
    let mut kill = KillOnDrop(pid, true);
    let exit = timeout(CHILD_TIMEOUT, child.wait()).await;
    if matches!(exit, Ok(Ok(status)) if status.success()) {
        kill.1 = false;
        Ok(())
    } else {
        retire(child, kill, state, name, guard.clone());
        Err("Git maintenance failed".into())
    }
}

pub(super) async fn run(state: &State, name: &str, guard: &Arc<Guard>) -> Result<()> {
    let objects = state.root.join("repos").join(format!("{name}.git/objects"));
    let Some(plan) = tokio::task::spawn_blocking(move || prepare(&objects)).await?? else {
        return Ok(());
    };
    command(
        state,
        name,
        guard,
        &[
            "pack-objects",
            "--all",
            "--reflog",
            "--keep-unreachable",
            "--pack-loose-unreachable",
            "--quiet",
            "objects/lsond-stage/pack",
        ],
    )
    .await?;
    tokio::task::spawn_blocking(move || plan.install()).await??;
    command(state, name, guard, &["prune-packed", "-q"]).await?;
    step("pruned");
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("LSOND_TEST_REPACK_DONE") {
        fs::write(path, b"done")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_packs_do_not_trigger_repack() {
        let objects = tempfile::tempdir().unwrap();
        let pack = objects.path().join("pack");
        fs::create_dir(&pack).unwrap();
        for n in 0..55 {
            let path = pack.join(format!("pack-{n:040x}.idx"));
            fs::write(&path, []).unwrap();
            fs::write(path.with_extension("keep"), []).unwrap();
        }
        assert!(prepare(objects.path()).unwrap().is_none());
        assert_eq!(pack.read_dir().unwrap().count(), 110);
    }

    #[test]
    fn cleanup_preserves_unrelated_entries() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let objects = dir.path();
        let pack = objects.join("pack");
        fs::create_dir(objects.join(STAGE)).unwrap();
        fs::create_dir(&pack).unwrap();
        fs::create_dir(pack.join("tmp_dir")).unwrap();
        fs::write(pack.join("tmp_partial"), b"partial").unwrap();
        fs::write(pack.join("keep"), b"kept").unwrap();
        symlink("keep", pack.join("tmp_link")).unwrap();
        clean(objects).unwrap();
        assert!(!objects.join(STAGE).exists());
        assert!(!pack.join("tmp_partial").exists());
        assert!(pack.join("tmp_dir").is_dir());
        assert_eq!(fs::read(pack.join("tmp_link")).unwrap(), b"kept");
        fs::rename(&pack, objects.join("other")).unwrap();
        symlink("other", &pack).unwrap();
        fs::write(pack.join("tmp_other"), b"other").unwrap();
        assert!(clean(objects).is_err());
        assert!(pack.join("tmp_other").exists());
    }

    #[test]
    fn duplicate_repack_preserves_the_pair_and_skips_a_truncated_index() {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let result = std::process::Command::new("git")
                .current_dir(dir.path())
                .env_clear()
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .output()
                .unwrap();
            assert!(result.status.success(), "{:?}", result.stderr);
            String::from_utf8(result.stdout).unwrap()
        };
        git(&[
            "init",
            "--bare",
            "--quiet",
            "--template=",
            "--object-format=sha1",
        ]);
        git(&["hash-object", "-w", "HEAD"]);
        let pack = dir.path().join("objects/pack");
        let digest = git(&[
            "pack-objects",
            "--all",
            "--pack-loose-unreachable",
            "objects/pack/pack",
        ]);
        let good = pack.join(format!("pack-{}.idx", digest.trim()));
        let marker = good.with_extension(MARKER);
        fs::write(&marker, []).unwrap();
        finish(&fs::File::open(&pack).unwrap(), &marker).unwrap();
        assert!(!marker.exists() && good.exists() && good.with_extension("pack").exists());
        let bad = pack.join(format!("pack-{}.idx", "0".repeat(40)));
        let extra = pack.join(format!("pack-{}.idx", "1".repeat(40)));
        let stage = dir.path().join("objects/lsond-stage");
        fs::create_dir(&stage).unwrap();
        for ext in ["idx", "pack"] {
            let src = good.with_extension(ext);
            fs::copy(&src, stage.join(src.file_name().unwrap())).unwrap();
            fs::copy(&src, extra.with_extension(ext)).unwrap();
        }
        fs::write(&bad, b"short").unwrap();
        fs::copy(good.with_extension("pack"), bad.with_extension("pack")).unwrap();
        let plan = Plan {
            pack,
            stage,
            old: vec![bad.clone(), good.clone(), extra.clone()],
        };
        assert!(plan.install().is_err());
        assert_eq!(fs::read(&bad).unwrap(), b"short");
        assert!(bad.with_extension("pack").is_file());
        assert!(!extra.exists() && !extra.with_extension("pack").exists());
        assert!(index(&good, Kind::Sha1).unwrap().num_objects() > 0);
    }
}
