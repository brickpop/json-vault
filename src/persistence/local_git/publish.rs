use super::*;
use crate::{View, bytes::MemoryStage, validation::MIB};
use flate2::{Compression, write::ZlibEncoder};
use rustix::fs::{self, RenameFlags};
use std::io::Write;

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

struct Object {
    id: ObjectId,
    kind: Kind,
    data: Vec<u8>,
}
impl Object {
    fn new(kind: Kind, data: Vec<u8>) -> Result<Self> {
        let id = gix_object::compute_hash(SHA256, kind, &data).map_err(|_| Io)?;
        Ok(Self { id, kind, data })
    }
    fn install(&self, objects: &Dir, tmp: &Dir) -> Result<()> {
        let name = self.id.to_string();
        let (prefix, suffix) = name.split_at(2);
        let bucket = if objects.absent(prefix)? {
            objects.mkdir(prefix)?
        } else {
            objects.dir(prefix)?
        };
        if !bucket.absent(suffix)? {
            return Ok(());
        } // Verified with every other object before switch.
        let mut z = ZlibEncoder::new(Vec::new(), Compression::fast());
        z.write_all(&gix_object::encode::loose_header(
            self.kind,
            self.data.len() as u64,
        ))
        .map_err(|_| Io)?;
        z.write_all(&self.data).map_err(|_| Io)?;
        let temp = random()?;
        let f = tmp.put(&temp, &z.finish().map_err(|_| Io)?)?;
        files::same(&f, &tmp.file(&temp)?)?;
        fs::renameat_with(&tmp.0, &temp, &bucket.0, suffix, RenameFlags::NOREPLACE)
            .map_err(|_| Io)?;
        files::same(&f, &bucket.file(suffix)?)
    }
}

fn random() -> Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| Io)?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

/// A frozen full replacement. Retain the receipt before consuming the plan.
pub struct Plan<'a> {
    git: &'a LocalGit,
    receipt: Receipt,
    objects: Vec<Object>,
    schema: DbSchema,
    limits: Limits,
}

impl LocalGit {
    pub fn prepare_plain_create(&self, name: &str, view: &View) -> Result<Plan<'_>> {
        files::basename(name)?;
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
        let mut objects = Vec::new();
        let mut tree = Vec::new();
        let entries = files
            .blobs
            .into_iter()
            .enumerate()
            .map(|(i, data)| (format!("{i:03}"), data))
            .chain(std::iter::once(("manifest".into(), files.manifest)));
        for (slot, data) in entries {
            let object = Object::new(Kind::Blob, data)?;
            tree.extend_from_slice(format!("100644 {slot}\0").as_bytes());
            tree.extend_from_slice(object.id.as_bytes());
            objects.push(object);
        }
        let tree = Object::new(Kind::Tree, tree)?;
        let meta = graph::Commit {
            tree: tree.id,
            parent: base.map(|h| h.commit),
            repository: match base {
                Some(b) => b.repository.clone(),
                None => random()?,
            },
            attempt: random()?,
        };
        let commit = Object::new(Kind::Commit, meta.encode())?;
        let target = Head {
            name: name.to_owned(),
            repository: meta.repository,
            binding,
            commit: commit.id,
        };
        objects.extend([tree, commit]);
        let schema = DbSchema {
            _version: view.0.version,
            models: view
                .0
                .tables
                .iter()
                .map(|(k, t)| (k.clone(), (*t.model).clone()))
                .collect(),
        };
        Ok(Plan {
            git: self,
            objects,
            schema,
            limits: view.0.limits,
            receipt: Receipt {
                target,
                parent: meta.parent,
                attempt: meta.attempt,
            },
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
        files::basename(name)?;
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
            .resolve(&parent, schema, limits)
            .unwrap_or(Resolution::Unresolved))
    }
}

impl Receipt {
    fn resolve(&self, parent: &Dir, schema: DbSchema, limits: Limits) -> Result<Resolution> {
        let name = &self.target.name;
        if parent.absent(name)? {
            require(self.parent.is_none())?;
            files::sync(&parent.0)?;
            require(parent.absent(name)?)?;
            return Ok(Resolution::Unchanged);
        }
        let root = parent.dir(name)?;
        let (objects, id) = root.layout()?;
        let graph = graph::load(objects, id)?;
        require(graph.meta.repository == self.target.repository)?;
        let outcome = if id == self.target.commit {
            require(graph.meta.parent == self.parent && graph.meta.attempt == self.attempt)?;
            Resolution::Confirmed(self.target())
        } else {
            require(Some(id) == self.parent)?;
            Resolution::Unchanged
        };
        plain::open(schema, limits, &graph.files).map_err(codec_error)?;
        root.flush(&graph.members)?;
        files::sync(&parent.0)?;
        recheck(parent, name, &root, id)?;
        Ok(outcome)
    }
}

fn recheck(parent: &Dir, name: &str, root: &Dir, id: ObjectId) -> Result<()> {
    parent.check()?;
    files::same(&root.0, &parent.dir(name)?.0)?;
    require(root.layout()?.1 == id)
}

fn initialize(root: &Dir, reference: &[u8]) -> Result<()> {
    root.put("config", files::CONFIG)?;
    root.put("HEAD", files::HEAD)?;
    root.mkdir("jv-tmp")?;
    let objects = root.mkdir("objects")?;
    objects.mkdir("info")?;
    objects.mkdir("pack")?;
    let refs = root.mkdir("refs")?;
    refs.mkdir("tags")?;
    refs.mkdir("heads")?.put("vault", reference)?;
    Ok(())
}

impl Plan<'_> {
    pub fn receipt(&self) -> Receipt {
        self.receipt.clone()
    }

    pub fn publish(self) -> std::result::Result<Head, PublishError> {
        use PublishError::{Rejected, Unknown};
        let parent = self.git.parent.lock()?;
        let target = self.receipt.target;
        let name = &target.name;
        let reference = format!("{}\n", target.commit);
        let stage = format!(".vault-stage-{}", self.receipt.attempt);
        let root = if let Some(base) = self.receipt.parent {
            let root = parent.dir(name)?;
            let (objects, id) = root.layout()?;
            let graph = graph::load(objects, id)?;
            plain::open(self.schema, self.limits, &graph.files).map_err(codec_error)?;
            if id != base || graph.meta.repository != target.repository {
                return Err(Rejected(Conflict));
            }
            root
        } else {
            if !parent.absent(name)? {
                return Err(Rejected(Exists));
            }
            let root = parent.mkdir(&stage)?;
            initialize(&root, reference.as_bytes())?;
            root
        };
        let tmp = root.dir("jv-tmp")?;
        let mut store = loose::Store {
            objects: root.dir("objects")?,
            remaining: 80 * MIB as u64,
        };
        for obj in &self.objects {
            obj.install(&store.objects, &tmp)?;
        }
        let mut ids = Vec::new();
        for obj in &self.objects {
            require(store.load(obj.id, obj.kind, obj.data.len())? == obj.data)?;
            ids.push(obj.id);
        }
        root.flush(&ids)?;
        if let Some(base) = self.receipt.parent {
            let heads = root.dir("refs")?.dir("heads")?;
            let temp = random()?;
            let handle = tmp.put(&temp, reference.as_bytes())?;
            files::same(&handle, &tmp.file(&temp)?)?;
            recheck(&parent, name, &root, base)?;
            #[cfg(test)]
            tests::publication::switching(false);
            fs::renameat(&tmp.0, &temp, &heads.0, "vault").map_err(|_| Unknown)?;
            #[cfg(test)]
            tests::publication::switching(true);
            root.flush_ref().map_err(|_| Unknown)?;
        } else {
            recheck(&parent, &stage, &root, target.commit)?;
            if !parent.absent(name)? {
                return Err(Rejected(Exists));
            }
            #[cfg(test)]
            tests::publication::switching(false);
            fs::renameat_with(&parent.0, &stage, &parent.0, name, RenameFlags::NOREPLACE)
                .map_err(|_| Unknown)?;
            #[cfg(test)]
            tests::publication::switching(true);
        }
        files::sync(&parent.0).map_err(|_| Unknown)?;
        recheck(&parent, name, &root, target.commit).map_err(|_| Unknown)?;
        Ok(target)
    }
}
