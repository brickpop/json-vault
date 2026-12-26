use super::*;
use crate::{View, bytes::MemoryStage};
use engine::Settlement;
pub(super) use engine::SwitchError;
#[derive(Debug, PartialEq, Eq)]
pub enum PublishError {
    Rejected(GitError),
    Unknown,
}
impl From<GitError> for PublishError {
    fn from(error: GitError) -> Self {
        Self::Rejected(error)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Publisher {
    /// The sole publisher has returned or was reaped. No queued or delegated copy can run.
    Stopped,
    Unknown,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Resolution {
    Confirmed(Head),
    Unchanged,
    Unresolved,
}

/// A frozen full replacement. Retain the receipt before consuming the plan.
pub struct Plan<'a> {
    git: &'a LocalGit,
    bytes: BytePlan,
    schema: DbSchema,
    limits: Limits,
}

impl LocalGit {
    pub fn prepare_plain_create(&self, name: &str, view: &View) -> Result<Plan<'_>> {
        engine::basename(name)?;
        self.prepare(name, None, view)
    }
    pub fn prepare_plain_save(&self, base: &Head, view: &View) -> Result<Plan<'_>> {
        self.prepare(&base.name, Some(base), view)
    }
    fn prepare(&self, name: &str, base: Option<&Head>, view: &View) -> Result<Plan<'_>> {
        let binding = crate::serialization::binding(&view.0);
        if base.is_some_and(|b| b.binding != binding) {
            return Err(Binding);
        }
        let files = plain::write(view, MemoryStage::new()).map_err(codec_error)?;
        let repository = match base {
            Some(b) => b.repository.clone(),
            None => engine::random()?,
        };
        let bytes = BytePlan::new(
            name,
            graph::Profile::Plain,
            repository,
            binding,
            base.map(|h| h.commit),
            files,
        )?;
        Ok(Plan {
            git: self,
            bytes,
            schema: view.0.schema(),
            limits: view.0.limits,
        })
    }

    /// Use the original trusted parent and independently selected destination.
    pub fn resolve_plain(
        &self,
        name: &str,
        schema: DbSchema,
        limits: Limits,
        receipt: &Receipt,
        publisher: Publisher,
    ) -> Result<Resolution> {
        engine::basename(name)?;
        limits.validate().map_err(|_| InvalidInput)?;
        let parent = self.parent.lock()?;
        if publisher != Publisher::Stopped
            || receipt.target.name != name
            || crate::serialization::fingerprint(schema._version, schema.models.iter())
                != receipt.target.binding
        {
            return Ok(Resolution::Unresolved);
        }
        Ok(receipt
            .resolve(&parent, |graph| {
                require(graph.meta.profile == graph::Profile::Plain)?;
                plain::open(schema, limits, &graph.files).map_err(codec_error)?;
                Ok::<_, GitError>(())
            })
            .unwrap_or(Resolution::Unresolved))
    }
}

impl Receipt {
    pub(super) fn resolve<E: From<GitError>>(
        &self,
        parent: &engine::Guard,
        verify: impl FnOnce(&graph::Graph) -> std::result::Result<(), E>,
    ) -> std::result::Result<Resolution, E> {
        Ok(match self.evidence().resolve(parent, verify)? {
            Settlement::Confirmed => Resolution::Confirmed(self.target()),
            Settlement::Unchanged => Resolution::Unchanged,
            Settlement::Unresolved => Resolution::Unresolved,
        })
    }
    pub(super) fn evidence(&self) -> engine::Evidence {
        let h = &self.target;
        engine::Evidence {
            name: h.name.clone(),
            repository: h.repository.clone(),
            commit: h.commit,
            parent: self.parent,
            attempt: self.attempt.clone(),
        }
    }
}
impl Plan<'_> {
    pub fn receipt(&self) -> Receipt {
        self.bytes.receipt.clone()
    }

    pub fn publish(self) -> std::result::Result<Head, PublishError> {
        let head = self.bytes.receipt.target();
        self.bytes
            .publish(self.git, |graph| {
                require(graph.meta.profile == graph::Profile::Plain)?;
                plain::open(self.schema, self.limits, &graph.files).map_err(codec_error)?;
                Ok::<_, GitError>(())
            })
            .map_err(|error| match error {
                SwitchError::Rejected(e) => PublishError::Rejected(e),
                SwitchError::Unknown => PublishError::Unknown,
            })?;
        Ok(head)
    }
}

// Storage receives encoded objects and public evidence only.
pub(super) struct BytePlan {
    pub(super) receipt: Receipt,
    pub(super) plan: engine::BytePlan,
}
impl BytePlan {
    #[cfg(all(test, target_os = "linux", feature = "client-codec"))]
    pub(super) fn matches(&self, files: &MemoryFiles) -> bool {
        let e = self.plan.evidence();
        let h = &self.receipt.target;
        e.name == h.name
            && e.repository == h.repository
            && e.commit == h.commit
            && e.parent == self.receipt.parent
            && e.attempt == self.receipt.attempt
            && self.plan.matches_files(files)
    }

    pub(super) fn new(
        name: &str,
        profile: graph::Profile,
        repository: String,
        binding: String,
        parent: Option<ObjectId>,
        files: impl Into<std::sync::Arc<MemoryFiles>>,
    ) -> Result<Self> {
        let plan = engine::BytePlan::shared(name, profile, repository, parent, files.into())?;
        let e = plan.evidence();
        let target = Head {
            name: e.name.clone(),
            repository: e.repository.clone(),
            commit: e.commit,
            binding,
        };
        let receipt = Receipt {
            target,
            parent,
            attempt: e.attempt.clone(),
        };
        Ok(Self { receipt, plan })
    }
    pub(super) fn publish<E: From<GitError>>(
        self,
        git: &LocalGit,
        verify: impl FnOnce(&graph::Graph) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), SwitchError<E>> {
        self.plan.publish(&git.parent, verify)
    }
}
