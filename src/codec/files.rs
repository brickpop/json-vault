//! Translate between the manifest's collection order and flat storage names.
use super::*;

pub(crate) const HEADER: &str = "manifest";

pub(super) fn filename(collection: &str) -> String {
    format!("{collection}.jsonl")
}

pub(crate) struct Layout {
    pub(super) manifest: Vec<u8>,
    pub(super) names: Vec<String>,
    pub limit: usize,
    pub encrypted: bool,
}

impl Layout {
    pub fn new(manifest: Vec<u8>, rows: usize) -> Result<Self> {
        let (collections, encrypted) = inventory(&manifest)?;
        let mut names = Vec::with_capacity(collections.len());
        for name in collections {
            crate::schema::check_collection(&name).map_err(|_| Damaged)?;
            names.push(filename(&name));
        }
        Ok(Self {
            manifest,
            names,
            limit: stored_limit(rows, encrypted),
            encrypted,
        })
    }

    pub fn names(&self) -> &[String] {
        &self.names
    }

    pub fn image(self, mut files: BTreeMap<String, Vec<u8>>) -> Result<Image> {
        require(files.len() == self.names.len())?;
        let mut left = self.limit;
        let mut blobs = Vec::with_capacity(files.len());
        for name in self.names {
            let bytes = files.remove(&name).ok_or(Damaged)?;
            left = left.checked_sub(bytes.len()).ok_or(VaultError::Limits)?;
            blobs.push(bytes.into());
        }
        Ok(Image {
            manifest: self.manifest,
            blobs,
        })
    }
}

pub(crate) struct Parent<'a> {
    pub id: &'a str,
    pub view: &'a View,
    pub manifest: &'a [u8],
}

// A clean local collection can still differ from the selected parent.
fn changed<'a>(view: &'a View, parent: &View) -> Result<BTreeSet<&'a String>> {
    require(view.0.binding == parent.0.binding)?;
    let mut changed = BTreeSet::new();
    for (name, table) in &view.0.tables {
        let old = &parent.0.tables.get(name).ok_or(Damaged)?.rows;
        let new = &table.rows;
        if !Arc::ptr_eq(old, new)
            && (old.len() != new.len()
                || old.iter().zip(new.iter()).any(|((a, x), (b, y))| {
                    a != b || (!Arc::ptr_eq(x, y) && x.document != y.document)
                }))
        {
            changed.insert(name);
        }
    }
    Ok(changed)
}

pub(crate) fn encode(
    keys: Option<&Keys>,
    view: &View,
    parent: Option<Parent<'_>>,
    read: impl FnMut(&str, usize) -> Result<Vec<u8>>,
) -> Result<Files> {
    let id = parent.as_ref().map(|p| p.id);
    let base = match &parent {
        Some(p) if version(p.manifest)? == view.0.version => Some(p),
        _ => None,
    };
    let changed = base.map(|p| changed(view, p.view)).transpose()?;
    match keys {
        Some(keys) => assemble::encode(keys, &view.0, id, base, changed.as_ref(), read),
        None => plain::encode_view(view, base.map(|p| p.manifest), changed.as_ref()),
    }
}

pub(crate) fn take_manifest(mut files: Files) -> Vec<u8> {
    let Some(Content::Bytes(bytes)) = files.remove(HEADER) else {
        unreachable!("encoded files include a manifest")
    };
    bytes
}
