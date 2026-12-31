use super::*;
#[cfg(not(target_arch = "wasm32"))]
use crate::{Remote, git::remote::Fetched};
use crate::{RowConflict, merge::Comparison};
#[cfg(target_arch = "wasm32")]
pub(super) type Source = git::Version;

#[cfg(not(target_arch = "wasm32"))]
pub(super) struct Source {
    pub pack: Fetched,
    pub boundary: CommitId,
}
pub(super) struct Pending {
    pub source: Source,
    pub head: CommitId,
    pub view: View,
    pub digests: codec::Digests,
    pub upgrade: bool,
    pub host: Option<Arc<Keys>>,
    pub next: Option<Arc<Keys>>,
    pub rekey: bool,
}

/// A comparison with one fetched version, valid for the original handle and revision.
pub struct Incoming {
    saved: CommitId,
    rows: Comparison,
    view: View,
    pending: Mutex<Option<Pending>>,
    changes_password: bool,
    retired_password: bool,
}
impl Incoming {
    /// Borrow the verified host snapshot at fetch time, including unchanged rows.
    /// This read-only view precedes the merge. Passing its revision to the
    /// local [crate::Database::apply] returns [crate::Error::Stale].
    pub fn view(&self) -> &View {
        &self.view
    }

    /// Whether saving would change the last saved key envelope, even for equal password text.
    pub fn changes_password(&self) -> bool {
        self.changes_password
    }
    /// The local key changed since the common base. Review all incoming rows before merging.
    pub fn retired_password(&self) -> bool {
        self.retired_password
    }

    /// Complete merge batch for these choices at fetch time. Use [View::broken] and [View::with]
    /// on the same revision. Fetch again after Stale. Never log the returned rows.
    pub fn edits(&self, choices: Vec<Edit>) -> Result<Vec<Edit>, VaultError> {
        self.rows.batch(&self.view.0, choices).ok_or(Unresolved)
    }
    /// Independent host edits, excluding conflicts.
    pub fn changes(&self) -> Vec<Edit> {
        self.rows.changes(&self.view.0)
    }
    /// Rows that need a whole-row choice.
    pub fn conflicts(&self) -> Vec<RowConflict> {
        self.rows.conflicts(&self.view.0)
    }
}
#[cfg(not(target_arch = "wasm32"))]
impl Vault {
    /// Compare the host with the current live rows, without publishing any changes.
    /// Sends a sample of local commit IDs, including unpushed IDs, to avoid downloading
    /// history twice. Returns None if the host has nothing new.
    /// Fetch verifies the new history and opens the base and tip. It does
    /// not check old objects before the shared boundary for damage.
    pub fn fetch(
        &self,
        remote: &Remote,
        passwords: &[&str],
    ) -> Result<Option<Incoming>, VaultError> {
        remote.transfer(|| self.fetch_inner(remote, passwords))
    }

    fn fetch_inner(
        &self,
        remote: &crate::Remote,
        passwords: &[&str],
    ) -> Result<Option<Incoming>, VaultError> {
        let (local, _) = open_repo(&self.path)?;
        let Some(pack) = remote.fetch(
            &local,
            || {
                let saved = self.session.saved.read().unwrap();
                (saved.head, saved.pending.as_ref().map(|p| p.head))
            },
            &self.path,
            MAX_OBJECT,
        )?
        else {
            return Ok(None);
        };
        let repo = pack.repository(MAX_OBJECT)?;
        loop {
            remote.checkpoint()?;
            let (head, prior, keys) = {
                let saved = self.session.saved.read().unwrap();
                (saved.head, saved.pending.clone(), saved.keys.clone())
            };
            let current = |s: &Saved| {
                s.head == head
                    && s.pending.as_ref().map(Arc::as_ptr) == prior.as_ref().map(Arc::as_ptr)
            };
            let Some((base, boundary)) = pack.base(
                &repo,
                &local,
                head,
                prior.as_ref().map(|p| &p.source.pack),
                remote,
                MAX_OBJECT,
            )?
            else {
                if current(&self.session.saved.read().unwrap()) {
                    return Ok(None);
                }
                continue;
            };
            remote.checkpoint()?;
            let verified = self.session.verify(
                &repo,
                base,
                pack.head,
                prior.as_deref(),
                keys.as_ref(),
                passwords
                    .iter()
                    .map(|&password| remote.checkpoint().map(|_| password)),
            )?;
            remote.checkpoint()?;
            let live = {
                let saved = self.session.saved.read().unwrap();
                if !current(&saved) {
                    continue;
                }
                self.session.db.0.snapshot()
            };
            return Ok(Some(verified.incoming(
                head,
                live,
                Source { pack, boundary },
            )));
        }
    }

    /// Apply independent changes and the supplied choices together in memory.
    /// Save to advance main. A changed snapshot returns `Stale` before checking choices.
    /// Missing choices or partial updates for conflicts or incoming changes return
    /// `Unresolved`. Supply a Put or Delete for each conflict and override.
    /// Retry corrected choices with the same Incoming while its snapshot is current.
    pub fn merge(&self, incoming: &Incoming, edits: Vec<Edit>) -> Result<(), VaultError> {
        let _op = crate::edit::reserve(&self.operation)?;
        self.session.merge(incoming, edits)
    }
}

impl Session {
    pub(super) fn merge(&self, incoming: &Incoming, edits: Vec<Edit>) -> Result<(), VaultError> {
        let _writer = crate::edit::reserve(&self.db.0.writer)?;
        let local = &incoming.rows.local;
        // A comparison with new host rows always settles any earlier
        // submission. A new one can appear without advancing either revision.
        #[cfg(target_arch = "wasm32")]
        if self.saved.read().unwrap().sent.is_some() {
            return Err(Stale);
        }
        if self.head() != incoming.saved || local.revision != self.db.view().revision() {
            return Err(Stale);
        }
        let edits = incoming.edits(edits)?;
        let (changes, budget) = local.prepare(edits.into_iter().map(Ok))?;
        let mut saved = self.saved.write().unwrap();
        self.db.publish(local, changes, budget)?;
        saved.pending = Some(Arc::new(
            incoming
                .pending
                .lock()
                .unwrap()
                .take()
                .expect("unique live revision"),
        ));
        Ok(())
    }
}

// Authenticate both endpoints before choosing a key or comparing live edits.
// The caller rechecks its saved state after this potentially expensive step.
pub(super) struct Verified {
    #[cfg(target_arch = "wasm32")]
    pub source: Source,
    base: Snapshot,
    head: CommitId,
    view: View,
    digests: codec::Digests,
    upgrade: bool,
    host: Option<Arc<Keys>>,
    next: Option<Arc<Keys>>,
    rekey: bool,
    changes_password: bool,
    retired_password: bool,
}

impl Session {
    pub(super) fn verify<'a>(
        &self,
        repo: &git::Repository,
        base: CommitId,
        head: CommitId,
        prior: Option<&Pending>,
        keys: Option<&Arc<Keys>>,
        passwords: impl Iterator<Item = Result<&'a str, VaultError>> + Clone,
    ) -> Result<Verified, VaultError> {
        let limits = self.db.view().0.limits;
        let read = |id| {
            let tree = git::snapshot(repo, id)?;
            let raw = tree.file(repo, codec::HEADER, codec::MANIFEST)?;
            let parent = tree.parent.map(|p| p.to_string());
            Ok::<_, VaultError>((tree, raw, parent))
        };
        let (mut tip, raw, parent) = read(head)?;
        let (mut tree, previous, ancestor) = read(base)?;
        let local_key = prior.map_or(keys, |p| p.next.as_ref());
        let held = [
            keys.map(Arc::as_ref),
            prior.and_then(|p| p.host.as_deref()),
            local_key.map(Arc::as_ref),
        ];
        let held: Vec<_> = held.into_iter().flatten().collect();
        let (layout, old) = codec::Layout::fetched(
            (&raw, parent.as_deref()),
            (&previous, ancestor.as_deref()),
            &held,
            passwords,
        )?;
        let (base, _) = Session::decode(repo, &mut tree, &old, self.schema.clone(), limits)?;
        let base = base.comparison()?;
        let (host, digests) =
            Session::decode(repo, &mut tip, &layout, self.schema.clone(), limits)?;
        let view = host.finish()?.view();

        // Prefer a published change. If only this device rotated, never restore the old key.
        let host = layout.keys.map(Arc::new);
        let different =
            |a: Option<&Keys>, b: Option<&Keys>| a.zip(b).is_some_and(|(x, y)| !x.same(y));
        let retired_password = different(local_key.map(Arc::as_ref), old.keys.as_ref());
        let next = if different(host.as_deref(), old.keys.as_ref()) {
            host.clone()
        } else {
            local_key.cloned()
        };
        let changes_password = different(next.as_deref(), keys.map(Arc::as_ref));
        Ok(Verified {
            #[cfg(target_arch = "wasm32")]
            source: git::Version::retain(repo, tip)?,
            base,
            head,
            view,
            digests,
            upgrade: layout.version < self.schema.version,
            rekey: different(next.as_deref(), host.as_deref()),
            host,
            next,
            changes_password,
            retired_password,
        })
    }
}
impl Verified {
    pub(super) fn incoming(self, saved: CommitId, live: Snapshot, source: Source) -> Incoming {
        let rows = Comparison::new(self.base, live, &self.view.0);
        let pending = Pending {
            head: self.head,
            source,
            rekey: self.rekey,
            host: self.host,
            next: self.next,
            view: View(self.view.0.clone()),
            digests: self.digests,
            upgrade: self.upgrade,
        };
        Incoming {
            saved,
            rows,
            view: self.view,
            pending: Mutex::new(Some(pending)),
            changes_password: self.changes_password,
            retired_password: self.retired_password,
        }
    }
}
