//! Malformed Git pack and index fixtures for the vault reader.
use super::*;
use sha2::{Digest, Sha256};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn sha(bytes: &[u8]) -> Vec<u8> {
    Sha256::digest(bytes).to_vec()
}
fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = (c >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(c & 1));
        }
    }
    !c
}
/// Stored (uncompressed) zlib stream.
fn zlib(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let mut chunks = data.chunks(65535).peekable();
    if data.is_empty() {
        out.extend([1, 0, 0, 0xff, 0xff]);
    }
    while let Some(chunk) = chunks.next() {
        let n = chunk.len() as u16;
        out.push(u8::from(chunks.peek().is_none()));
        out.extend(n.to_le_bytes());
        out.extend((!n).to_le_bytes());
        out.extend(chunk);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in data {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    out.extend(((b << 16) | a).to_be_bytes());
    out
}
fn header(kind: u8, mut size: u64) -> Vec<u8> {
    let mut out = vec![(kind << 4) | (size & 0xf) as u8];
    size >>= 4;
    while size > 0 {
        *out.last_mut().unwrap() |= 0x80;
        out.push((size & 0x7f) as u8);
        size >>= 7;
    }
    out
}
fn varint(mut n: u64) -> Vec<u8> {
    let mut out = vec![];
    loop {
        let byte = (n & 0x7f) as u8;
        n >>= 7;
        if n == 0 {
            out.push(byte);
            return out;
        }
        out.push(byte | 0x80);
    }
}
fn offset(mut n: u64) -> Vec<u8> {
    let mut out = vec![(n & 0x7f) as u8];
    n >>= 7;
    while n > 0 {
        n -= 1;
        out.push(0x80 | (n & 0x7f) as u8);
        n >>= 7;
    }
    out.reverse();
    out
}
/// A delta that copies the whole base. `result` is the declared size of the delta output.
fn copy_all(base: usize, result: u64) -> Vec<u8> {
    let mut out = varint(base as u64);
    out.extend(varint(result));
    out.extend([0xb0, base as u8, (base >> 8) as u8]);
    out
}

enum Body {
    Whole(u8, Vec<u8>),
    /// A delta on the entry `back` places before the previous one (0 is the previous one).
    Offset(usize, Vec<u8>),
    Reference(Vec<u8>, Vec<u8>),
}
struct Entry {
    body: Body,
    /// The size written in the header, when it should differ from the data.
    size: Option<u64>,
    /// Keep only this many bytes of the compressed data.
    cut: Option<usize>,
}
impl Entry {
    fn new(body: Body) -> Self {
        Self {
            body,
            size: None,
            cut: None,
        }
    }
}
#[derive(Default)]
struct Fault {
    count: Option<u32>,
    offset: Option<u32>,
    fanout: bool,
    checksum: bool,
}

/// Returns (pack, index). All entries are in the index under made-up IDs, except
/// the last one, which gets `target`.
fn pack(entries: &[Entry], target: &[u8], fault: &Fault) -> (Vec<u8>, Vec<u8>) {
    let mut data = b"PACK".to_vec();
    data.extend(2u32.to_be_bytes());
    data.extend(fault.count.unwrap_or(entries.len() as u32).to_be_bytes());
    let mut at = vec![];
    for entry in entries {
        at.push(data.len() as u64);
        let (kind, raw, extra): (u8, &Vec<u8>, Vec<u8>) = match &entry.body {
            Body::Whole(kind, raw) => (*kind, raw, vec![]),
            Body::Offset(back, raw) => {
                let here = data.len() as u64;
                // The entry `back` places before the previous one, or a spot before the pack.
                let distance = match at.len().checked_sub(back + 2) {
                    Some(i) => here - at[i],
                    None => here + 1000,
                };
                (6, raw, offset(distance))
            }
            Body::Reference(id, raw) => (7, raw, id.clone()),
        };
        data.extend(header(kind, entry.size.unwrap_or(raw.len() as u64)));
        data.extend(extra);
        let mut z = zlib(raw);
        if let Some(cut) = entry.cut {
            z.truncate(cut);
        }
        data.extend(z);
    }
    let sum = sha(&data);
    data.extend(if fault.checksum {
        vec![0; 32]
    } else {
        sum.clone()
    });

    let mut ids: Vec<(Vec<u8>, u32, u64)> = entries
        .iter()
        .enumerate()
        .map(|(i, _)| {
            let end = at.get(i + 1).copied().unwrap_or(data.len() as u64 - 32);
            let crc = crc32(&data[at[i] as usize..end as usize]);
            let id = if i + 1 == entries.len() {
                target.to_vec()
            } else {
                sha(&[b'x', i as u8, (i >> 8) as u8, (i >> 16) as u8])
            };
            (id, crc, at[i])
        })
        .collect();
    ids.sort();
    let mut idx = vec![0xff, b't', b'O', b'c'];
    idx.extend(2u32.to_be_bytes());
    for first in 0..=255u16 {
        let n = ids.iter().filter(|(id, ..)| id[0] as u16 <= first).count() as u32;
        idx.extend(
            if fault.fanout && first == 128 {
                0xffff_ffffu32
            } else {
                n
            }
            .to_be_bytes(),
        );
    }
    for (id, ..) in &ids {
        idx.extend(id);
    }
    for (_, crc, _) in &ids {
        idx.extend(crc.to_be_bytes());
    }
    for (id, _, at) in &ids {
        let at = if id == target {
            fault.offset.unwrap_or(*at as u32)
        } else {
            *at as u32
        };
        idx.extend(at.to_be_bytes());
    }
    idx.extend(&sum);
    idx.extend(sha(&idx));
    (data, idx)
}

fn install(good: &Path, path: &Path, id: &str, raw: &[u8], entries: &[Entry], fault: &Fault) {
    let _ = fs::remove_dir_all(path);
    copy(good, path);
    // The requested object must come from this pack, not a loose copy.
    let loose = path.join("objects").join(&id[..2]).join(&id[2..]);
    writable(&loose);
    fs::remove_file(loose).unwrap();
    let (pack, idx) = pack(entries, raw, fault);
    let stem = format!("pack-{}", hex(&sha(&pack)));
    let dir = path.join("objects/pack");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(format!("{stem}.pack")), pack).unwrap();
    fs::write(dir.join(format!("{stem}.idx")), idx).unwrap();
}

pub(super) fn hostile_packs(long: bool) {
    let mut tmp = tempfile::tempdir().unwrap();
    tmp.disable_cleanup(true);
    eprintln!("pack corruption files: {}", tmp.path().display());
    let good = tmp.path().join("good");
    build(&good, false, false);
    // The commit, the root tree and the manifest: the three readers open uses first.
    let targets = [
        ("commit", git(&good, &["rev-parse", "main"])),
        ("tree", git(&good, &["rev-parse", "main^{tree}"])),
        ("manifest", git(&good, &["rev-parse", "main:manifest.json"])),
    ];
    let commit = Command::new("git")
        .current_dir(&good)
        .args(["cat-file", "commit", "main"])
        .output()
        .unwrap();
    assert!(commit.status.success());
    let expected = match open("undamaged pack fixture", &good, false) {
        Verdict::Opened(rows) => rows,
        Verdict::Refused => panic!("the undamaged pack fixture does not open"),
    };
    let commit_id = &targets[0].1;
    let commit_raw: Vec<u8> = (0..commit_id.len() / 2)
        .map(|i| u8::from_str_radix(&commit_id[2 * i..2 * i + 2], 16).unwrap())
        .collect();
    let len = commit.stdout.len();
    for (how, entries) in [
        (
            "whole",
            vec![Entry::new(Body::Whole(1, commit.stdout.clone()))],
        ),
        (
            "delta",
            vec![
                Entry::new(Body::Whole(1, commit.stdout.clone())),
                Entry::new(Body::Offset(0, copy_all(len, len as u64))),
            ],
        ),
    ] {
        let case = format!("valid commit pack: {how}");
        let path = tmp.path().join("case");
        install(
            &good,
            &path,
            commit_id,
            &commit_raw,
            &entries,
            &Fault::default(),
        );
        match open(&case, &path, false) {
            Verdict::Opened(rows) => assert_eq!(rows, expected, "wrong rows: {case}"),
            Verdict::Refused => panic!("refused {case}"),
        }
    }
    let base = || Entry::new(Body::Whole(3, b"base text".to_vec()));
    let delta = |back, d| Entry::new(Body::Offset(back, d));
    let big = 1u64 << 40;
    // The short run plants the packs for the commit only.
    for (what, id) in targets.iter().take(if long { 3 } else { 1 }) {
        let raw: Vec<u8> = (0..id.len() / 2)
            .map(|i| u8::from_str_radix(&id[2 * i..2 * i + 2], 16).unwrap())
            .collect();
        let kind = match *what {
            "commit" => 1,
            "tree" => 2,
            _ => 3,
        };
        let cases: Vec<(&str, Vec<Entry>, Fault)> = vec![
            (
                "wrong bytes",
                vec![Entry::new(Body::Whole(
                    kind,
                    b"not what the ID says".to_vec(),
                ))],
                Fault::default(),
            ),
            (
                "wrong type",
                vec![Entry::new(Body::Whole(
                    if kind == 1 { 3 } else { 1 },
                    b"x".to_vec(),
                ))],
                Fault::default(),
            ),
            (
                "header declares 2^40 bytes",
                vec![Entry {
                    size: Some(big),
                    ..Entry::new(Body::Whole(kind, b"x".to_vec()))
                }],
                Fault::default(),
            ),
            (
                "delta declares a 2^40 byte result",
                vec![base(), delta(0, copy_all(9, big))],
                Fault::default(),
            ),
            (
                "delta declares the wrong base size",
                vec![base(), delta(0, copy_all(1000, 9))],
                Fault::default(),
            ),
            (
                "delta copies past its base",
                vec![
                    base(),
                    delta(0, {
                        let mut d = varint(9);
                        d.extend(varint(100));
                        d.extend([0x91, 50, 100]);
                        d
                    }),
                ],
                Fault::default(),
            ),
            (
                "delta with no instructions",
                vec![base(), delta(0, [varint(9), varint(9)].concat())],
                Fault::default(),
            ),
            (
                "reference delta to itself",
                vec![Entry::new(Body::Reference(raw.clone(), copy_all(9, 9)))],
                Fault::default(),
            ),
            (
                "reference delta to a missing base",
                vec![Entry::new(Body::Reference(vec![7; 32], copy_all(9, 9)))],
                Fault::default(),
            ),
            (
                "offset delta before the pack",
                vec![delta(5, copy_all(9, 9))],
                Fault::default(),
            ),
            (
                "5,000 deep delta chain",
                std::iter::once(base())
                    .chain((0..5000).map(|_| delta(0, copy_all(9, 9))))
                    .collect(),
                Fault::default(),
            ),
            (
                "cut compressed data",
                vec![Entry {
                    cut: Some(6),
                    ..Entry::new(Body::Whole(kind, vec![b'a'; 200]))
                }],
                Fault::default(),
            ),
            (
                "pack header counts 2^32-1 objects",
                vec![base(), Entry::new(Body::Whole(kind, b"x".to_vec()))],
                Fault {
                    count: Some(u32::MAX),
                    ..Fault::default()
                },
            ),
            (
                "index offset beyond the pack",
                vec![Entry::new(Body::Whole(kind, b"x".to_vec()))],
                Fault {
                    offset: Some(0x7fff_ffff),
                    ..Fault::default()
                },
            ),
            (
                "index offset into a missing large table",
                vec![Entry::new(Body::Whole(kind, b"x".to_vec()))],
                Fault {
                    offset: Some(0x8000_0005),
                    ..Fault::default()
                },
            ),
            (
                "index fanout out of order",
                vec![base(), Entry::new(Body::Whole(kind, b"x".to_vec()))],
                Fault {
                    fanout: true,
                    ..Fault::default()
                },
            ),
            (
                "wrong pack checksum",
                vec![Entry::new(Body::Whole(kind, b"x".to_vec()))],
                Fault {
                    checksum: true,
                    ..Fault::default()
                },
            ),
        ];
        for (how, entries, fault) in cases {
            let case = format!("pack for {what}: {how}");
            let copy_path = tmp.path().join("case");
            install(&good, &copy_path, id, &raw, &entries, &fault);
            // No pack can hold an object that hashes to the ID, so any success is a bug.
            assert!(
                matches!(open(&case, &copy_path, false), Verdict::Refused),
                "opened a hostile pack: {case}"
            );
        }
    }
    tmp.disable_cleanup(false);
}
