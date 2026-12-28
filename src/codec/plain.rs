//! Plain file digests detect inconsistencies without authenticating the manifest.
use super::{Image, MANIFEST, SLOTS};
use crate::{
    Database, DbSchema, Error, Limits, State, View,
    serialization::{binding, canonical, encode, hex, parse},
    validation::MIB,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SnapshotError {
    Unsupported,
    Binding,
    Integrity,
    Malformed,
    LimitExceeded,
    Validation(Error),
}
use SnapshotError::*;
type Result<T> = std::result::Result<T, SnapshotError>;
impl From<Error> for SnapshotError {
    fn from(e: Error) -> Self {
        if e == Error::LimitExceeded {
            LimitExceeded
        } else {
            Validation(e)
        }
    }
}
impl From<parse::Fault> for SnapshotError {
    fn from(f: parse::Fault) -> Self {
        if f == parse::Fault::Field {
            Self::Validation(crate::Error::Document)
        } else if f == parse::Fault::Limit {
            Self::LimitExceeded
        } else {
            Self::Malformed
        }
    }
}

pub(crate) fn write(view: &View) -> Result<Image> {
    let state = &view.0;
    let mut files = Vec::new();
    let mut blobs = Vec::new();
    for (name, table) in &state.tables {
        let mut data = Vec::new();
        for row in table.rows.values() {
            let line = encode(row.document.clone());
            if line.len() > MIB {
                return Err(LimitExceeded);
            }
            data.extend_from_slice(&line);
            data.push(b'\n');
        }
        files.push(json!({"bytes":data.len(),"collection":name,"rows":table.rows.len(),"sha256":hex(Sha256::digest(&data))}));
        blobs.push(data);
    }
    let manifest = encode(
        json!({"binding":binding(state),"files":files,"format":1,"mode":"plain","schema":state.version}),
    );
    if manifest.len() > MANIFEST {
        return Err(LimitExceeded);
    }
    Ok(Image { manifest, blobs })
}

fn digest(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| {
            s.len() == 64
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        })
        .ok_or(Malformed)
}
fn number(value: &Value) -> Result<u64> {
    value.as_u64().ok_or(Malformed)
}
struct File<'a> {
    name: &'a str,
    bytes: u64,
    rows: u64,
    hash: &'a str,
}
fn descriptors<'a>(m: &'a Value, state: &State, count: usize) -> Result<Vec<File<'a>>> {
    if m.as_object().ok_or(Malformed)?.len() != 5 {
        return Err(Malformed);
    }
    if m["format"] != 1 || m["mode"] != "plain" {
        return Err(Unsupported);
    }
    if number(&m["schema"])? != u64::from(state.version) || digest(&m["binding"])? != binding(state)
    {
        return Err(Binding);
    }
    let list = m["files"].as_array().ok_or(Malformed)?;
    if list.len() != count || count != state.tables.len() {
        return Err(Integrity);
    }
    let mut rows = 0u64;
    let mut bytes = 0u64;
    let mut files = Vec::new();
    for (f, expected) in list.iter().zip(state.tables.keys()) {
        if f.as_object().ok_or(Malformed)?.len() != 4 {
            return Err(Malformed);
        }
        let file = File {
            name: f["collection"].as_str().ok_or(Malformed)?,
            bytes: number(&f["bytes"])?,
            rows: number(&f["rows"])?,
            hash: digest(&f["sha256"])?,
        };
        if file.name != expected || (file.rows == 0) != (file.bytes == 0) {
            return Err(Integrity);
        }
        rows = rows.checked_add(file.rows).ok_or(LimitExceeded)?;
        bytes = bytes.checked_add(file.bytes).ok_or(LimitExceeded)?;
        if rows > state.limits.rows as u64 {
            return Err(LimitExceeded);
        }
        files.push(file);
    }
    if bytes > (64 * MIB) as u64 + rows {
        return Err(LimitExceeded);
    }
    Ok(files)
}

fn load_file(state: &mut State, file: File<'_>, data: &[u8]) -> Result<()> {
    if data.len() as u64 != file.bytes {
        return Err(Integrity);
    }
    let mut previous = None;
    let mut rows = 0;
    for raw in data.split_inclusive(|&byte| byte == b'\n') {
        if rows == file.rows {
            return Err(Integrity);
        }
        let line = raw.strip_suffix(b"\n").ok_or(Malformed)?;
        if line.len() > MIB {
            return Err(LimitExceeded);
        }
        let mut row = canonical(line, Some(&state.tables[file.name].model.root))?;
        let id = state.insert(file.name, &mut row).map_err(|e| {
            if e == Error::Duplicate {
                Malformed
            } else {
                e.into()
            }
        })?;
        if previous.as_ref().is_some_and(|prior| prior >= &id) {
            return Err(Malformed);
        }
        previous = Some(id);
        rows += 1;
    }
    if rows != file.rows || hex(Sha256::digest(data)) != file.hash {
        return Err(Integrity);
    }
    Ok(())
}

pub(crate) fn open(schema: DbSchema, limits: Limits, image: &Image) -> Result<Database> {
    let mut state = State::start(schema, limits, 0)?;
    let count = image.blobs.len();
    if count > SLOTS || image.manifest.len() > MANIFEST {
        return Err(LimitExceeded);
    }
    let manifest = canonical(&image.manifest, None)?;
    for (file, data) in descriptors(&manifest, &state, count)?
        .into_iter()
        .zip(&image.blobs)
    {
        load_file(&mut state, file, data)?;
    }
    Ok(Database::finish(state)?)
}
