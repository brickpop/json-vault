use super::*;
use crate::{Row, Table, validation::charge};
use wire::{digest, line, ordinal};

fn line_len(id: &str, size: usize) -> Result<usize> {
    bounded(size, MIB)?;
    // Slot and nonce are fixed-width hex. The tag adds 16 bytes before base64url.
    let framing = line(&(id, 1, "0".repeat(32), "0".repeat(48), "")).len();
    let mut total = framing;
    charge(
        &mut total,
        base64::encoded_len(size + 16, false).ok_or(LimitExceeded)?,
        MIB,
    )?;
    Ok(total)
}

fn preflight(state: &State) -> Result<Vec<usize>> {
    bounded(state.budget.rows, state.limits.rows.min(100_000))?;
    let mut total = 0;
    let mut sizes = Vec::with_capacity(state.tables.len());
    for table in state.tables.values() {
        let start = total;
        for (id, row) in table.rows.iter() {
            charge(&mut total, line_len(id, row.cost.encoded)?, 64 * MIB)?;
        }
        sizes.push(total - start);
    }
    Ok(sizes)
}

fn seal_row(m: &Manifest, key: &Secret, i: usize, id: &str, row: &Row) -> Result<Vec<u8>> {
    let nonce = crypto::random::<24>()?;
    let payload = Zeroizing::new(serialization::encode(row.document.clone()));
    require(payload.len() == row.cost.encoded)?;
    let encrypted = crypto::seal(key, &nonce, &payload, &m.row_aad(i, id))?;
    Ok(line(&(id, 1, &m.slots[0].0, nonce, encrypted)))
}

// The previous table and lines were verified together. Advance both in lockstep.
fn changed_file(
    m: &Manifest,
    key: &Secret,
    i: usize,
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
            file.extend_from_slice(&seal_row(m, key, i, id, row)?);
        }
    }
    require(file.len() == size)?;
    Ok(file)
}

pub(super) fn encode(
    keys: &Keys,
    state: &State,
    previous: Option<([u8; 32], &View, &Image)>,
) -> Result<Image> {
    let sizes = preflight(state)?;
    let binding = serialization::binding(state);
    if let Some((_, base, files)) = previous
        && (serialization::binding(&base.0) != binding || files.blobs.len() != state.tables.len())
    {
        return Err(Binding);
    }
    let mut manifest = Manifest {
        format: 2,
        vault: hex(keys.vault),
        schema: state.version,
        binding,
        suite: 1,
        parents: previous.map(|(id, _, _)| hex(id)).into_iter().collect(),
        slots: [keys.slot.clone()],
        files: (0..sizes.len())
            .map(|i| (ordinal(i), "0".repeat(64)))
            .collect(),
        nonce: "0".repeat(48),
        tag: Some("0".repeat(22)),
    };
    bounded(line(&manifest).len(), MANIFEST)?;
    let mut blobs = Vec::with_capacity(sizes.len());
    for (i, (name, table)) in state.tables.iter().enumerate() {
        let old =
            previous.map(|(_, view, files)| (&view.0.tables[name], files.blobs[i].as_slice()));
        let file = changed_file(&manifest, &keys.key, i, table, old, sizes[i])?;
        manifest.files[i].1 = digest(&file);
        blobs.push(file);
    }
    manifest.sign(&keys.key)?;
    let manifest = line(&manifest);
    Ok(Image { manifest, blobs })
}

#[cfg(test)]
mod tests;
