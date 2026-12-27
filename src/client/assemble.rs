use super::*;
use crate::{Row, Table, validation::charge};
use wire::{digest, line, ordinal};

fn same(a: &Table, b: &Table) -> bool {
    Arc::ptr_eq(&a.rows, &b.rows)
        || (a.rows.len() == b.rows.len()
            && a.rows
                .iter()
                .zip(b.rows.iter())
                .all(|((id, r), (old, s))| id == old && r.document == s.document))
}
pub(crate) fn equal(a: &State, b: &State) -> bool {
    a.tables
        .iter()
        .all(|(name, table)| same(table, &b.tables[name]))
}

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

fn preflight(state: &State, approve: impl Fn(&str, &str) -> bool) -> Result<Vec<usize>> {
    bounded(state.budget.rows, state.limits.rows.min(100_000))?;
    for (name, table) in &state.tables {
        for id in table.rows.keys() {
            if !approve(name, id) {
                return Err(DisclosureDenied);
            }
        }
    }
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
    #[cfg(test)]
    trace::sealed();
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
    base: Option<&VerifiedBase>,
    parent: Parent,
    approve: impl Fn(&str, &str) -> bool,
) -> Result<Candidate> {
    let sizes = preflight(state, approve)?;
    let mut manifest = Manifest {
        format: 2,
        vault: hex(keys.vault),
        schema: state.version,
        binding: serialization::binding(state),
        suite: 1,
        parents: parent.ids(),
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
        let old = base.map(|b| (&b.saved.tables[name], b.files.blobs[i].as_slice()));
        let (file, hash) = if let Some(b) = base
            && same(table, &b.saved.tables[name])
        {
            (b.files.blobs[i].clone(), b.manifest.files[i].1.clone())
        } else {
            let file = changed_file(&manifest, &keys.key, i, table, old, sizes[i])?;
            let hash = digest(&file);
            (file, hash)
        };
        manifest.files[i].1 = hash;
        blobs.push(file);
        #[cfg(test)]
        trace::output();
    }
    manifest.sign(&keys.key)?;
    let manifest = line(&manifest);
    #[cfg(test)]
    trace::output();
    Ok(Candidate(MemoryFiles { manifest, blobs }))
}

#[cfg(test)]
mod tests;
