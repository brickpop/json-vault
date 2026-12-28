//! Plain digests detect inconsistencies without authenticating the manifest.
use super::*;
use crate::{
    serialization::{binding, encode, parse},
    validation::DATABASE_BYTES,
};
use serde_json::{Value, json};
use wire::digest;

#[cfg(test)]
mod tests;

pub(super) fn encode_view(
    view: &View,
    previous: Option<&[u8]>,
    changed: Option<&BTreeSet<&String>>,
) -> Result<Files> {
    let state = &view.0;
    let prior = previous.map(manifest).transpose()?;
    let mut files = vec![];
    let mut output = Files::new();
    for (i, (name, table)) in state.tables.iter().enumerate() {
        if let (Some(m), Some(changed)) = (&prior, changed)
            && !changed.contains(name)
        {
            files.push(m["files"][i].clone());
            output.insert(filename(name), Content::Unchanged);
            continue;
        }
        let mut data = vec![];
        for row in table.rows.values() {
            data.extend(encode(row.document.clone()));
            data.push(b'\n');
        }
        files.push(json!({"bytes":data.len(),"collection":name,"rows":table.rows.len(),"sha256":digest(&data)}));
        output.insert(filename(name), Content::Bytes(data));
    }
    let manifest = encode(
        json!({"binding":binding(state),"files":files,"format":1,"mode":"plain","schema":state.version}),
    );
    bounded(manifest.len(), MANIFEST)?;
    output.insert(HEADER.into(), Content::Bytes(manifest));
    Ok(output)
}
#[cfg(test)]
pub fn write(view: &View) -> Result<Image> {
    super::tests::materialize(encode_view(view, None, None)?, None)
}

pub(super) fn manifest(data: &[u8]) -> Result<Value> {
    bounded(data.len(), MANIFEST)?;
    let m = parse::decode(data, true, None).map_err(|f| {
        if f == parse::Fault::Limit {
            VaultError::Limits
        } else {
            Damaged
        }
    })?;
    require(encode(m.clone()) == data && m.as_object().is_some_and(|o| o.len() == 5))?;
    if m["format"] != 1 || m["mode"] != "plain" {
        return Err(Unsupported);
    }
    Ok(m)
}
fn number(v: &Value) -> Result<u64> {
    v.as_u64().ok_or(Damaged)
}
fn descriptors(m: &Value, limits: Limits, count: usize) -> Result<&[Value]> {
    let files = m["files"].as_array().ok_or(Damaged)?;
    require(files.len() == count)?;
    let mut rows = 0u64;
    let mut bytes = 0u64;
    for f in files {
        require(f.as_object().is_some_and(|o| o.len() == 4))?;
        let n = number(&f["rows"])?;
        let size = number(&f["bytes"])?;
        require((n == 0) == (size == 0))?;
        rows = rows.checked_add(n).ok_or(VaultError::Limits)?;
        bytes = bytes.checked_add(size).ok_or(VaultError::Limits)?;
        if rows > limits.rows as u64 {
            return Err(VaultError::Limits);
        }
    }
    if bytes > DATABASE_BYTES as u64 + rows {
        return Err(VaultError::Limits);
    }
    Ok(files)
}

pub(crate) fn open(schema: DbSchema, limits: Limits, image: &Image) -> Result<Database> {
    limits.validate()?;
    bounded(image.blobs.len(), SLOTS)?;
    let m = manifest(&image.manifest)?;
    let stored = number(&m["schema"])?.try_into().map_err(|_| Damaged)?;
    let fingerprint = m["binding"].as_str().ok_or(Damaged)?;
    framing::decode::<32>(fingerprint)?;
    let mut load = Load::new(schema, limits, stored, fingerprint)?;
    for (f, data) in descriptors(&m, limits, image.blobs.len())?
        .iter()
        .zip(&image.blobs)
    {
        let name = f["collection"].as_str().ok_or(Damaged)?;
        load.collection(name)?;
        require(number(&f["bytes"])? == data.len() as u64 && f["sha256"] == digest(data))?;
        let mut prior = String::new();
        let mut left = number(&f["rows"])?;
        for line in wire::lines(data) {
            left = left.checked_sub(1).ok_or(Damaged)?;
            load.row(
                name,
                line.strip_suffix(b"\n").ok_or(Damaged)?,
                None,
                &mut prior,
            )?;
        }
        require(left == 0)?;
    }
    load.finish()
}
