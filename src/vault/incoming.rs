use super::*;
use crate::{Remote, RowConflict, git::remote::Fetched, merge::Comparison};

pub(super) struct Pending {
    pub pack: Fetched,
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
    /// Whether saving would change the last saved key envelope, even for equal password text.
    pub fn changes_password(&self) -> bool {
        self.changes_password
    }
    /// The local key changed since the common base. Review all incoming rows before merging.
    pub fn retired_password(&self) -> bool {
        self.retired_password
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
impl Vault {
    /// Compare the host with the current live rows, without publishing any changes.
    /// Sends a sample of local commit IDs, including unpushed IDs, to avoid downloading
    /// history twice. Returns None if the host has nothing new.
    pub fn fetch(
        &self,
        remote: &Remote,
        passwords: &[&str],
    ) -> Result<Option<Incoming>, VaultError> {
        let (local, _) = open_repo(&self.path)?;
        let Some(pack) = remote.fetch(
            &local,
            self.head(),
            |tip| {
                let saved = self.saved.read().unwrap();
                // A pending merge replaces the saved head for this comparison.
                if tip == saved.pending.as_ref().map_or(saved.head, |p| p.pack.head) {
                    return Ok(None);
                }
                drop(saved);
                stage(self.path.parent().ok_or(NotFound)?).map(Some)
            },
            MAX_OBJECT,
        )?
        else {
            return Ok(None);
        };
        let repo = pack.repository(MAX_OBJECT)?;
        loop {
            let (head, prior, keys) = {
                let saved = self.saved.read().unwrap();
                (saved.head, saved.pending.clone(), saved.keys.clone())
            };
            let current = |s: &Saved| {
                s.head == head
                    && s.pending.as_ref().map(Arc::as_ptr) == prior.as_ref().map(Arc::as_ptr)
            };
            let Some(base) = pack.base(
                &repo,
                &local,
                head,
                prior.as_ref().map(|p| &p.pack),
                MAX_OBJECT,
            )?
            else {
                if current(&self.saved.read().unwrap()) {
                    return Ok(None);
                }
                continue;
            };
            let limits = self.db.view().0.limits;
            let read = |id| {
                let tree = git::snapshot(&repo, id)?;
                let raw = tree.file(&repo, codec::HEADER, codec::MANIFEST)?;
                let parent = tree.parent.map(|p| p.to_string());
                Ok::<_, VaultError>((tree, raw, parent))
            };
            let (tip, raw, parent) = read(pack.head)?;
            let (tree, previous, ancestor) = read(base)?;
            let local_key = prior.as_ref().map_or(keys.as_ref(), |p| p.next.as_ref());
            let held = [
                keys.as_deref(),
                prior.as_ref().and_then(|p| p.host.as_deref()),
                local_key.map(Arc::as_ref),
            ];
            let held: Vec<_> = held.into_iter().flatten().collect();
            let (layout, old) = codec::Layout::fetched(
                (&raw, parent.as_deref()),
                (&previous, ancestor.as_deref()),
                &held,
                passwords,
            )?;
            let (base, _) = Self::decode(&repo, tree, &old, self.schema.clone(), limits)?;
            let (host, digests) = Self::decode(&repo, tip, &layout, self.schema.clone(), limits)?;
            let live = {
                let saved = self.saved.read().unwrap();
                if !current(&saved) {
                    continue;
                }
                self.db.0.snapshot()
            };
            let view = host.view();
            let rows = Comparison::new(base.0.snapshot(), live, &view.0);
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
            let changes_password = different(next.as_deref(), keys.as_deref());
            let pending = Pending {
                rekey: different(next.as_deref(), host.as_deref()),
                host,
                next,
                pack,
                view: View(view.0.clone()),
                digests,
                upgrade: layout.version < self.schema.version,
            };
            return Ok(Some(Incoming {
                saved: head,
                rows,
                view,
                pending: Mutex::new(Some(pending)),
                changes_password,
                retired_password,
            }));
        }
    }

    /// Apply independent changes and the supplied choices together in memory.
    /// Save to advance main. A changed snapshot returns `Stale` before checking choices.
    /// Missing choices or partial updates for conflicts or incoming changes return
    /// `Unresolved`. Supply a Put or Delete for each conflict and override.
    /// Retry corrected choices with the same Incoming while its snapshot is current.
    pub fn merge(&self, incoming: &Incoming, edits: Vec<Edit>) -> Result<(), VaultError> {
        let _op = crate::edit::reserve(&self.operation)?;
        let _writer = crate::edit::reserve(&self.db.0.writer)?;
        let local = &incoming.rows.local;
        if self.head() != incoming.saved || local.revision != self.db.view().revision() {
            return Err(Stale);
        }
        let edits = incoming
            .rows
            .batch(&incoming.view.0, edits)
            .ok_or(Unresolved)?;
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
