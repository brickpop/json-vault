use crate::{Error, validation::MIB};

/// Trusted per-database policy.
/// Each setter replaces the previous setting. Construction checks the final values.
#[must_use = "Keep the returned Limits or chain the setters. Each setter returns a new policy."]
#[derive(Clone, Copy)]
pub struct Limits {
    pub(super) rows: usize,
    pub(super) matches: usize,
    pub(super) selection_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            rows: 100_000,
            matches: 10_000,
            selection_bytes: 8 * MIB,
        }
    }
}

impl Limits {
    /// Maximum rows across all collections.
    pub fn max_rows(mut self, rows: usize) -> Self {
        self.rows = rows;
        self
    }

    /// Maximum rows in `collect`, `collect_as` and `update_many`; not `iter`.
    pub fn max_matches(mut self, matches: usize) -> Self {
        self.matches = matches;
        self
    }

    /// Compact JSON bytes selected by `collect`, `collect_as` or `update_many`,
    /// and separately of rows written by `update_many`. `iter` has no limit.
    pub fn max_selection_bytes(mut self, bytes: usize) -> Self {
        self.selection_bytes = bytes;
        self
    }

    pub(super) fn validate(self) -> Result<(), Error> {
        if !(1..=1_000_000).contains(&self.rows)
            || !(1..=1_000_000).contains(&self.matches)
            || !(1..=64 * MIB).contains(&self.selection_bytes)
        {
            return Err(Error::InvalidLimits);
        }
        Ok(())
    }
}
