use super::*;
use gix_pack::data::{self, entry::Header, input};
use std::{
    io::{BufReader, Read, Seek, Write},
    sync::atomic::AtomicBool,
};

pub(super) const MAX_COUNT: u32 = 2_000_000;
pub(super) const UNPACKED: u64 = 64 << 30;

pub(super) fn start<W: Write>(
    out: W,
    hash: gix::hash::Kind,
    count: usize,
) -> Result<gix::hash::io::Write<W>> {
    let count = u32::try_from(count).map_err(|_| Limits)?;
    let mut stream = gix::hash::io::Write::new(out, hash);
    stream.write_all(&data::header::encode(data::Version::V2, count))?;
    Ok(stream)
}

pub(super) fn finish<W: Write>(mut stream: gix::hash::io::Write<W>) -> Result<()> {
    let digest = stream.hash.try_finalize().map_err(|_| Damaged)?;
    stream.inner.write_all(digest.as_bytes())?;
    Ok(())
}

pub(super) fn entry(header: Header, bytes: &[u8], out: &mut impl Write) -> Result<()> {
    header.write_to(bytes.len() as u64, &mut *out)?;
    let mut encoder = gix::zlib::stream::deflate::Write::new(out, gix::zlib::Compression::DEFAULT);
    encoder.write_all(bytes)?;
    encoder.flush()?;
    Ok(())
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

pub(super) fn index(
    path: &Path,
    idx: &Path,
    hash: gix::hash::Kind,
    max: usize,
) -> Result<ObjectId> {
    let mut source = BufReader::new(File::open(path)?);
    count(&mut source, hash, max as u64, UNPACKED)?;
    source.rewind()?;
    let mut entries = input::BytesToEntriesIter::new_from_header(
        source,
        input::Mode::Verify,
        input::EntryDataMode::Crc32,
        hash,
    )
    .map_err(read_error)?;
    let version = entries.version();
    let mut output = io::BufWriter::new(File::create_new(idx)?);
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
    .map_err(read_error)?;
    output.flush()?;
    drop(output);
    drop(entries);
    Ok(result.data_hash)
}
