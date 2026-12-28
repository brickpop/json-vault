use super::*;
use crate::{Row, Table, validation::charge};
use wire::{digest, line};

fn line_len(id: &str, size: usize) -> Result<usize> {
    bounded(size, MIB)?;
    // Slot and nonce are fixed-width hex. The tag adds 16 bytes before base64url.
    let framing = line(&(id, 1, "0".repeat(32), "0".repeat(48), "")).len();
    let mut total = framing;
    charge(
        &mut total,
        base64::encoded_len(size + 16, false).ok_or(VaultError::Limits)?,
        2 * MIB,
    )?;
    Ok(total)
}

fn preflight(
    state: &State,
    changed: Option<&std::collections::BTreeSet<&String>>,
) -> Result<Vec<usize>> {
    bounded(state.budget.rows, state.limits.rows)?;
    let mut total = 0;
    let mut sizes = Vec::with_capacity(state.tables.len());
    for (name, table) in &state.tables {
        if changed.is_some_and(|set| !set.contains(name)) {
            sizes.push(0);
            continue;
        }
        let start = total;
        for (id, row) in table.rows.iter() {
            charge(
                &mut total,
                line_len(id, row.cost.encoded)?,
                stored_limit(state.limits.rows, true),
            )?;
        }
        sizes.push(total - start);
    }
    Ok(sizes)
}

fn seal_row(m: &Manifest, key: &Secret, name: &str, id: &str, row: &Row) -> Result<Vec<u8>> {
    let nonce = crypto::random::<24>()?;
    let payload = Zeroizing::new(serialization::encode(row.document.clone()));
    require(payload.len() == row.cost.encoded)?;
    let encrypted = crypto::seal(key, &nonce, &payload, &m.row_aad(name, id))?;
    Ok(line(&(id, 1, &m.slots[0].0, nonce, encrypted)))
}

// The previous table and lines were verified together. Advance both in lockstep.
fn changed_file(
    m: &Manifest,
    key: &Secret,
    name: &str,
    table: &Table,
    previous: Option<(&Table, &[u8])>,
    size: usize,
) -> Result<Vec<u8>> {
    let mut saved = previous
        .into_iter()
        .flat_map(|(old, data)| old.rows.iter().zip(wire::lines(data)))
        .peekable();
    let mut file = Vec::with_capacity(size);
    for (id, row) in table.rows.iter() {
        while saved.peek().is_some_and(|((prior, _), _)| *prior < id) {
            saved.next();
        }
        if let Some(((prior, original), raw)) = saved.peek()
            && *prior == id
            && original.document == row.document
        {
            file.extend_from_slice(raw);
        } else {
            file.extend_from_slice(&seal_row(m, key, name, id, row)?);
        }
    }
    require(file.len() == size)?;
    Ok(file)
}

pub(super) fn encode(
    keys: &Keys,
    state: &State,
    parent: Option<&str>,
    base: Option<&Parent<'_>>,
    changed: Option<&BTreeSet<&String>>,
    mut read: impl FnMut(&str, usize) -> Result<Vec<u8>>,
) -> Result<Files> {
    let binding = serialization::binding(state);
    let sizes = preflight(state, changed)?;
    let mut manifest = Manifest {
        format: 2,
        vault: hex(keys.vault),
        schema: state.version,
        binding,
        suite: 1,
        parents: parent.into_iter().map(str::to_owned).collect(),
        slots: [keys.slot.clone()],
        files: state
            .tables
            .keys()
            .map(|name| (name.clone(), String::new()))
            .collect(),
        nonce: "0".repeat(48),
        tag: Some("0".repeat(22)),
    };
    bounded(line(&manifest).len(), MANIFEST)?;
    let old_manifest = base.map(|p| framing::manifest(p.manifest)).transpose()?;
    if let Some(old) = &old_manifest {
        require(old.files.iter().map(|f| &f.0).eq(state.tables.keys()))?;
    }
    let mut left = stored_limit(state.limits.rows, true);
    let mut files = Files::new();
    for (i, (name, table)) in state.tables.iter().enumerate() {
        let path = filename(name);
        let data;
        let previous = if let (Some(p), Some(old)) = (base, &old_manifest) {
            if changed.is_some_and(|set| !set.contains(name)) {
                manifest.files[i].1.clone_from(&old.files[i].1);
                files.insert(path, Content::Unchanged);
                continue;
            }
            data = read(&path, left)?;
            left = left.checked_sub(data.len()).ok_or(VaultError::Limits)?;
            // Authenticate the reread bytes before reusing any sealed row.
            require(digest(&data) == old.files[i].1)?;
            Some((&p.view.0.tables[name], data.as_slice()))
        } else {
            None
        };
        let file = changed_file(&manifest, &keys.key, name, table, previous, sizes[i])?;
        manifest.files[i].1 = digest(&file);
        files.insert(path, Content::Bytes(file));
    }
    manifest.sign(&keys.key)?;
    let manifest = line(&manifest);
    bounded(manifest.len(), MANIFEST)?;
    files.insert(HEADER.into(), Content::Bytes(manifest));
    Ok(files)
}

#[cfg(test)]
mod tests;
