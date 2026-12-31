use super::*;

// git pack-objects --stdout, with and without --delta-base-offset, on the
// ten SHA-1 blobs below in order. All ten must reconstruct byte for byte.
#[test]
fn git_delta_chains() {
    for bytes in [
        include_bytes!("ref.pack").as_slice(),
        include_bytes!("ofs.pack").as_slice(),
    ] {
        let repo = Repository::parse(bytes.to_vec(), Hash::Sha1).unwrap();
        assert_eq!(repo.offsets.len(), 10);
        for i in 0..10 {
            let data = (0..512)
                .map(|j| format!("row {j}: {}\n", u8::from(j < i)))
                .collect::<String>();
            let id = gix_object::compute_hash(Hash::Sha1, Kind::Blob, data.as_bytes()).unwrap();
            assert_eq!(
                read(&repo, id, Kind::Blob, OBJECT).unwrap(),
                data.as_bytes()
            );
        }
        let mut damaged = bytes.to_vec();
        *damaged.last_mut().unwrap() ^= 1;
        assert!(matches!(
            Repository::parse(damaged, Hash::Sha1),
            Err(Damaged)
        ));
    }
}

#[test]
fn limits_before_decode() {
    // A valid checksum and header but no payload. Size must win over EOF.
    for (count, len) in [(MAX_COUNT + 1, 0), (1, OBJECT + 1)] {
        let mut bytes = Vec::new();
        let mut stream = pack::start(&mut bytes, Hash::Sha256, count as usize).unwrap();
        Header::Blob.write_to(len as u64, &mut stream).unwrap();
        pack::finish(stream).unwrap();
        assert!(matches!(
            Repository::parse(bytes, Hash::Sha256),
            Err(Limits)
        ));
    }
    let bytes = include_bytes!("ofs.pack").as_slice();
    let mut total = 0;
    for i in 0..10 {
        total += (0..512)
            .map(|j| format!("row {j}: {}\n", u8::from(j < i)).len() as u64)
            .sum::<u64>();
    }
    let scan = |left| {
        pack::scan(
            &mut &bytes[..],
            bytes.len() as u64,
            Hash::Sha1,
            OBJECT as u64,
            left,
            |_| Ok(()),
        )
    };
    assert_eq!(scan(total), Ok(()));
    assert_eq!(scan(total - 1), Err(Limits));
}

#[test]
fn bound_delta_depth() {
    fn chain(depth: usize) -> Result<Repository> {
        let mut bytes = Vec::new();
        let mut stream = pack::start(&mut bytes, Hash::Sha1, 1 + depth)?;
        let mut base = stream.inner.len();
        pack::entry(Header::Blob, b"a", &mut stream)?;
        for _ in 0..depth {
            let at = stream.inner.len();
            // One byte in, one byte out. Copy byte zero from the prior entry.
            pack::entry(
                Header::OfsDelta {
                    base_distance: (at - base) as u64,
                },
                &[1, 1, 0x90, 1],
                &mut stream,
            )?;
            base = at;
        }
        pack::finish(stream)?;
        Repository::parse(bytes, Hash::Sha1)
    }
    chain(256).unwrap();
    assert!(matches!(chain(5000), Err(Limits)));
}

#[test]
fn history_requires_the_offered_parent() {
    fn upload(parent: Option<&Version>, byte: u8) -> Upload {
        let files = Files::from([("data".into(), Content::Bytes(vec![byte]))]);
        prepare(Hash::Sha1, parent, files).unwrap()
    }
    fn download(upload: &Upload) -> Repository {
        let bytes = &upload.bytes;
        let start = bytes.windows(4).position(|w| w == b"PACK").unwrap();
        Repository::parse(bytes[start..].to_vec(), Hash::Sha1).unwrap()
    }

    let base = upload(None, 1).version;
    let sent = upload(Some(&base), 2);
    let id = sent.version.head();
    assert!(download(&sent).history(id, &base, Some(id)).unwrap());
    let rival = upload(Some(&base), 3);
    assert!(
        !download(&rival)
            .history(rival.version.head(), &base, Some(id))
            .unwrap()
    );

    // A complete other history is unrelated. An omitted intermediate
    // commit is damage, even if the tip is the one we're looking for.
    let other = upload(None, 4);
    assert_eq!(
        download(&other).history(other.version.head(), &base, Some(id)),
        Err(Unrelated)
    );
    let incomplete = upload(Some(&sent.version), 5);
    let tip = incomplete.version.head();
    assert_eq!(
        download(&incomplete).history(tip, &base, Some(tip)),
        Err(Damaged)
    );
}
