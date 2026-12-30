//! Damaged manifest and part files must be refused with an error: no panic, no hang,
//! and no acceptance of a changed file. Seeded. `just corrupt` runs more seeds and cases.
use super::*;
use crate::corrupt_mutate::{Rng, guarded, mutations, rounds, seed, size};
use std::sync::Arc;

type Schema = fn() -> DbSchema;
const FIXTURES: [(&str, Schema, bool); 4] = [
    ("notes-plain", notes, false),
    ("notes-encrypted", notes, true),
    ("text-plain", text, false),
    ("text-encrypted", text, true),
];

fn open(mut files: Blobs, schema: DbSchema, encrypted: bool, shared: Option<&Layout>) -> bool {
    let Some(manifest) = files.remove(HEADER) else {
        return false;
    };
    let own;
    let layout = match shared {
        Some(layout) => layout,
        None => match Layout::new(&manifest, encrypted.then(password), None) {
            Ok(layout) => {
                own = layout;
                &own
            }
            Err(_) => return false,
        },
    };
    layout.paths(files.keys()).is_ok()
        && layout
            .open(schema, Limits::default(), || Ok(files))
            .and_then(|(load, _)| load.finish())
            .is_ok()
}

fn changed(files: &Blobs, file: &str, bytes: Option<Vec<u8>>) -> Blobs {
    let mut files = files.clone();
    match bytes {
        Some(bytes) => files.insert(file.into(), bytes),
        None => files.remove(file),
    };
    files
}

#[test]
fn damaged_fixture_files_are_refused() {
    let (rounds, long) = rounds();
    for round in 0..rounds {
        for (name, schema, encrypted) in FIXTURES {
            let files = fixture(name);
            // Argon2 runs once. Only the manifest cases derive the key again.
            let layout =
                Arc::new(Layout::new(&files[HEADER], encrypted.then(password), None).unwrap());
            for (file, original) in &files {
                let mut rng = Rng::new(seed(round, &format!("{name}/{file}")));
                for (how, bytes) in mutations(original, &mut rng, size(long, encrypted)) {
                    if bytes.as_deref() == Some(original.as_slice()) {
                        continue;
                    }
                    let case = format!("{name}/{file}: {how}, round {round}");
                    let files = changed(&files, file, bytes);
                    let shared = (file != HEADER).then(|| layout.clone());
                    let accepted = guarded(&case, move || {
                        open(files, schema(), encrypted, shared.as_deref())
                    });
                    assert!(!accepted, "accepted a changed file: {case}");
                }
            }
        }
    }
}

#[test]
fn damaged_refused_vectors_do_not_panic() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/codec/tests/vectors/refused");
    let (rounds, long) = rounds();
    for round in 0..rounds {
        for entry in fs::read_dir(&dir).unwrap() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            // Encrypted vectors would derive a key per case. Their parts are covered above.
            if name.starts_with("encrypted-") {
                continue;
            }
            let files = fixture(&format!("refused/{name}"));
            let notes_vector = files.keys().any(|s| s.starts_with("notes/"));
            for (file, original) in &files {
                let mut rng = Rng::new(seed(round, &format!("refused/{name}/{file}")));
                for (how, bytes) in mutations(original, &mut rng, size(long, false)) {
                    let case = format!("refused/{name}/{file}: {how}, round {round}");
                    let files = changed(&files, file, bytes);
                    // Some damage repairs a refused file. Only the absence of a panic is checked.
                    guarded(&case, move || {
                        let schema = if notes_vector { notes() } else { text() };
                        open(files, schema, false, None)
                    });
                }
            }
        }
    }
}
