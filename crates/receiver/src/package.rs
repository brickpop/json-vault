//! Only public framing is visible here. A client must authenticate all tags.
use super::*;
use framing::Manifest;
use std::collections::BTreeMap;

fn require(ok: bool) -> Result<()> {
    if ok { Ok(()) } else { Err(Invalid) }
}
fn parse(e: framing::Error) -> Error {
    match e {
        framing::Error::LimitExceeded => Limit,
        framing::Error::Unsupported => Unsupported,
        framing::Error::Damaged => Invalid,
    }
}

#[derive(Default)]
struct Budget {
    rows: usize,
    bytes: usize,
}
impl Budget {
    fn add(&mut self, line: &[u8]) -> Result<()> {
        if self.rows >= 100_000 || line.len() > (64 << 20) - self.bytes {
            return Err(Limit);
        }
        self.rows += 1;
        self.bytes += line.len();
        Ok(())
    }
}

pub(super) fn check(vault: [u8; 16], package: &Package, parent: Option<Hash>) -> Result<Manifest> {
    let m = framing::manifest(&package.manifest).map_err(parse)?;
    require(framing::decode::<16>(&m.vault).map_err(parse)? == vault)?;
    require(
        m.parents
            .first()
            .map(|s| framing::decode::<32>(s))
            .transpose()
            .map_err(parse)?
            == parent,
    )?;
    require(m.files.len() == package.files.len() && !m.files.is_empty())?;
    let mut budget = Budget::default();
    for (file, (_, hash)) in package.files.iter().zip(&m.files) {
        let mut last = None;
        for line in file.split_inclusive(|b| *b == b'\n') {
            budget.add(line)?;
            let id = framing::envelope(line, &m.slots[0].0).map_err(parse)?.0;
            require(last.as_ref().is_none_or(|old| old < &id))?;
            last = Some(id);
        }
        require(sha(file) == framing::decode::<32>(hash).map_err(parse)?)?;
    }
    Ok(m)
}

pub(super) fn apply(base: &Package, s: &Save) -> Result<Package> {
    let old = framing::manifest(&base.manifest).map_err(parse)?;
    let new = framing::manifest(&s.manifest).map_err(parse)?;
    require(
        old.binding == new.binding
            && old.schema == new.schema
            && old.slots == new.slots
            && old.files.len() == new.files.len(),
    )?;
    let mut changes = s.changes.iter().peekable();
    let mut files = Vec::new();
    let mut budget = Budget::default();
    for (i, file) in base.files.iter().enumerate() {
        let mut rows = BTreeMap::new();
        for line in file.split_inclusive(|b| *b == b'\n') {
            let id = framing::envelope(line, &old.slots[0].0).map_err(parse)?.0;
            rows.insert(id, line);
        }
        while let Some(c) = changes.next_if(|c| c.collection as usize == i) {
            match &c.line {
                Some(line) => {
                    let id = framing::envelope(line, &new.slots[0].0).map_err(parse)?.0;
                    require(id == c.id)?;
                    require(rows.insert(id, line.as_slice()) != Some(line.as_slice()))?;
                }
                None => require(rows.remove(&c.id).is_some())?,
            }
        }
        let mut out = Vec::new();
        for line in rows.values() {
            budget.add(line)?;
            out.extend_from_slice(line);
        }
        files.push(out);
    }
    require(changes.next().is_none())?;
    let target = Package {
        manifest: s.manifest.clone(),
        files,
    };
    check(s.binding.vault, &target, Some(s.parent))?;
    require(target.fingerprint() == s.fingerprint)?;
    Ok(target)
}

#[test]
fn reconstructed_limits() {
    // Count across collections, including untouched lines and every LF.
    let mut budget = Budget::default();
    let line = vec![0; 1 << 20];
    for _ in 0..64 {
        budget.add(&line).unwrap();
    }
    assert_eq!(budget.add(b"\n"), Err(Limit));
    let mut budget = Budget::default();
    for _ in 0..100_000 {
        budget.add(b"\n").unwrap();
    }
    assert_eq!(budget.add(b"\n"), Err(Limit));
}
