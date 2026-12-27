//! Independent v1 bytes. This test never uses the receiver to build expectations.
#[path = "../../../tests/support/passed.rs"]
mod passed;

use json_vault_protocol::{Binding, Change, Error, Package, Save};

const MANIFEST: &[u8] = include_bytes!("../../../src/client/tests/child.json");
const AUTHORS: &[u8] = include_bytes!("../../../src/client/tests/authors.jsonl");
const BOOKS: &[u8] = include_bytes!("../../../src/client/tests/child.jsonl");
const GOLDEN: &[u8] = include_bytes!("vectors/save.bin");

fn hex<const N: usize>(text: &str) -> [u8; N] {
    assert_eq!(text.len(), N * 2);
    std::array::from_fn(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).unwrap())
}

#[test]
fn protocol_vectors() {
    let package = Package {
        manifest: MANIFEST.to_vec(),
        files: vec![AUTHORS.to_vec(), BOOKS.to_vec()],
    };
    let fingerprint = hex::<32>("cf8a4f2da303c57cc07bb9a9f57c81c792bdc5474f98b6f723d1014b89f3f21e");
    assert_eq!(package.fingerprint(), fingerprint);
    let first = BOOKS.split_inclusive(|&byte| byte == b'\n').next().unwrap();
    assert!(first.ends_with(b"\n") && first.len() == 177);
    let binding = Binding {
        service: [0x11; 16],
        installation: [0x22; 16],
        vault: [1; 16],
    };
    let save = Save {
        binding,
        expected: b"abc".to_vec(),
        attempt: [0x33; 16],
        parent: [7; 32],
        manifest: MANIFEST.to_vec(),
        changes: vec![Change {
            collection: 1,
            id: "b1".into(),
            line: Some(first.to_vec()),
        }],
        fingerprint,
    };
    assert_eq!(save.encode().unwrap(), GOLDEN);
    assert_eq!(Save::decode(GOLDEN).unwrap(), save);
    let evidence = save.evidence().unwrap();
    assert_eq!(evidence.binding, binding);
    assert_eq!(evidence.expected, b"abc");
    assert_eq!(evidence.attempt, [0x33; 16]);
    assert_eq!(
        evidence.digest,
        hex::<32>("0cca473dd41bdc0d825a6195d757b365c3222cb1bcb43eda0f74b04bfdc13d4f")
    );
    let count_at = 6 + 3 * 16 + 4 + 3 + 16 + 32 + 4 + MANIFEST.len();
    let mut oversized = GOLDEN.to_vec();
    oversized[count_at..count_at + 4].copy_from_slice(&u32::MAX.to_be_bytes());
    for changed in [
        {
            let mut bytes = GOLDEN.to_vec();
            bytes[4] = 2;
            bytes
        },
        {
            let mut bytes = GOLDEN.to_vec();
            bytes[5] = 1;
            bytes
        },
        {
            let mut bytes = GOLDEN.to_vec();
            bytes.push(0);
            bytes
        },
        {
            let mut bytes = GOLDEN.to_vec();
            bytes.pop();
            bytes
        },
        oversized,
    ] {
        assert!(Save::decode(&changed).is_err());
    }
    let mut two = save.clone();
    two.changes.push(Change {
        collection: 1,
        id: "b2".into(),
        line: None,
    });
    let raw = two.encode().unwrap();
    assert_eq!(Save::decode(&raw).unwrap(), two);
    let first_id_at = count_at + 4 + 4 + 4;
    let second_id_at = count_at + 4 + (4 + 4 + 2 + 1 + 4 + first.len()) + 4 + 4;
    let mut duplicate = raw.clone();
    duplicate[second_id_at + 1] = b'1';
    assert!(matches!(Save::decode(&duplicate), Err(Error::Invalid)));
    let mut descending = raw.clone();
    descending[first_id_at + 1] = b'2';
    descending[second_id_at + 1] = b'1';
    assert!(matches!(Save::decode(&descending), Err(Error::Invalid)));
    let mut outside = GOLDEN.to_vec();
    outside[count_at + 4..count_at + 8].copy_from_slice(&256u32.to_be_bytes());
    assert!(matches!(Save::decode(&outside), Err(Error::Invalid)));
    passed::check(|| {});
}
