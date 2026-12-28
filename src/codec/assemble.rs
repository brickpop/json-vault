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
    previous: Option<(CommitId, &View, &Image)>,
) -> Result<Image> {
    let binding = serialization::binding(state);
    let parent = previous.map(|(id, _, _)| id.to_string());
    let previous = previous.filter(|(_, _, image)| version(image) == Ok(state.version));
    if let Some((_, base, files)) = previous
        && (serialization::binding(&base.0) != binding || files.blobs.len() != state.tables.len())
    {
        return Err(Damaged);
    }
    let changed: std::collections::BTreeSet<_> = state.dirty.iter().map(|k| &k.0).collect();
    let sizes = preflight(state, previous.map(|_| &changed))?;
    let mut manifest = Manifest {
        format: 2,
        vault: hex(keys.vault),
        schema: state.version,
        binding,
        suite: 1,
        parents: parent.into_iter().collect(),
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
    let old_manifest = previous
        .map(|(_, _, image)| framing::manifest(&image.manifest))
        .transpose()?;

    let mut blobs = Vec::with_capacity(sizes.len());
    for (i, (name, table)) in state.tables.iter().enumerate() {
        if let (Some((_, _, image)), Some(old)) = (previous, &old_manifest)
            && !changed.contains(name)
        {
            manifest.files[i].1.clone_from(&old.files[i].1);
            blobs.push(image.blobs[i].clone());
            continue;
        }
        let old = if let (Some((_, view, files)), Some(old)) = (previous, &old_manifest) {
            let data = files.blobs[i].as_slice();
            // The manifest was authenticated at open. Check the reread bytes
            // against it before any old line enters the new signed image.
            require(old.files[i].0 == *name && digest(data) == old.files[i].1)?;
            Some((&view.0.tables[name], data))
        } else {
            None
        };
        let file = changed_file(&manifest, &keys.key, name, table, old, sizes[i])?;
        manifest.files[i].1 = digest(&file);
        blobs.push(file.into());
    }
    manifest.sign(&keys.key)?;
    let manifest = line(&manifest);
    bounded(manifest.len(), MANIFEST)?;
    Ok(Image { manifest, blobs })
}

#[cfg(test)]
mod tests;
