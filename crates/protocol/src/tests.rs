use super::*;

fn save() -> Save {
    Save {
        binding: Binding {
            service: [1; 16],
            installation: [2; 16],
            vault: [3; 16],
        },
        expected: vec![4],
        attempt: [5; 16],
        parent: [6; 32],
        manifest: b"{}\n".to_vec(),
        changes: vec![Change {
            collection: 0,
            id: "a".into(),
            line: None,
        }],
        fingerprint: [7; 32],
    }
}

#[test]
fn bounded_request() {
    let save = save();
    let mut raw = save.encode().unwrap();
    assert_eq!(Save::decode(&raw).unwrap(), save);
    for n in 0..raw.len() {
        assert!(Save::decode(&raw[..n]).is_err());
    }
    raw.push(0);
    assert_eq!(Save::decode(&raw), Err(Error::Invalid));
    raw.pop();
    for offset in [54, 107, 114, 122] {
        let mut bad = raw.clone();
        bad[offset..offset + 4].fill(255);
        assert_eq!(Save::decode(&bad), Err(Error::Limit));
    }
    raw[4] = 0;
    assert_eq!(Save::decode(&raw), Err(Error::Unsupported));
}

#[test]
fn unique_keys() {
    let mut s = save();
    s.changes.push(s.changes[0].clone());
    assert_eq!(s.encode(), Err(Error::Invalid));
    s.changes[0].id = "b".into();
    assert_eq!(s.evidence(), Err(Error::Invalid));
    s.changes.reverse();
    let raw = s.encode().unwrap();
    assert_eq!(Save::decode(&raw).unwrap(), s);
    s.changes[1].line = Some(vec![0; 1024 * 1024 + 1]);
    assert_eq!(s.encode(), Err(Error::Limit));
}
