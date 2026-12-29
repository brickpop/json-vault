use super::*;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
type Parts = BTreeMap<u8, [u8; 32]>;
pub(crate) type Digests = BTreeMap<String, Parts>;

pub(super) fn path(name: &str, n: u8) -> String {
    format!("{name}/{n:02x}.jsonl")
}
fn split(path: &str) -> Result<(&str, u8)> {
    let (name, file) = path.split_once('/').ok_or(Damaged)?;
    Ok((
        name,
        decode::<1>(file.strip_suffix(".jsonl").ok_or(Damaged)?)?[0],
    ))
}
// Exactly the bytes produced by sha256sum in filename order.
fn digest(parts: &Parts) -> [u8; 32] {
    let mut list = Sha256::new();
    for (n, hash) in parts {
        list.update(format!("{}  {n:02x}.jsonl\n", hex(hash)))
    }
    list.finalize().into()
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    id: String,
    body: String,
}
fn envelope(line: &[u8]) -> Result<Envelope> {
    bounded(line.len(), 2 * MIB)?;
    let e: Envelope = serde_json::from_slice(line).map_err(|_| Damaged)?;
    bounded(e.id.len(), 256)?;
    require(!e.id.is_empty() && serde_json::to_vec(&e).map_err(|_| Damaged)? == line)?;
    Ok(e)
}
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(super) fn check_envelope(line: &[u8]) {
    envelope(line).unwrap();
}
fn lines(bytes: &[u8]) -> Result<impl Iterator<Item = &[u8]>> {
    Ok(bytes
        .strip_suffix(b"\n")
        .ok_or(Damaged)?
        .split(|b| *b == b'\n'))
}
impl Layout {
    pub fn paths<'a>(&self, paths: impl Iterator<Item = &'a String>) -> Result<()> {
        for path in paths {
            let (name, _) = split(path)?;
            require(self.collections.contains_key(name))?;
        }
        Ok(())
    }
    pub fn open(
        &self,
        schema: DbSchema,
        limits: Limits,
        read_files: impl FnOnce() -> Result<BTreeMap<String, Vec<u8>>>,
    ) -> Result<(Database, Digests)> {
        let mut load = Load::new(schema, limits, self.version, &self.binding)?;
        require(self.collections.keys().eq(load.state.tables.keys()))?;
        let mut files = read_files()?;
        let mut digests = Digests::new();
        for (path, bytes) in &files {
            let (name, n) = split(path)?;
            digests
                .entry(name.into())
                .or_default()
                .insert(n, Sha256::digest(bytes).into());
        }
        for (name, expected) in &self.collections {
            let parts = digests.entry(name.clone()).or_default();
            require(digest(parts) == *expected)?;
            for &n in parts.keys() {
                let bytes = files.remove(&path(name, n)).ok_or(Damaged)?;
                let mut previous = String::new();
                for line in lines(&bytes)? {
                    if let Some(keys) = &self.keys {
                        let e = envelope(line)?;
                        let raw = decrypt(
                            &keys.key,
                            &unpack(&e.body)?,
                            &keys.row_aad(self.version, name, &e.id),
                        )?;
                        load.row(name, &raw, n, Some(&e.id), &mut previous)?;
                    } else {
                        load.row(name, line, n, None, &mut previous)?;
                    }
                }
            }
        }
        require(files.is_empty())?;
        Ok((load.finish()?, digests))
    }
}

pub(crate) struct Parent<'a> {
    pub id: &'a str,
    pub view: &'a View,
    // None when the in-memory base has undergone a schema upgrade.
    pub digests: Option<&'a Digests>,
}

#[derive(Default)]
struct Part<'a> {
    rows: Vec<(&'a str, &'a Value, bool)>,
    changed: bool,
}
impl Part<'_> {
    fn write(&self, keys: Option<&Keys>, version: u32, name: &str, old: &[u8]) -> Result<Vec<u8>> {
        let mut reuse = BTreeMap::new();
        if !old.is_empty() {
            for line in lines(old)? {
                reuse.insert(envelope(line)?.id, line);
            }
        }
        let mut bytes = Vec::new();
        for &(id, doc, same) in &self.rows {
            match keys {
                None => bytes.extend(serialization::encode(doc.clone())),
                Some(_) if same => bytes.extend_from_slice(reuse.get(id).ok_or(Damaged)?),
                Some(k) => {
                    let raw = Zeroizing::new(serialization::encode(doc.clone()));
                    let body = seal(&k.key, &raw, &k.row_aad(version, name, id))?;
                    serde_json::to_writer(
                        &mut bytes,
                        &Envelope {
                            id: id.into(),
                            body,
                        },
                    )
                    .map_err(|_| Damaged)?;
                }
            }
            bytes.push(b'\n');
        }
        Ok(bytes)
    }
}

pub(crate) fn encode(
    keys: Option<&Keys>,
    view: &View,
    parent: Option<Parent<'_>>,
    mut read: impl FnMut(&str, usize) -> Result<Vec<u8>>,
) -> Result<(Files, Digests)> {
    let state = &view.0;
    let mut files = Files::new();
    let mut digests = Digests::new();
    let mut collections = BTreeMap::new();
    let mut left = stored_limit(state.limits.rows, keys.is_some());
    let base = parent
        .as_ref()
        .and_then(|p| p.digests.map(|d| (&p.view.0, d)));
    for (name, table) in &state.tables {
        let mut parts = Parts::new();
        let mut grouped = BTreeMap::new();
        let old = if let Some((prior, hashes)) = base {
            require(prior.binding == state.binding)?;
            parts = hashes.get(name).ok_or(Damaged)?.clone();
            Some(&prior.tables.get(name).ok_or(Damaged)?.rows)
        } else {
            None
        };
        if !old.is_some_and(|rows| Arc::ptr_eq(rows, &table.rows)) {
            // Compare against the actual parent, independently of local dirty flags.
            for (id, row) in table.rows.iter() {
                let same = old
                    .and_then(|rows| rows.get(id))
                    .is_some_and(|r| Arc::ptr_eq(row, r) || r.document == row.document);
                let part = grouped.entry(bucket(id)).or_insert_with(Part::default);
                part.changed |= !same;
                part.rows.push((id, &row.document, same));
            }
            if let Some(rows) = old {
                for id in rows.keys().filter(|id| !table.rows.contains_key(*id)) {
                    grouped.entry(bucket(id)).or_default().changed = true;
                }
            }
        }
        for (n, part) in grouped.into_iter().filter(|(_, part)| part.changed) {
            let previous = parts.remove(&n);
            if part.rows.is_empty() {
                continue;
            }
            let file = path(name, n);
            let mut old = Vec::new();
            if keys.is_some() && part.rows.iter().any(|r| r.2) {
                old = read(&file, left)?;
                left = left.checked_sub(old.len()).ok_or(VaultError::Limits)?;
                require(<[u8; 32]>::from(Sha256::digest(&old)) == previous.ok_or(Damaged)?)?;
            }
            let bytes = part.write(keys, state.version, name, &old)?;
            parts.insert(n, Sha256::digest(&bytes).into());
            files.insert(file, Content::Bytes(bytes));
        }
        for &n in parts.keys() {
            files.entry(path(name, n)).or_insert(Content::Unchanged);
        }
        collections.insert(name, hex(digest(&parts)));
        digests.insert(name.clone(), parts);
    }
    let mut m = json!({"collections":collections,"fingerprint":state.binding,"format":1,"schema":state.version});
    if let Some(keys) = keys {
        keys.sign(&mut m, parent.map(|p| p.id))?;
    }
    let mut raw = serialization::encode(m);
    raw.push(b'\n');
    bounded(raw.len(), MANIFEST)?;
    files.insert(HEADER.into(), Content::Bytes(raw));
    Ok((files, digests))
}
