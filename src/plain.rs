//! Test-only plaintext snapshot. Adapters pin one immutable set and reject
//! aliases or extra entries. Digests do not authenticate the manifest.
use crate::{
    Database, DbSchema, Error, Limits, State, View,
    schema::{Kind, Shape},
    validation::MIB,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::Read;
mod parse;
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SnapshotError {
    Source,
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    Manifest,
    Collection(u16),
}
pub(crate) trait Files {
    fn count(&self) -> Result<usize>;
    fn reader(&self, part: Part) -> Result<impl Read + '_>;
}
pub(crate) trait Stage: Sized {
    type Files: Files;
    fn begin(&mut self, slot: u16) -> Result<()>;
    fn push(&mut self, bytes: &[u8]) -> Result<()>;
    fn end(&mut self) -> Result<()>;
    fn finish(self, manifest: Vec<u8>) -> Result<Self::Files>;
}

const MANIFEST: usize = 512 * 1024;
const CHUNK: usize = 16 * 1024;

fn encode(mut value: Value) -> Vec<u8> {
    value.sort_all_objects();
    serde_json::to_vec(&value).expect("bounded JSON value")
}
fn hex(digest: impl AsRef<[u8]>) -> String {
    use std::fmt::Write;
    let mut text = String::with_capacity(64);
    for byte in digest.as_ref() {
        write!(text, "{byte:02x}").unwrap();
    }
    text
}
fn shape(s: &Shape) -> Value {
    match &s.kind {
        Kind::Text => json!("text"),
        Kind::Integer => json!("integer"),
        Kind::Array(inner) => Value::Array(vec![shape(inner)]),
        Kind::Object(fields) => {
            Value::Object(fields.iter().map(|(k, v)| (k.clone(), shape(v))).collect())
        }
    }
}
fn binding(state: &State) -> String {
    let models: Vec<_> = state
        .tables
        .iter()
        .map(|(name, table)| {
            let m = &table.model;
            json!([name, m.id, shape(&m.root), m.references, m.indexes])
        })
        .collect();
    hex(Sha256::digest(encode(json!([state.version, models]))))
}

pub(crate) fn write<S: Stage>(view: &View, mut stage: S) -> Result<S::Files> {
    let state = &view.0;
    let mut files = vec![];
    // The validated state already enforces total rows and compact bytes.
    for (slot, (name, table)) in state.tables.iter().enumerate() {
        stage.begin(u16::try_from(slot).map_err(|_| LimitExceeded)?)?;
        let mut hash = Sha256::new();
        let mut bytes = 0usize;
        for row in table.rows.values() {
            let mut line = encode(row.document.clone());
            if line.len() > MIB {
                return Err(LimitExceeded);
            }
            line.push(b'\n');
            bytes = bytes.checked_add(line.len()).ok_or(LimitExceeded)?;
            hash.update(&line);
            stage.push(&line)?;
        }
        stage.end()?;
        files.push(json!({"bytes":bytes,"collection":name,"rows":table.rows.len(),"sha256":hex(hash.finalize())}));
    }
    let manifest = encode(
        json!({"binding":binding(state),"files":files,"format":1,"mode":"plain","schema":state.version}),
    );
    if manifest.len() > MANIFEST {
        return Err(LimitExceeded);
    }
    stage.finish(manifest)
}

fn read(reader: &mut impl Read, buf: &mut [u8]) -> Result<usize> {
    let n = reader.read(buf).map_err(|_| Source)?;
    if n > buf.len() {
        return Err(Source);
    }
    Ok(n)
}
fn read_manifest(mut reader: impl Read) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut buf = [0; CHUNK];
    while bytes.len() < MANIFEST {
        let n = read(&mut reader, &mut buf[..CHUNK.min(MANIFEST - bytes.len())])?;
        if n == 0 {
            return Ok(bytes);
        }
        bytes.extend_from_slice(&buf[..n]);
    }
    if read(&mut reader, &mut [0])? != 0 {
        return Err(LimitExceeded);
    }
    Ok(bytes)
}
fn canonical(bytes: &[u8], shape: Option<&Shape>) -> Result<Value> {
    let mut value = parse::decode(bytes, shape.is_none(), shape)?;
    value.sort_all_objects();
    if serde_json::to_vec(&value).map_err(|_| Malformed)? != bytes {
        return Err(Malformed);
    }
    Ok(value)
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

fn load_file(state: &mut State, file: File<'_>, mut reader: impl Read) -> Result<()> {
    // All descriptors passed the same fixed-width checks on both targets.
    let mut remaining = usize::try_from(file.bytes).map_err(|_| LimitExceeded)?;
    let mut buf = [0; CHUNK];
    let mut hash = Sha256::new();
    let mut line = Vec::new();
    let mut previous = None;
    let mut rows = 0;
    while remaining > 0 {
        let n = read(&mut reader, &mut buf[..CHUNK.min(remaining)])?;
        if n == 0 {
            return Err(Integrity);
        }
        remaining -= n;
        hash.update(&buf[..n]);
        for (offset, &b) in buf[..n].iter().enumerate() {
            if b != b'\n' {
                if line.len() == MIB {
                    return Err(LimitExceeded);
                }
                line.push(b);
                continue;
            }
            let mut row = canonical(&line, Some(&state.tables[file.name].model.root))?;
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
            if rows == file.rows && (remaining != 0 || offset + 1 != n) {
                return Err(Integrity);
            }
            line.clear();
        }
    }
    if read(&mut reader, &mut [0])? != 0 {
        return Err(Integrity);
    }
    if !line.is_empty() {
        return Err(Malformed);
    }
    if rows != file.rows || hex(hash.finalize()) != file.hash {
        return Err(Integrity);
    }
    Ok(())
}

pub(crate) fn open(schema: DbSchema, limits: Limits, files: &impl Files) -> Result<Database> {
    let mut state = State::start(schema, limits, 0)?;
    let count = files.count()?;
    if count > 256 {
        return Err(LimitExceeded);
    }
    let manifest = canonical(&read_manifest(files.reader(Part::Manifest)?)?, None)?;
    for (slot, file) in descriptors(&manifest, &state, count)?
        .into_iter()
        .enumerate()
    {
        load_file(
            &mut state,
            file,
            files.reader(Part::Collection(slot as u16))?,
        )?;
    }
    Ok(Database::finish(state)?)
}
