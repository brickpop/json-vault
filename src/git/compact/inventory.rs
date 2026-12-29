use super::*;
use gix_pack::index::File as Index;
use std::{
    io::{Read, Seek, SeekFrom},
    sync::atomic::AtomicBool,
};
type Hash = gix::hash::Kind;

#[derive(Default)]
pub(super) struct Inventory {
    pub loose: Vec<(ObjectId, PathBuf)>,
    pub packs: Vec<Pack>,
    pub multi: Vec<PathBuf>,
}
pub(super) struct Pack {
    pub index: PathBuf,
    pub retire: bool,
}

impl Inventory {
    pub fn list(dir: &Path, len: usize) -> Result<Self> {
        let mut files = Self::default();
        for bucket in dir.parent().unwrap().read_dir()? {
            let bucket = bucket?;
            let key = bucket.file_name();
            let Some(prefix) = key.to_str().filter(|s| hex(s, 2)) else {
                continue;
            };
            if !bucket.file_type()?.is_dir() {
                continue;
            }
            for entry in bucket.path().read_dir()? {
                let entry = entry?;
                let file = entry.file_name();
                if let Some(tail) = file.to_str().filter(|s| hex(s, len - 2))
                    && entry.file_type()?.is_file()
                {
                    let id = ObjectId::from_hex(format!("{prefix}{tail}").as_bytes())
                        .map_err(|_| Damaged)?;
                    files.loose.push((id, entry.path()));
                    if files.loose.len() > pack::MAX_COUNT as usize {
                        return Err(Limits);
                    }
                }
            }
        }
        for entry in dir.read_dir()? {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let path = entry.path();
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            if path.extension().is_some_and(|e| e == "idx")
                && path.with_extension("pack").try_exists()?
            {
                let retire = standard(stem, len)
                    && !path.with_extension("keep").try_exists()?
                    && !path.with_extension("promisor").try_exists()?;
                files.packs.push(Pack {
                    index: path,
                    retire,
                });
            } else if entry.file_name() == "multi-pack-index"
                || (stem
                    .strip_prefix("multi-pack-index-")
                    .is_some_and(|s| hex(s, len))
                    && matches!(
                        path.extension().and_then(|s| s.to_str()),
                        Some("bitmap" | "rev")
                    ))
            {
                files.multi.push(path);
            }
        }
        Ok(files)
    }
    pub fn ids(&self, hash: Hash, count: u32) -> Result<HashSet<ObjectId>> {
        let mut ids = HashSet::new();
        for (id, _) in &self.loose {
            ids.insert(*id);
        }
        for pack in &self.packs {
            let Some(idx) = pack.open(hash)? else {
                continue;
            };
            for n in 0..idx.num_objects() {
                ids.insert(idx.oid_at_index(n).to_owned());
                if ids.len() > count as usize {
                    return Err(Limits);
                }
            }
        }
        Ok(ids)
    }
    pub fn retired(&self, hash: Hash, ids: &HashSet<ObjectId>) -> Result<Vec<String>> {
        let mut names = vec![];
        for pack in self.packs.iter().filter(|p| p.retire) {
            if let Some(idx) = pack.open(hash)?
                && pack.matches(&idx, hash)?
                && (0..idx.num_objects()).all(|i| ids.contains(idx.oid_at_index(i)))
            {
                names.push(pack.index.file_stem().unwrap().to_str().unwrap().to_owned());
            }
        }
        Ok(names)
    }
}
pub(super) fn load_index(path: &Path, hash: Hash) -> Result<Index> {
    let idx = Index::at(path, hash).map_err(read_error)?;
    idx.verify_checksum(&mut gix::progress::Discard, &AtomicBool::new(false))
        .map_err(read_error)?;
    Ok(idx)
}
impl Pack {
    fn open(&self, hash: Hash) -> Result<Option<Index>> {
        match load_index(&self.index, hash) {
            Ok(i) => Ok(Some(i)),
            Err(Damaged) => Ok(None),
            Err(e) => Err(e),
        }
    }
    fn matches(&self, idx: &Index, hash: Hash) -> Result<bool> {
        let mut file = File::open(self.index.with_extension("pack"))?;
        let mut header = [0; 12];
        let mut tail = [0; 32];
        let len = hash.len_in_bytes();
        if file.metadata()?.len() < (header.len() + len) as u64 {
            return Ok(false);
        }
        file.read_exact(&mut header)?;
        let Ok((_, count)) = gix_pack::data::header::decode(&header) else {
            return Ok(false);
        };
        file.seek(SeekFrom::End(-(len as i64)))?;
        file.read_exact(&mut tail[..len])?;
        Ok(count == idx.num_objects() && idx.pack_checksum().as_bytes() == &tail[..len])
    }
}
pub(super) fn verify(
    path: &Path,
    hash: Hash,
    digest: ObjectId,
    ids: &HashSet<ObjectId>,
) -> Result<()> {
    let idx = load_index(path, hash)?;
    if idx.num_objects() as usize != ids.len() || idx.pack_checksum() != digest {
        return Err(Damaged);
    }
    for i in 0..idx.num_objects() {
        let id = idx.oid_at_index(i);
        if !ids.contains(id) || (i > 0 && idx.oid_at_index(i - 1) >= id) {
            return Err(Damaged);
        }
    }
    Ok(())
}
