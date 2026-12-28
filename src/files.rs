//! A complete set of flat files for one version.
pub(crate) type Files = std::collections::BTreeMap<String, Content>;

pub(crate) enum Content {
    Bytes(Vec<u8>),
    /// Use the file with this name from the selected parent.
    Unchanged,
}
