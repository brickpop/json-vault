use super::*;

type BodyResult<T> = std::result::Result<T, Failure>;

#[derive(Debug)]
pub(super) enum Failure {
    Limit,
    Full,
    Gzip,
    Timeout,
    Interrupted,
    Storage,
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        match error.raw_os_error() {
            Some(libc::ENOSPC | libc::EDQUOT) => Self::Full,
            _ => {
                eprintln!("lsond spool: {error}");
                Self::Storage
            }
        }
    }
}

impl From<tokio::task::JoinError> for Failure {
    fn from(_: tokio::task::JoinError) -> Self {
        Self::Storage
    }
}

impl Failure {
    pub(super) fn reply(self, origin: Option<&str>) -> Reply {
        let (status, body) = match self {
            Self::Limit => (StatusCode::PAYLOAD_TOO_LARGE, "Request body too large\n"),
            Self::Full => (StatusCode::INSUFFICIENT_STORAGE, "Insufficient storage\n"),
            Self::Gzip => (StatusCode::BAD_REQUEST, "Invalid gzip body\n"),
            Self::Timeout => (StatusCode::REQUEST_TIMEOUT, "Request body refused\n"),
            Self::Interrupted => (StatusCode::BAD_REQUEST, "Incomplete request body\n"),
            Self::Storage => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Request storage failed\n",
            ),
        };
        response(status, body, origin)
    }
}

pub(super) async fn admit(mut body: Incoming, root: &Path, gzip: bool) -> BodyResult<(File, u64)> {
    let root_path = root.to_owned();
    let input = timeout(body_total(), async move {
        let root = root_path;
        let mut output = tokio::task::spawn_blocking({
            let root = root.clone();
            move || tempfile::tempfile_in(root)
        })
        .await??;
        let mut total = 0u64;
        while let Some(frame) = timeout(body_idle(), body.frame())
            .await
            .map_err(|_| Failure::Timeout)?
        {
            if let Ok(data) = frame.map_err(|_| Failure::Interrupted)?.into_data() {
                total = total.checked_add(data.len() as u64).ok_or(Failure::Limit)?;
                if total > hooks::MAX_BODY {
                    return Err(Failure::Limit);
                }
                output = tokio::task::spawn_blocking({
                    let root = root.clone();
                    move || -> BodyResult<_> {
                        use std::io::Write;
                        if free_bytes(&root)? < min_free() {
                            return Err(Failure::Full);
                        }
                        output.write_all(&data)?;
                        Ok(output)
                    }
                })
                .await??;
            }
        }
        let output = tokio::task::spawn_blocking(move || -> BodyResult<_> {
            use std::io::{Seek, Write};
            output.flush()?;
            output.rewind()?;
            Ok(output)
        })
        .await??;
        Ok((File::from_std(output), total))
    })
    .await
    .map_err(|_| Failure::Timeout)??;
    if gzip {
        decode_gzip(input, root.to_owned()).await
    } else {
        Ok(input)
    }
}

pub(super) fn free_bytes(path: &Path) -> io::Result<u64> {
    let path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())?;
    let mut info = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    if unsafe { libc::statvfs(path.as_ptr(), info.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let info = unsafe { info.assume_init() };
    Ok(available_bytes(info.f_bavail, info.f_frsize))
}

fn available_bytes(blocks: impl Into<u64>, size: u64) -> u64 {
    blocks.into().saturating_mul(size)
}

#[test]
fn available_space_above_four_gib() {
    assert_eq!(available_bytes(2_097_152u32, 4096), 8u64 << 30);
}

async fn decode_gzip(input: (File, u64), root: PathBuf) -> BodyResult<(File, u64)> {
    let compressed = input.0.into_std().await;
    let (file, total) =
        tokio::task::spawn_blocking(move || decode_gzip_file(compressed, &root, hooks::MAX_BODY))
            .await??;
    Ok((File::from_std(file), total))
}

fn decode_gzip_file(compressed: fs::File, root: &Path, max: u64) -> BodyResult<(fs::File, u64)> {
    use std::io::{Read, Seek, Write};
    let mut reader = flate2::read::MultiGzDecoder::new(compressed);
    let mut output = tempfile::tempfile_in(root)?;
    let mut total = 0u64;
    let mut chunk = [0u8; 32 * 1024];
    loop {
        let read = reader.read(&mut chunk).map_err(|e| {
            if e.raw_os_error().is_some() {
                Failure::from(e)
            } else {
                Failure::Gzip
            }
        })?;
        if read == 0 {
            break;
        }
        total = total.checked_add(read as u64).ok_or(Failure::Limit)?;
        if total > max {
            return Err(Failure::Limit);
        }
        if free_bytes(root)? < min_free() {
            return Err(Failure::Full);
        }
        #[cfg(debug_assertions)]
        if std::env::var_os("LSOND_TEST_INFLATE_FULL").is_some() {
            return Err(io::Error::from_raw_os_error(libc::ENOSPC).into());
        }
        output.write_all(&chunk[..read])?;
    }
    output.rewind()?;
    Ok((output, total))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Seek, Write};

    #[test]
    fn inflated_body_stops_at_bound() {
        let root = tempfile::tempdir().unwrap();
        let compressed = tempfile::tempfile_in(root.path()).unwrap();
        let mut writer = flate2::write::GzEncoder::new(compressed, flate2::Compression::fast());
        writer.write_all(&[b'x'; 4096]).unwrap();
        let mut compressed = writer.finish().unwrap();
        compressed.rewind().unwrap();
        assert!(decode_gzip_file(compressed.try_clone().unwrap(), root.path(), 4095).is_err());
        compressed.rewind().unwrap();
        let (_, size) = decode_gzip_file(compressed, root.path(), 4096).unwrap();
        assert_eq!(size, 4096);
    }
}
