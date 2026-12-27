use super::*;
use platform::barrier;
pub(super) use platform::{Lock, same};
use std::{
    fs::File,
    io::{Read, Write},
};

pub(super) const HEAD: &[u8] = b"ref: refs/heads/vault\n";
pub const CONFIG: &[u8] =
    b"[core]\nrepositoryformatversion = 1\nbare = true\n[extensions]\nobjectformat = sha256\n";
#[cfg(any(windows, test))]
fn reserved_device(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|n| {
            matches!(
                n,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}
pub fn basename(name: &str) -> Result<()> {
    #[cfg(windows)]
    if name.contains(['\\', ':']) || name.ends_with([' ', '.']) || reserved_device(name) {
        return Err(InvalidInput);
    }
    if matches!(name, "" | "." | "..")
        || name.len() > 128
        || name.contains(['/', '\0'])
        || name.eq_ignore_ascii_case(".vault-lock")
        || name
            .as_bytes()
            .get(..13)
            .is_some_and(|s| s.eq_ignore_ascii_case(b".vault-stage-"))
    {
        return Err(InvalidInput);
    }
    Ok(())
}

pub(super) struct Dir(pub(super) File, pub(super) std::path::PathBuf);

impl Dir {
    fn exact(&self, name: &str, len: usize) -> Result<Vec<u8>> {
        let mut bytes = Vec::with_capacity(len + 1);
        self.file(name)?
            .take(len as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Io)?;
        require(bytes.len() == len)?;
        Ok(bytes)
    }
    pub(super) fn layout(&self) -> Result<(Dir, ObjectId)> {
        self.only(&["config", "HEAD", "refs", "objects", "jv-tmp"])?;
        require(self.exact("config", CONFIG.len())? == CONFIG)?;
        require(self.exact("HEAD", HEAD.len())? == HEAD)?;
        self.dir("jv-tmp")?;
        let objects = self.dir("objects")?;
        objects.dir("info")?.only(&[])?;
        objects.dir("pack")?.only(&[])?;
        let refs = self.dir("refs")?;
        refs.only(&["heads", "tags"])?;
        refs.dir("tags")?.only(&[])?;
        let heads = refs.dir("heads")?;
        heads.only(&["vault"])?;
        let data = heads.exact("vault", 65)?;
        let hex = data.strip_suffix(b"\n").ok_or(Damaged)?;
        Ok((objects, graph::id(hex)?))
    }
}
pub(super) fn qualify(path: &Path) -> Result<Dir> {
    platform::open_parent(path)
}

impl Dir {
    pub(super) fn put(&self, name: &str, bytes: &[u8]) -> Result<File> {
        let mut f = self.create(name)?;
        same(&f, &self.file(name)?)?;
        #[cfg(all(target_os = "linux", any(test, feature = "test-hooks")))]
        hooks::observe(name, bytes);
        f.write_all(bytes).map_err(|_| Io)?;
        sync(&f)?;
        Ok(f)
    }

    pub(super) fn flush(&self, ids: &[ObjectId]) -> Result<()> {
        let objects = self.dir("objects")?;
        for id in ids {
            let hash = id.to_string();
            let bucket = objects.dir(&hash[..2])?;
            sync(&bucket.file(&hash[2..])?)?;
            sync(&bucket.0)?;
        }
        for name in ["info", "pack"] {
            sync(&objects.dir(name)?.0)?;
        }
        sync(&objects.0)?;
        for name in ["config", "HEAD"] {
            sync(&self.file(name)?)?;
        }
        self.flush_ref()
    }

    pub(super) fn flush_ref(&self) -> Result<()> {
        let refs = self.dir("refs")?;
        let heads = refs.dir("heads")?;
        sync(&heads.file("vault")?)?;
        sync(&heads.0)?;
        sync(&self.dir("jv-tmp")?.0)?;
        sync(&refs.dir("tags")?.0)?;
        sync(&refs.0)?;
        sync(&self.0)
    }
}
pub(super) fn sync(file: &File) -> Result<()> {
    #[cfg(all(target_os = "linux", any(test, feature = "test-hooks")))]
    hooks::barrier(file)?;
    barrier(file)
}

#[cfg(target_os = "linux")]
#[test]
fn release_while_a_child_still_holds_the_description() {
    let scratch = super::tests::Scratch::new();
    let dir = qualify(&scratch.0).unwrap();
    for unwind in [false, true] {
        let guard = dir.lock().unwrap();
        let inherited = guard.0.try_clone().unwrap();
        assert!(matches!(dir.lock(), Err(Busy)));
        // Failed acquisition must not release the first owner.
        assert!(matches!(dir.lock(), Err(Busy)));
        let exit = std::panic::catch_unwind(move || -> Result<()> {
            let _guard = guard;
            if unwind {
                panic!("held lock");
            }
            Err(Io)
        });
        if unwind {
            assert_eq!(exit.unwrap_err().downcast_ref::<&str>(), Some(&"held lock"));
        } else {
            assert_eq!(exit.unwrap(), Err(Io));
        }
        drop(dir.lock().unwrap());
        drop(inherited);
    }
}

#[test]
fn windows_devices() {
    for name in ["NUL.git", "COM1", "lpt2.log", "AUX"] {
        assert!(reserved_device(name));
    }
    assert!(!reserved_device("null.git"));
}
