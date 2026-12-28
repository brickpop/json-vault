//! A complete set of files at most one folder deep for one version.
pub(crate) type Files = std::collections::BTreeMap<String, Content>;

pub(crate) enum Content {
    Bytes(Vec<u8>),
    /// Use the file with this name from the selected parent.
    Unchanged,
}
