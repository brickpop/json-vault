use crate::{Error, validation::MIB};

/// Trusted per-database policy.
/// Each setter replaces the previous setting. Construction checks the final values.
#[must_use = "Keep the returned Limits or chain the setters. Each setter returns a new policy."]
#[derive(Clone, Copy)]
pub struct Limits {
    pub(super) rows: usize,
    pub(super) selection_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            rows: 1_000_000,
            selection_bytes: 64 * MIB,
        }
    }
}

impl Limits {
    /// Maximum rows across all collections.
    pub fn max_rows(mut self, rows: usize) -> Self {
        self.rows = rows;
        self
    }

    /// Compact JSON bytes selected by `collect` or `collect_as`.
    /// `iter` and `update_many` return no bounded result.
    pub fn max_selection_bytes(mut self, bytes: usize) -> Self {
        self.selection_bytes = bytes;
        self
    }

    pub(super) fn validate(self) -> Result<(), Error> {
        if !(1..=1_000_000).contains(&self.rows) || !(1..=64 * MIB).contains(&self.selection_bytes)
        {
            return Err(Error::InvalidLimits);
        }
        Ok(())
    }
}
