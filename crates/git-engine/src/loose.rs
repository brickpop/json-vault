use super::*;
use flate2::{Decompress, FlushDecompress, Status};
use std::io::{BufRead, BufReader, Read};

pub(super) struct Store {
    pub(super) objects: Dir,
    pub(super) remaining: u64,
}

impl Store {
    pub(super) fn new(objects: Dir) -> Self {
        Self {
            objects,
            remaining: 80 * MIB as u64,
        }
    }
    pub(super) fn load(&mut self, id: ObjectId, kind: Kind, cap: usize) -> Result<Vec<u8>> {
        #[cfg(all(target_os = "linux", any(test, feature = "test-hooks")))]
        hooks::request(id);
        let name = id.to_string();
        let (prefix, suffix) = name.split_at(2);
        let file = self.objects.dir(prefix)?.file(suffix)?;
        let length = file.metadata().map_err(|_| Io)?.len();
        self.remaining = self.remaining.checked_sub(length).ok_or(LimitExceeded)?;
        let input = file.take(length + 1);
        let mut reader = BufReader::new(input);
        let mut z = Decompress::new(true);
        let mut header = Vec::with_capacity(32);
        let mut done = false;
        let mut byte = [0];
        while header.last() != Some(&0) {
            require(!done)?;
            if header.len() == 32 {
                return Err(LimitExceeded);
            }
            let (n, end) = step(&mut reader, &mut z, &mut byte)?;
            done = end;
            header.extend_from_slice(&byte[..n]);
        }
        let (actual, size, _) = gix_object::decode::loose_header(&header).map_err(|_| Damaged)?;
        require(
            actual == kind && header == gix_object::encode::loose_header(kind, size).as_slice(),
        )?;
        if size > cap as u64 {
            return Err(LimitExceeded);
        }
        let mut payload = vec![0; size as usize];
        let mut offset = 0;
        while !done {
            // A scratch byte permits consuming the checksum while detecting excess output.
            let full = offset == payload.len();
            let out = if full {
                &mut byte[..]
            } else {
                &mut payload[offset..]
            };
            let (n, end) = step(&mut reader, &mut z, out)?;
            require(!full || n == 0)?;
            offset += n;
            done = end;
        }
        require(offset == payload.len() && z.total_in() == length)?;
        check_end(&mut reader)?;
        require(gix_object::compute_hash(SHA256, kind, &payload).map_err(|_| Damaged)? == id)?;
        Ok(payload)
    }
}
fn check_end(reader: &mut impl BufRead) -> Result<()> {
    require(reader.fill_buf().map_err(|_| Io)?.is_empty())
}

fn step(reader: &mut impl BufRead, z: &mut Decompress, out: &mut [u8]) -> Result<(usize, bool)> {
    let input = reader.fill_buf().map_err(|_| Io)?;
    let (before_in, before_out) = (z.total_in(), z.total_out());
    let status = z
        .decompress(input, out, FlushDecompress::None)
        .map_err(|_| Damaged)?;
    let used = (z.total_in() - before_in) as usize;
    let written = (z.total_out() - before_out) as usize;
    reader.consume(used);
    let done = status == Status::StreamEnd;
    require(done || used != 0 || written != 0)?;
    Ok((written, done))
}

#[test]
fn read_errors_during_inflation_and_excess_probe_are_io() {
    use std::io;

    struct Fail;
    impl Read for Fail {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("injected read failure"))
        }
    }

    let mut z = Decompress::new(true);
    assert_eq!(step(&mut BufReader::new(Fail), &mut z, &mut [0]), Err(Io));
    assert_eq!(check_end(&mut BufReader::new(Fail)), Err(Io));
}
