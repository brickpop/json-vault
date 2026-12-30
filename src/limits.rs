use crate::{Error, validation::MIB};

pub(crate) const MAX_ROWS: usize = 1_000_000;

/// Trusted per-database policy. Defaults: 1,000,000 rows, 64 MiB per
/// collected result and 1.5 GB estimated row and index memory. The encoded database
/// is also capped at 256 MiB and each document at 1 MiB.
/// The estimate excludes temporary memory used to check uniqueness on open
/// and at each upgrade step. Each check holds one field’s set of borrowed values at a time.
/// Each setter replaces the previous setting. Construction checks the final values.
#[must_use = "Keep the returned Limits or chain the setters. Each setter returns a new policy."]
#[derive(Clone, Copy)]
pub struct Limits {
    pub(super) rows: usize,
    pub(super) selection_bytes: usize,
    pub(super) memory_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            rows: MAX_ROWS,
            selection_bytes: 64 * MIB,
            memory_bytes: crate::validation::MEMORY_CEILING,
        }
    }
}

impl Limits {
    /// Maximum rows across all collections, from 1 to 1,000,000.
    pub fn max_rows(mut self, rows: usize) -> Self {
        self.rows = rows;
        self
    }

    /// Compact JSON bytes selected by `collect` or `collect_as`, from 1 to 64 MiB.
    /// `iter` and `update_many` return no bounded result.
    pub fn max_selection_bytes(mut self, bytes: usize) -> Self {
        self.selection_bytes = bytes;
        self
    }

    /// Estimated memory for validated rows, lists, objects and indexes.
    /// Counter maps are excluded from estimated_memory and bounded by the number of target rows.
    /// Set this from 1 byte to 1.5 GB. The estimate is not a process RSS cap.
    pub fn max_memory_bytes(mut self, bytes: usize) -> Self {
        self.memory_bytes = bytes;
        self
    }

    pub(super) fn validate(self) -> Result<(), Error> {
        if !(1..=MAX_ROWS).contains(&self.rows)
            || !(1..=64 * MIB).contains(&self.selection_bytes)
            || !(1..=crate::validation::MEMORY_CEILING).contains(&self.memory_bytes)
        {
            return Err(Error::InvalidLimits);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_policy_and_ceiling_are_exact() {
        let defaults = Limits::default();
        assert_eq!(defaults.rows, MAX_ROWS);
        assert_eq!(defaults.selection_bytes, 64 * MIB);
        assert_eq!(defaults.memory_bytes, 1_500_000_000);
        assert!(defaults.validate().is_ok());
        assert_eq!(
            Limits::default().max_rows(MAX_ROWS + 1).validate(),
            Err(Error::InvalidLimits)
        );
        assert_eq!(
            Limits::default()
                .max_selection_bytes(64 * MIB + 1)
                .validate(),
            Err(Error::InvalidLimits)
        );
        assert_eq!(
            Limits::default().max_memory_bytes(1_500_000_001).validate(),
            Err(Error::InvalidLimits)
        );
    }
}
