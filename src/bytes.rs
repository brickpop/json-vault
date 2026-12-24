//! One opaque manifest and contiguous numbered files, all from one pinned set.
pub(crate) use json_vault_storage::{DATA, MANIFEST, SLOTS};
use std::io::Read;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Fault {
    Source,
    Limit,
}
pub(crate) type Result<T> = std::result::Result<T, Fault>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    Manifest,
    Collection(u16),
}
pub(crate) trait Files {
    fn count(&self) -> Result<usize>;
    fn reader(&self, part: Part) -> Result<impl Read + '_>;
}
pub(crate) trait Stage: Sized {
    type Files: Files;
    fn begin(&mut self, slot: u16) -> Result<()>;
    fn push(&mut self, bytes: &[u8]) -> Result<()>;
    fn end(&mut self) -> Result<()>;
    fn finish(self, manifest: Vec<u8>) -> Result<Self::Files>;
}

#[cfg(all(
    feature = "local-git",
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
pub(crate) use json_vault_git_engine::MemoryFiles;
#[cfg(not(all(
    feature = "local-git",
    any(target_os = "linux", target_os = "macos", target_os = "windows")
)))]
pub(crate) struct MemoryFiles {
    pub(crate) manifest: Vec<u8>,
    pub(crate) blobs: Vec<Vec<u8>>,
}

impl Files for MemoryFiles {
    fn count(&self) -> Result<usize> {
        Ok(self.blobs.len())
    }
    fn reader(&self, part: Part) -> Result<impl Read + '_> {
        let bytes = match part {
            Part::Manifest => &self.manifest,
            Part::Collection(slot) => self.blobs.get(usize::from(slot)).ok_or(Fault::Source)?,
        };
        Ok(bytes.as_slice())
    }
}

pub(crate) struct MemoryStage {
    blobs: Vec<Vec<u8>>,
    current: Option<Vec<u8>>,
    remaining: usize,
}

impl MemoryStage {
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "standalone codec build without the Git caller")
    )]
    pub(crate) fn new() -> Self {
        Self {
            blobs: vec![],
            current: None,
            remaining: DATA,
        }
    }
}

impl Stage for MemoryStage {
    type Files = MemoryFiles;

    fn begin(&mut self, slot: u16) -> Result<()> {
        if self.current.is_some() || usize::from(slot) != self.blobs.len() {
            return Err(Fault::Source);
        }
        if self.blobs.len() == SLOTS {
            return Err(Fault::Limit);
        }
        self.current = Some(vec![]);
        Ok(())
    }

    fn push(&mut self, bytes: &[u8]) -> Result<()> {
        let file = self.current.as_mut().ok_or(Fault::Source)?;
        self.remaining = self
            .remaining
            .checked_sub(bytes.len())
            .ok_or(Fault::Limit)?;
        file.extend_from_slice(bytes);
        Ok(())
    }

    fn end(&mut self) -> Result<()> {
        self.blobs.push(self.current.take().ok_or(Fault::Source)?);
        Ok(())
    }

    fn finish(self, manifest: Vec<u8>) -> Result<MemoryFiles> {
        if self.current.is_some() {
            return Err(Fault::Source);
        }
        if manifest.len() > MANIFEST {
            return Err(Fault::Limit);
        }
        Ok(MemoryFiles {
            manifest,
            blobs: self.blobs,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_complete_contiguous_files_can_finish() {
        let mut stage = MemoryStage::new();
        assert_eq!(stage.begin(1), Err(Fault::Source));
        assert_eq!(stage.push(b"x"), Err(Fault::Source));
        assert_eq!(stage.end(), Err(Fault::Source));
        stage.begin(0).unwrap();
        assert_eq!(stage.begin(0), Err(Fault::Source));
        assert!(matches!(stage.finish(vec![]), Err(Fault::Source)));
    }

    #[test]
    fn staging_bounds_apply_across_files() {
        let mut stage = MemoryStage::new();
        stage.remaining = 3;
        stage.begin(0).unwrap();
        stage.push(b"ab").unwrap();
        stage.end().unwrap();
        stage.begin(1).unwrap();
        stage.push(b"c").unwrap();
        assert_eq!(stage.push(b"d"), Err(Fault::Limit));
    }

    fn completed(slots: u16) -> MemoryStage {
        let mut stage = MemoryStage::new();
        for slot in 0..slots {
            stage.begin(slot).unwrap();
            stage.end().unwrap();
        }
        stage
    }

    #[test]
    fn manifest_size_boundary() {
        let files = completed(1).finish(vec![0; MANIFEST]).unwrap();
        assert_eq!(files.manifest.len(), MANIFEST);
        assert!(matches!(
            completed(1).finish(vec![0; MANIFEST + 1]),
            Err(Fault::Limit)
        ));
    }

    #[test]
    fn slot_count_boundary() {
        assert_eq!(completed(256).finish(vec![]).unwrap().count().unwrap(), 256);
        assert_eq!(completed(256).begin(256), Err(Fault::Limit));
    }
}
