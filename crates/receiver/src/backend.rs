use super::*;
use git::GitError;

pub(super) fn storage(error: GitError) -> Error {
    match error {
        GitError::Busy => Busy,
        GitError::UnsupportedStorage => Unsupported,
        GitError::LimitExceeded => Limit,
        GitError::InvalidInput => Invalid,
        GitError::Io => Unknown,
        _ => Damaged,
    }
}

impl Backend {
    pub(super) fn lock(&self) -> Result<Option<git::Guard>> {
        match self {
            Self::Git { parent, .. } => parent.lock().map(Some).map_err(storage),
            Self::Opaque { .. } => Ok(None),
        }
    }
}

fn git_snapshot(
    binding: &Binding,
    id: git::ObjectId,
    meta: &git::graph::Commit,
    files: git::MemoryFiles,
) -> Result<Snapshot> {
    if meta.profile != git::graph::Profile::Encrypted
        || framing::decode::<16>(&meta.repository).map_err(|_| Damaged)? != binding.vault
    {
        return Err(Damaged);
    }
    let package = Package {
        manifest: files.manifest,
        files: files.blobs,
    };
    let parent = meta
        .parent
        .map(|p| p.as_bytes().try_into().map_err(|_| Damaged))
        .transpose()?;
    package::check(binding.vault, &package, parent).map_err(|_| Damaged)?;
    let head = Head {
        revision: id.as_bytes().to_vec(),
        parent,
        successor: id.as_bytes().try_into().map_err(|_| Damaged)?,
        fingerprint: package.fingerprint(),
        proof: Proof::Git {
            attempt: framing::decode(&meta.attempt).map_err(|_| Damaged)?,
        },
    };
    Ok(Snapshot { head, package })
}

impl State {
    pub(super) fn current(
        &self,
        binding: &Binding,
        guard: Option<&git::Guard>,
    ) -> Result<Snapshot> {
        let current = match &self.backend {
            Backend::Git { name, .. } => {
                let (id, graph) = guard.ok_or(Unknown)?.load(name).map_err(storage)?;
                git_snapshot(binding, id, &graph.meta, graph.files)?
            }
            Backend::Opaque { snapshot, .. } => {
                let head = &snapshot.head;
                package::check(binding.vault, &snapshot.package, head.parent)
                    .map_err(|_| Damaged)?;
                if head.proof != Proof::Opaque
                    || head.successor != sha(&snapshot.package.manifest)
                    || head.fingerprint != snapshot.package.fingerprint()
                {
                    return Err(Damaged);
                }
                snapshot.clone()
            }
        };
        if current.head != self.accepted {
            return Err(Unknown);
        }
        Ok(current)
    }
    pub(super) fn record(&mut self, e: Evidence, outcome: Outcome) -> Outcome {
        if let Outcome::Accepted(head) = &outcome {
            self.accepted = head.clone();
        }
        self.terminal.insert(e.attempt, (e, outcome.clone()));
        outcome
    }
    pub(super) fn publish(
        &mut self,
        guard: Option<&git::Guard>,
        e: Evidence,
        next: Package,
    ) -> Result<Outcome> {
        let fingerprint = next.fingerprint();
        let parent = Some(self.accepted.successor);
        let name = match &mut self.backend {
            Backend::Opaque { snapshot, prefix } => {
                let n = self.terminal.len() + 1;
                let mut revision = vec![*prefix];
                revision.extend(n.to_string().bytes());
                let head = Head {
                    revision,
                    parent,
                    successor: sha(&next.manifest),
                    fingerprint,
                    proof: Proof::Opaque,
                };
                *snapshot = Snapshot {
                    head: head.clone(),
                    package: next,
                };
                return Ok(self.record(e, Outcome::Accepted(head)));
            }
            Backend::Git { name, .. } => name,
        };
        let guard = guard.ok_or(Unknown)?;
        let base = git::ObjectId::from_bytes_or_panic(&self.accepted.successor);
        let vault = format!("{:032x}", u128::from_be_bytes(e.binding.vault));
        let plan = git::BytePlan::new(
            name,
            git::graph::Profile::Encrypted,
            vault,
            Some(base),
            git::MemoryFiles {
                manifest: next.manifest,
                blobs: next.files,
            },
        )
        .map_err(storage)?;
        let receipt = plan.evidence().clone();
        let target = Head {
            revision: receipt.commit.as_bytes().to_vec(),
            parent,
            successor: receipt.commit.as_bytes().try_into().map_err(|_| Damaged)?,
            fingerprint,
            proof: Proof::Git {
                attempt: framing::decode(&receipt.attempt).map_err(|_| Damaged)?,
            },
        };
        let binding = e.binding;
        self.pending = Some(Pending {
            evidence: e,
            receipt,
            target,
        });
        let result = plan.publish_guarded(guard, |prior| {
            let (id, graph) = prior.ok_or(GitError::Damaged)?;
            let current = git_snapshot(&binding, id, &graph.meta, graph.files)
                .map_err(|_| GitError::Damaged)?;
            if current.head != self.accepted {
                return Err(GitError::Conflict);
            }
            Ok::<_, GitError>(())
        });
        if result.is_err() {
            return Err(Unknown);
        }
        self.settle(guard)
    }
    pub(super) fn settle(&mut self, guard: &git::Guard) -> Result<Outcome> {
        let p = self.pending.as_ref().ok_or(Unknown)?;
        let observed = p
            .receipt
            .resolve_selected(guard, |id, meta, files| {
                let actual = git_snapshot(&p.evidence.binding, id, meta, files)
                    .map_err(|_| GitError::Damaged)?;
                let expected = if id == p.receipt.commit {
                    &p.target
                } else {
                    &self.accepted
                };
                if &actual.head != expected {
                    return Err(GitError::Damaged);
                }
                Ok(())
            })
            .map_err(|_| Unknown)?;
        let outcome = match observed {
            git::Settlement::Confirmed => Outcome::Accepted(p.target.clone()),
            git::Settlement::Unchanged => Outcome::Refused(Closed),
            git::Settlement::Unresolved => return Err(Unknown),
        };
        let pending = self.pending.take().ok_or(Unknown)?;
        Ok(self.record(pending.evidence, outcome))
    }
}
