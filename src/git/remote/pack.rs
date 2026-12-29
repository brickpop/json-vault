use super::*;
use gix_pack::data::{self, entry::Header, input};
use std::{
    collections::HashMap,
    io::{BufReader, Read, Seek},
    sync::atomic::AtomicBool,
};

const MAX_COUNT: u32 = 2_000_000;
const UNPACKED: u64 = 64 << 30;

// A root and a collection tree have different depth and entry limits.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Item {
    Commit,
    Root,
    Folder,
    Blob,
}

/// Walk commits and their two tree levels once. Keep only IDs until upload.
#[derive(Default)]
pub(super) struct History(HashMap<ObjectId, Item>);
impl History {
    pub fn contains_commit(&self, id: ObjectId) -> bool {
        self.0.get(&id) == Some(&Item::Commit)
    }
    pub fn walk(
        repo: &Repository,
        tip: ObjectId,
        stop: Option<ObjectId>,
        max: usize,
    ) -> Result<Self> {
        let mut history = Self::default();
        let mut current = Some(tip);
        while current != stop {
            let id = current.ok_or(Conflict)?;
            if history.0.insert(id, Item::Commit).is_some() {
                return Err(Damaged);
            }
            let raw = read(repo, id, Kind::Commit, META)?;
            let commit = CommitRef::from_bytes(&raw, id.kind()).map_err(|_| Damaged)?;
            if commit.parents.len() > 1 {
                return Err(Unsupported);
            }
            current = commit.parents().next();
            history.tree(repo, commit.tree(), true, max)?;
        }
        // The peer already has everything referenced by the common tip.
        if let Some(base) = stop {
            let raw = read(repo, base, Kind::Commit, META)?;
            let mut have = Self::default();
            have.tree(
                repo,
                CommitRef::from_bytes(&raw, base.kind())
                    .map_err(|_| Damaged)?
                    .tree(),
                true,
                max,
            )?;
            history.0.retain(|id, _| !have.0.contains_key(id));
        }
        Ok(history)
    }
    fn tree(&mut self, repo: &Repository, id: ObjectId, root: bool, max: usize) -> Result<()> {
        let role = if root { Item::Root } else { Item::Folder };
        if let Some(kind) = self.0.insert(id, role) {
            return if kind == role { Ok(()) } else { Err(Damaged) };
        }
        let bytes = read(
            repo,
            id,
            Kind::Tree,
            if root { TREE } else { PART_TREE_BYTES },
        )?;
        let entries = parse_tree(&bytes, id.kind(), root)?;
        if entries.is_empty() {
            return Err(Damaged);
        }
        for (name, &oid) in &entries {
            if name.ends_with('/') {
                if entries.contains_key(name.trim_end_matches('/')) {
                    return Err(Damaged);
                }
                self.tree(repo, oid, false, max)?;
            } else if let Some(kind) = self.0.insert(oid, Item::Blob) {
                if kind != Item::Blob {
                    return Err(Damaged);
                }
            } else {
                let info = repo.find_header(oid).map_err(read_error)?;
                if info.kind() != Kind::Blob {
                    return Err(Damaged);
                }
                if info.size() > max as u64 {
                    return Err(Limits);
                }
            }
        }
        Ok(())
    }
    pub fn write(&self, repo: &Repository, out: &mut dyn Write, max: usize) -> Result<()> {
        let count = u32::try_from(self.0.len()).map_err(|_| Limits)?;
        let mut stream = gix::hash::io::Write::new(out, repo.object_hash());
        stream.write_all(&data::header::encode(data::Version::V2, count))?;
        for (&id, &item) in &self.0 {
            let (kind, header, limit) = match item {
                Item::Blob => (Kind::Blob, Header::Blob, max),
                Item::Root | Item::Folder => (Kind::Tree, Header::Tree, TREE),
                Item::Commit => (Kind::Commit, Header::Commit, META),
            };
            let bytes = read(repo, id, kind, limit)?;
            header.write_to(bytes.len() as u64, &mut stream)?;
            let mut encoder = gix::zlib::stream::deflate::Write::new(
                &mut stream,
                gix::zlib::Compression::DEFAULT,
            );
            encoder.write_all(&bytes)?;
            encoder.flush()?;
        }
        let digest = stream.hash.try_finalize().map_err(|_| Damaged)?;
        stream.inner.write_all(digest.as_bytes())?;
        Ok(())
    }
}

// A delta header gives the size of its instructions. Its first two integers
// give the base size and the actual number of bytes to reconstruct.
fn delta_size(mut prefix: &[u8], max: u64) -> Result<u64> {
    let mut value = 0;
    for _ in 0..2 {
        value = 0;
        for shift in (0..64).step_by(7) {
            let (&b, rest) = prefix.split_first().ok_or(Damaged)?;
            prefix = rest;
            if shift == 63 && b > 1 {
                return Err(Limits);
            }
            value |= u64::from(b & 127) << shift;
            if value > max {
                return Err(Limits);
            }
            if b < 128 {
                break;
            }
        }
    }
    Ok(value)
}

pub(super) fn count(
    file: &mut BufReader<File>,
    hash: gix::hash::Kind,
    max: u64,
    mut left: u64,
) -> Result<()> {
    let mut header = [0; data::header::SIZE];
    file.read_exact(&mut header)?;
    let (_, n) = data::header::decode(&header).map_err(|_| Damaged)?;
    if n > MAX_COUNT {
        return Err(Limits);
    }
    let mut decoder = gix::zlib::Decompress::new();
    let mut buf = [0; 16384];
    let mut offset = data::header::SIZE as u64;
    for _ in 0..n {
        let entry = data::Entry::from_read(file, offset, hash.len_in_bytes())?;
        let length = entry.decompressed_size;
        if length > max {
            return Err(Limits);
        }
        let delta = entry.header.is_delta();
        if !delta {
            left = left.checked_sub(length).ok_or(Limits)?;
        }
        decoder.reset();
        let mut first = true;
        loop {
            let n = gix::zlib::stream::inflate::read(file, &mut decoder, &mut buf)?;
            if decoder.total_out() > length {
                return Err(Damaged);
            }
            if first && delta {
                left = left
                    .checked_sub(delta_size(&buf[..n], max)?)
                    .ok_or(Limits)?;
            }
            first = false;
            if n < buf.len() {
                break;
            }
        }
        offset = entry.data_offset + decoder.total_in();
        if decoder.total_out() != length {
            return Err(Damaged);
        }
    }
    if offset + hash.len_in_bytes() as u64 != file.get_ref().metadata()?.len() {
        return Err(Damaged);
    }
    Ok(())
}

pub(super) fn index(path: &Path, hash: gix::hash::Kind, max: usize) -> Result<std::path::PathBuf> {
    let mut source = BufReader::new(File::open(path)?);
    count(&mut source, hash, max as u64, UNPACKED)?;
    source.rewind()?;
    let mut entries = input::BytesToEntriesIter::new_from_header(
        source,
        input::Mode::Verify,
        input::EntryDataMode::Crc32,
        hash,
    )
    .map_err(|_| Damaged)?;
    let version = entries.version();
    let idx = path.with_extension("idx");
    let mut output = io::BufWriter::new(File::create_new(&idx)?);
    let result = gix_pack::index::write_data_iter_to_stream(
        Default::default(),
        || {
            let pack = data::File::at(path, hash)
                .map_err(io::Error::other)?
                .with_alloc_limit_bytes(Some(max));
            fn resolve(range: data::EntryRange, pack: &data::File) -> Option<&[u8]> {
                pack.entry_slice(range)
            }
            Ok((resolve, pack))
        },
        &mut entries,
        Some(1),
        &mut gix::progress::Discard,
        &mut output,
        &AtomicBool::new(false),
        hash,
        Some(max),
        version,
    )
    .map_err(|_| Damaged)?;
    output.flush()?;
    drop(output);
    drop(entries);
    let base = path.with_file_name(format!("pack-{}", result.data_hash));
    fs::rename(path, base.with_extension("pack"))?;
    fs::rename(idx, base.with_extension("idx"))?;
    Ok(base)
}
