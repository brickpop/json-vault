//! Opaque storage proof. The payloads deliberately need not form a valid database.
#![cfg(target_os = "linux")]
#[path = "locked/fixture.rs"]
mod fixture;
use fixture::Repo;
use json_vault_local_git::{LocalGit, Profile, ReadError, Selection, Snapshot, Storage};
use std::sync::{RwLock, TryLockError};

const VAULT: [u8; 16] = [1; 16];

fn pull(
    source: &impl Storage,
    vault: [u8; 16],
    downloaded: Option<&[u8]>,
) -> Result<Option<Snapshot>, ReadError> {
    let selected = source.observe(vault)?;
    if downloaded == Some(selected.revision_id()) {
        return Ok(None);
    }
    selected.fetch().map(Some)
}

#[test]
fn read_locked_plain() {
    exercise(
        Profile::Plain1,
        b"{\"format\":1}\n",
        b"{\"title\":\"Draft\"}\n",
        "aad98d45118a7807b5c49545136ff8163b3876af936b18756b827f914ec57f9b",
    );
}

#[test]
fn read_locked_encrypted() {
    exercise(
        Profile::Encrypted2,
        include_bytes!("../../../src/client/tests/genesis.json"),
        include_bytes!("../../../src/client/tests/genesis.jsonl"),
        "a8330eccb61587e7fbb8b0758114a3f0eaa6f9c46278a0a269d973a52c214a44",
    );
}

fn exercise(profile: Profile, manifest: &[u8], first: &[u8], expected: &str) {
    let repo = Repo::new(profile, manifest, &[first, b""]);
    // Pin the fixture independently of the object builder and adapter.
    assert!(fixture::hex(&repo.a) == expected);
    let source = repo.source(profile);
    let other = match profile {
        Profile::Plain1 => Profile::Encrypted2,
        Profile::Encrypted2 => Profile::Plain1,
    };
    let wrong = repo.source(other);
    repo.unchanged(|| {
        assert!(matches!(wrong.observe(VAULT), Err(ReadError::Unsupported)));
        assert!(matches!(
            wrong.observe([2; 16]),
            Err(ReadError::Unsupported)
        ));
        check_snapshot(&source, profile, &repo.a, manifest, first);
        let twin = Repo::new(profile, manifest, &[first, b""]);
        assert!(repo.a == twin.a);
        let other = twin.source(profile);
        twin.unchanged(|| handoff(&source, &other));
    });
    let selected = repo.unchanged(|| source.observe(VAULT).unwrap());
    repo.advance();
    repo.unchanged(|| {
        assert!(matches!(selected.fetch(), Err(ReadError::Conflict)));
        let next = pull(&source, VAULT, Some(&repo.a)).unwrap().unwrap();
        assert!(next.revision_id() == repo.b && next.manifest() == b"next");
        assert!(next.collections().eq([b"changed".as_slice()]));
    });

    for (change, error) in [
        (Repo::replace as fn(&Repo), ReadError::Damaged),
        (Repo::remove_pin, ReadError::Damaged),
        (Repo::substitute, ReadError::Damaged),
        (Repo::deny, ReadError::UnsupportedStorage),
    ] {
        let repo = Repo::new(profile, manifest, &[first, b""]);
        let source = repo.source(profile);
        let selected = repo.unchanged(|| source.observe(VAULT).unwrap());
        change(&repo);
        repo.unchanged(|| assert!(matches!(selected.fetch(),Err(e) if e==error)));
    }
    let oversized = vec![0; 512 * 1024 + 1];
    let repo = Repo::new(profile, &oversized, &[first, b""]);
    let source = repo.source(profile);
    repo.unchanged(|| {
        let selected = source.observe(VAULT).unwrap();
        assert!(matches!(selected.fetch(), Err(ReadError::LimitExceeded)));
    });
}

fn check_snapshot(
    source: &impl Storage,
    profile: Profile,
    marker: &[u8],
    manifest: &[u8],
    first: &[u8],
) {
    assert!(matches!(source.observe([2; 16]), Err(ReadError::Binding)));
    let observed = source.observe(VAULT).unwrap();
    assert!(observed.revision_id() == marker);
    drop(observed);
    let snapshot = pull(source, VAULT, None).unwrap().unwrap();
    assert!(snapshot.vault_id() == VAULT && snapshot.profile() == profile);
    assert!(snapshot.revision_id() == marker);
    assert!(snapshot.manifest() == manifest);
    assert!(snapshot.collections().len() == 2);
    assert!(snapshot.collections().eq([first, b"".as_slice()]));
    assert!(
        pull(source, VAULT, Some(snapshot.revision_id()))
            .unwrap()
            .is_none()
    );
    assert!(format!("{snapshot:?}") == "Snapshot(..)");
    assert!(format!("{snapshot:#?}") == "Snapshot(..)");
    if profile == Profile::Encrypted2 {
        for bytes in std::iter::once(snapshot.manifest()).chain(snapshot.collections()) {
            for private in ["Draft", "Waves", "authorId", "title"] {
                assert!(
                    !bytes
                        .windows(private.len())
                        .any(|part| part == private.as_bytes())
                );
            }
        }
    }
}

mod supervisor {
    use super::*;
    use std::cell::Cell;

    pub(super) struct Installation<'a, S> {
        source: &'a S,
        pub(super) active: RwLock<Option<u64>>,
        pub(super) fetches: Cell<usize>,
    }

    pub(super) struct Pending<'a, T> {
        origin: &'a RwLock<Option<u64>>,
        generation: u64,
        selection: T,
    }

    struct Probe<'a, T> {
        origin: &'a RwLock<Option<u64>>,
        count: &'a Cell<usize>,
        inner: T,
    }
    impl<T: Selection> Selection for Probe<'_, T> {
        fn revision_id(&self) -> &[u8] {
            self.inner.revision_id()
        }
        fn fetch(self) -> Result<Snapshot, ReadError> {
            self.count.set(self.count.get() + 1);
            assert!(matches!(
                self.origin.try_write(),
                Err(TryLockError::WouldBlock)
            ));
            self.inner.fetch()
        }
    }

    impl<'a, S: Storage> Installation<'a, S> {
        pub(super) fn new(source: &'a S) -> Self {
            Self {
                source,
                active: RwLock::new(Some(1)),
                fetches: Cell::new(0),
            }
        }
        pub(super) fn observe(&self) -> Result<Pending<'_, impl Selection + '_>, ReadError> {
            let active = self.active.read().unwrap();
            let generation = active.ok_or(ReadError::Unavailable)?;
            Ok(Pending {
                origin: &self.active,
                generation,
                selection: Probe {
                    origin: &self.active,
                    count: &self.fetches,
                    inner: self.source.observe(VAULT)?,
                },
            })
        }
        pub(super) fn deliver(
            &self,
            work: Pending<'_, impl Selection>,
            receive: impl FnOnce(Snapshot),
        ) -> Result<(), ReadError> {
            if !std::ptr::eq(work.origin, &self.active) {
                return Err(ReadError::Unavailable);
            }
            let active = self.active.read().unwrap();
            if *active != Some(work.generation) {
                return Err(ReadError::Unavailable);
            }
            receive(work.selection.fetch()?);
            drop(active);
            Ok(())
        }
    }
}

fn handoff(source: &impl Storage, identical: &impl Storage) {
    use supervisor::Installation;
    let slot = Installation::new(source);
    let twin = Installation::new(identical);
    let mut deliveries = 0;
    let work = slot.observe().unwrap();
    assert!(matches!(
        twin.deliver(work, |_| deliveries += 1),
        Err(ReadError::Unavailable)
    ));
    let stale = slot.observe().unwrap();
    let retired = slot.observe().unwrap();
    *slot.active.write().unwrap() = None;
    assert!(matches!(slot.observe(), Err(ReadError::Unavailable)));
    assert!(matches!(
        twin.deliver(retired, |_| deliveries += 1),
        Err(ReadError::Unavailable)
    ));
    *slot.active.write().unwrap() = Some(2);
    assert!(matches!(
        slot.deliver(stale, |_| deliveries += 1),
        Err(ReadError::Unavailable)
    ));
    assert_eq!(
        (slot.fetches.get(), twin.fetches.get(), deliveries),
        (0, 0, 0)
    );
    let current = slot.observe().unwrap();
    slot.deliver(current, |_| {
        assert!(matches!(
            slot.active.try_write(),
            Err(TryLockError::WouldBlock)
        ));
        deliveries += 1;
    })
    .unwrap();
    assert_eq!((slot.fetches.get(), deliveries), (1, 1));
    assert!(slot.active.try_write().is_ok());
}
