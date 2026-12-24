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
pub fn basename(name: &str) -> Result<()> {
    if matches!(name, "" | "." | "..")
        || name.len() > 128
        || name.contains(['/', '\0'])
        || name
            .as_bytes()
            .get(..13)
            .is_some_and(|s| s.eq_ignore_ascii_case(b".vault-stage-"))
    {
        return Err(InvalidInput);
    }
    Ok(())
}

pub(super) struct Dir(pub(super) File);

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
    let parent = platform::open_parent(path)?;
    probe(&parent).map_err(|_| UnsupportedStorage)?;
    Ok(parent)
}

fn probe(parent: &Dir) -> Result<()> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| Io)?;
    let name = format!(".vault-stage-{:032x}", u128::from_be_bytes(bytes));
    let stage = parent.mkdir(&name)?;
    let lock = stage.lock()?;
    require(matches!(stage.lock(), Err(Busy)))?;
    drop(lock);
    drop(stage.lock()?);
    let first = stage.mkdir("first")?;
    let second = stage.mkdir("second")?;
    for (dir, data) in [(&first, b'a'), (&second, b'b')] {
        let f = dir.create("ref")?;
        write_probe(dir, &f, data)?;
    }
    first.replace("ref", &second, "ref")?;
    require(second.exact("ref", 1)? == b"a")?;
    for dir in [&first, &second] {
        barrier(&dir.0)?;
    }
    require(stage.install("second", &stage, "first") == Err(Exists))?;
    stage.install("second", &stage, "moved")?;
    same(&first.0, &stage.dir("first")?.0)?;
    same(&second.0, &stage.dir("moved")?.0)?;
    barrier(&stage.0)?;
    same(&stage.0, &parent.dir(&name)?.0)?;
    second.remove("ref", false)?;
    for dir in ["first", "moved"] {
        stage.remove(dir, true)?;
    }
    parent.remove(&name, true)?;
    barrier(&parent.0)
}

fn write_probe(dir: &Dir, mut file: &File, data: u8) -> Result<()> {
    same(file, &dir.file("ref")?)?;
    file.write_all(&[data]).map_err(|_| Io)?;
    barrier(file)?;
    same(file, &dir.file("ref")?)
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

#[cfg(all(test, target_os = "linux"))]
#[test]
fn probe_rejects_replaced_file_before_writing() {
    let scratch = crate::tests::Scratch::new();
    let parent = qualify(&scratch.0).unwrap();
    let original = parent.create("ref").unwrap();
    parent.install("ref", &parent, "old").unwrap();
    let replacement = parent.create("ref").unwrap();
    assert_eq!(write_probe(&parent, &original, b'a'), Err(Damaged));
    assert_eq!(original.metadata().unwrap().len(), 0);
    assert_eq!(replacement.metadata().unwrap().len(), 0);
}
