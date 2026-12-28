//! Change only opened entries. A path-based chmod could follow a replaced link.
use super::{Result, Unsupported};
use rustix::fs::{self, AtFlags, Dir, FileType, Mode, OFlags};
use rustix::io::Errno;
use std::{
    fs::File,
    io,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
};

pub(super) fn restrict(file: &File) -> Result<()> {
    let meta = file.metadata()?;
    if !meta.is_dir() {
        if !meta.is_file() {
            return Err(Unsupported);
        }
        // A local Git clone can share its object files with the source.
        if meta.nlink() > 1 {
            return Ok(());
        }
    }
    let wanted = meta.mode() & 0o700;
    if meta.mode() & 0o7777 != wanted {
        // A readable vault can live on a read-only filesystem.
        let _ = chmod(file, wanted);
    }
    Ok(())
}

fn chmod(file: &File, mode: u32) -> Result<()> {
    #[cfg(test)]
    crate::vault::faults::hit("chmod")?;
    file.set_permissions(std::fs::Permissions::from_mode(mode))?;
    Ok(())
}

const READ: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);

/// Open is lock-free. A writer may have retired a temporary entry between
/// enumeration and lookup. Other lookup errors fail the open.
pub(crate) fn repair(path: &Path) -> Result<()> {
    let root = File::from(
        fs::open(path, READ | OFlags::DIRECTORY, Mode::empty()).map_err(io::Error::from)?,
    );
    restrict(&root)?;
    let mut stack = vec![Dir::new(root).map_err(io::Error::from)?];
    while let Some(dir) = stack.last_mut() {
        let Some(entry) = dir.read() else {
            stack.pop();
            continue;
        };
        let entry = entry.map_err(io::Error::from)?;
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        let parent = dir.fd().map_err(io::Error::from)?;
        let stat = match fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
            Err(Errno::NOENT) => continue,
            result => result.map_err(io::Error::from)?,
        };
        let flags = match FileType::from_raw_mode(stat.st_mode) {
            FileType::Directory => READ | OFlags::DIRECTORY,
            FileType::RegularFile if stat.st_nlink > 1 || stat.st_mode & 0o7077 == 0 => continue,
            FileType::RegularFile => READ,
            _ => return Err(Unsupported),
        };
        let file = match fs::openat(parent, name, flags, Mode::empty()) {
            Err(Errno::NOENT) => continue,
            Err(Errno::LOOP) => return Err(Unsupported),
            result => File::from(result.map_err(io::Error::from)?),
        };
        restrict(&file)?;
        if flags.contains(OFlags::DIRECTORY) {
            stack.push(Dir::new(file).map_err(io::Error::from)?);
        }
    }
    Ok(())
}
