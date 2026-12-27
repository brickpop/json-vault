use super::*;
use flate2::{Compression, write::ZlibEncoder};
use std::io::Write;

use std::sync::Arc;
enum Data {
    Blob(Arc<MemoryFiles>, usize),
    Encoded(Vec<u8>),
}
impl std::ops::Deref for Data {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Self::Blob(files, i) => {
                if *i == files.blobs.len() {
                    &files.manifest
                } else {
                    &files.blobs[*i]
                }
            }
            Self::Encoded(bytes) => bytes,
        }
    }
}
struct Object {
    id: ObjectId,
    kind: Kind,
    data: Data,
}
impl Object {
    fn new(kind: Kind, data: Data) -> Result<Self> {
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
        tmp.install(&temp, &bucket, suffix).map_err(|_| Io)?;
        files::same(&f, &bucket.file(suffix)?)
    }
}

pub fn random() -> Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| Io)?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

#[derive(Clone)]
pub struct Evidence {
    pub name: String,
    pub repository: String,
    pub commit: ObjectId,
    pub parent: Option<ObjectId>,
    pub attempt: String,
}
pub enum Settlement {
    Confirmed,
    Unchanged,
    Unresolved,
}
impl Evidence {
    pub fn resolve<E: From<GitError>>(
        &self,
        guard: &Guard,
        verify: impl FnOnce(&graph::Graph) -> std::result::Result<(), E>,
    ) -> std::result::Result<Settlement, E> {
        self.settle(guard, |_, g| verify(g))
    }
    pub fn resolve_selected<E: From<GitError>>(
        &self,
        guard: &Guard,
        verify: impl FnOnce(ObjectId, &graph::Commit, MemoryFiles) -> std::result::Result<(), E>,
    ) -> std::result::Result<Settlement, E> {
        self.settle(guard, |id, g| {
            verify(id, &g.meta, std::mem::take(&mut g.files))
        })
    }
    fn settle<E: From<GitError>>(
        &self,
        guard: &Guard,
        verify: impl FnOnce(ObjectId, &mut graph::Graph) -> std::result::Result<(), E>,
    ) -> std::result::Result<Settlement, E> {
        let parent = &guard.0;
        let name = &self.name;
        basename(name)?;
        if parent.absent(name)? {
            if self.parent.is_some() {
                return Ok(Settlement::Unresolved);
            }
            files::sync(&parent.0)?;
            require(parent.absent(name)?)?;
            return Ok(Settlement::Unchanged);
        }
        let root = parent.dir(name)?;
        let (objects, id) = root.layout()?;
        if id != self.commit && Some(id) != self.parent {
            return Ok(Settlement::Unresolved);
        }
        let mut graph = graph::load(objects, id)?;
        verify(id, &mut graph)?;
        require(graph.meta.repository == self.repository)?;
        let outcome = if id == self.commit {
            require(graph.meta.parent == self.parent && graph.meta.attempt == self.attempt)?;
            Settlement::Confirmed
        } else {
            Settlement::Unchanged
        };

        root.flush(&graph.members)?;
        files::sync(&parent.0)?;
        recheck(parent, name, &root, id)?;
        Ok(outcome)
    }
}

fn recheck(parent: &Dir, name: &str, root: &Dir, id: ObjectId) -> Result<()> {
    parent.check()?;
    let named = parent.dir(name)?;
    files::same(&root.0, &named.0)?;
    require(named.layout()?.1 == id)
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

// Storage receives encoded objects and public evidence only.
pub struct BytePlan {
    profile: graph::Profile,
    evidence: Evidence,
    objects: Vec<Object>,
}
pub enum SwitchError<E> {
    Rejected(E),
    Unknown,
}
impl<E: From<GitError>> From<GitError> for SwitchError<E> {
    fn from(error: GitError) -> Self {
        Self::Rejected(error.into())
    }
}
impl BytePlan {
    pub fn new(
        name: &str,
        profile: graph::Profile,
        repository: String,
        parent: Option<ObjectId>,
        files: MemoryFiles,
    ) -> Result<Self> {
        Self::shared(name, profile, repository, parent, Arc::new(files))
    }
    pub fn shared(
        name: &str,
        profile: graph::Profile,
        repository: String,
        parent: Option<ObjectId>,
        files: Arc<MemoryFiles>,
    ) -> Result<Self> {
        basename(name)?;
        graph::hex(repository.as_bytes(), 32).map_err(|_| InvalidInput)?;
        if files.manifest.len() > json_vault_storage::MANIFEST
            || files.blobs.len() > json_vault_storage::SLOTS
        {
            return Err(LimitExceeded);
        }
        files
            .blobs
            .iter()
            .try_fold(json_vault_storage::DATA, |n, b| {
                n.checked_sub(b.len()).ok_or(LimitExceeded)
            })?;
        let mut objects = Vec::new();
        let mut tree = Vec::new();
        for i in 0..=files.blobs.len() {
            let slot = if i == files.blobs.len() {
                "manifest".into()
            } else {
                format!("{i:03}")
            };
            let object = Object::new(Kind::Blob, Data::Blob(files.clone(), i))?;
            tree.extend_from_slice(format!("100644 {slot}\0").as_bytes());
            tree.extend_from_slice(object.id.as_bytes());
            objects.push(object);
        }
        let tree = Object::new(Kind::Tree, Data::Encoded(tree))?;
        let meta = graph::Commit {
            tree: tree.id,
            profile,
            parent,
            repository,
            attempt: random()?,
        };
        let commit = Object::new(Kind::Commit, Data::Encoded(meta.encode()))?;
        let evidence = Evidence {
            name: name.to_owned(),
            repository: meta.repository,
            parent,
            attempt: meta.attempt,
            commit: commit.id,
        };
        objects.extend([tree, commit]);
        Ok(Self {
            objects,
            evidence,
            profile,
        })
    }
    #[cfg(feature = "test-hooks")]
    pub fn matches_files(&self, files: &MemoryFiles) -> bool {
        self.objects.len() == files.blobs.len() + 3
            && self
                .objects
                .iter()
                .zip(files.blobs.iter().chain([&files.manifest]))
                .all(|(object, input)| {
                    object.kind == Kind::Blob && std::ptr::eq(&*object.data, input.as_slice())
                })
    }
    #[cfg(feature = "test-hooks")]
    pub fn alter_bound_blob(&mut self, manifest: bool) {
        let index = if manifest { self.objects.len() - 3 } else { 0 };
        let object = &mut self.objects[index];
        assert_eq!(object.kind, Kind::Blob);
        let mut bytes = object.data.to_vec();
        bytes[0] ^= 1;
        object.data = Data::Encoded(bytes);
    }
    #[cfg(feature = "test-hooks")]
    pub fn bound_blobs(&self) -> impl Iterator<Item = &[u8]> {
        self.objects
            .iter()
            .filter(|o| o.kind == Kind::Blob)
            .map(|o| &*o.data)
    }
    pub fn evidence(&self) -> &Evidence {
        &self.evidence
    }
    pub fn publish<E: From<GitError>>(
        self,
        git: &Parent,
        verify: impl FnOnce(&graph::Graph) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), SwitchError<E>> {
        self.publish_selected(git, |_, g| verify(&g))
    }
    pub fn publish_selected<E: From<GitError>>(
        self,
        git: &Parent,
        verify: impl FnOnce(ObjectId, graph::Graph) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), SwitchError<E>> {
        self.install(&git.lock()?, Some(verify), |_| Ok(()))
    }
    /// The caller has authenticated current under this guard before staging.
    pub fn publish_guarded<E: From<GitError>>(
        self,
        guard: &Guard,
        verify: impl FnOnce(Option<(ObjectId, graph::Graph)>) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), SwitchError<E>> {
        self.install(
            guard,
            None::<fn(ObjectId, graph::Graph) -> std::result::Result<(), E>>,
            verify,
        )
    }
    fn install<E: From<GitError>>(
        self,
        guard: &Guard,
        before: Option<impl FnOnce(ObjectId, graph::Graph) -> std::result::Result<(), E>>,
        after: impl FnOnce(Option<(ObjectId, graph::Graph)>) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), SwitchError<E>> {
        #[cfg(all(target_os = "linux", any(test, feature = "test-hooks")))]
        hooks::publishing();
        use SwitchError::{Rejected, Unknown};
        let parent = &guard.0;
        let reload = before.is_none();
        let target = self.evidence;
        let name = &target.name;
        let reference = format!("{}\n", target.commit);
        let stage = format!(".vault-stage-{}", target.attempt);
        let root = if let Some(base) = target.parent {
            let root = parent.dir(name)?;
            let (objects, id) = root.layout()?;
            let graph = graph::load(objects, id)?;
            let matches =
                graph.meta.profile == self.profile && graph.meta.repository == target.repository;
            if let Some(verify) = before {
                verify(id, graph).map_err(Rejected)?;
            }
            if !matches || id != base {
                return Err(Conflict.into());
            }
            root
        } else {
            if !parent.absent(name)? {
                return Err(Exists.into());
            }
            let root = parent.mkdir(&stage)?;
            initialize(&root, reference.as_bytes())?;
            root
        };
        let tmp = root.dir("jv-tmp")?;
        let mut store = loose::Store::new(root.dir("objects")?);
        for obj in &self.objects {
            obj.install(&store.objects, &tmp)?;
            #[cfg(all(target_os = "linux", any(test, feature = "test-hooks")))]
            if std::ptr::eq(obj, &self.objects[0]) {
                hooks::checkpoint(hooks::Step::First)?;
            }
        }
        let mut ids = Vec::new();
        for obj in &self.objects {
            require(store.load(obj.id, obj.kind, obj.data.len())? == *obj.data)?;
            ids.push(obj.id);
        }
        root.flush(&ids)?;
        if let Some(base) = target.parent {
            let heads = root.dir("refs")?.dir("heads")?;
            let temp = random()?;
            let handle = tmp.put(&temp, reference.as_bytes())?;
            files::same(&handle, &tmp.file(&temp)?)?;
            parent.check()?;
            files::same(&root.0, &parent.dir(name)?.0)?;
            let (objects, id) = root.layout()?;
            require(id == base)?;
            if reload {
                after(Some((id, graph::load(objects, id)?))).map_err(Rejected)?;
            }
            #[cfg(all(target_os = "linux", any(test, feature = "test-hooks")))]
            hooks::switching(false);
            #[cfg(all(target_os = "linux", any(test, feature = "test-hooks")))]
            hooks::checkpoint(hooks::Step::Before)?;
            tmp.replace(&temp, &heads, "vault").map_err(|_| Unknown)?;
            #[cfg(all(target_os = "linux", any(test, feature = "test-hooks")))]
            hooks::switching(true);
            #[cfg(all(target_os = "linux", any(test, feature = "test-hooks")))]
            hooks::checkpoint(hooks::Step::After).map_err(|_| Unknown)?;
            root.flush_ref().map_err(|_| Unknown)?;
        } else {
            recheck(parent, &stage, &root, target.commit)?;
            if !parent.absent(name)? {
                return Err(Exists.into());
            }
            after(None).map_err(Rejected)?;
            #[cfg(all(target_os = "linux", any(test, feature = "test-hooks")))]
            hooks::switching(false);
            #[cfg(all(target_os = "linux", any(test, feature = "test-hooks")))]
            hooks::checkpoint(hooks::Step::Before)?;
            parent.install(&stage, parent, name).map_err(|_| Unknown)?;
            #[cfg(all(target_os = "linux", any(test, feature = "test-hooks")))]
            hooks::switching(true);
            #[cfg(all(target_os = "linux", any(test, feature = "test-hooks")))]
            hooks::checkpoint(hooks::Step::After).map_err(|_| Unknown)?;
        }
        files::sync(&parent.0).map_err(|_| Unknown)?;
        recheck(parent, name, &root, target.commit).map_err(|_| Unknown)?;
        Ok(())
    }
}
