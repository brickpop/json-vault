use super::*;
use crate::{
    bytes::{DATA, MANIFEST, SLOTS},
    validation::MIB,
};
use loose::Store;

pub(super) fn hex(bytes: &[u8], len: usize) -> Result<&str> {
    require(bytes.len() == len && bytes.iter().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f')))?;
    std::str::from_utf8(bytes).map_err(|_| Damaged)
}
pub(super) fn id(bytes: &[u8]) -> Result<ObjectId> {
    hex(bytes, 64)?;
    ObjectId::from_hex(bytes).map_err(|_| Damaged)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Profile {
    Plain,
    Encrypted,
}
impl Profile {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Plain => "jv-plain-1",
            Self::Encrypted => "jv-encrypted-2",
        }
    }
}

const IDENTITY: &str = "Vault <vault@invalid> 0 +0000";
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Commit {
    pub(super) profile: Profile,
    pub(super) tree: ObjectId,
    pub(super) parent: Option<ObjectId>,
    pub(super) repository: String,
    pub(super) attempt: String,
}
impl Commit {
    pub(super) fn encode(&self) -> Vec<u8> {
        let parent = self
            .parent
            .map(|id| format!("parent {id}\n"))
            .unwrap_or_default();
        format!(
            "tree {}\n{parent}author {IDENTITY}\ncommitter {IDENTITY}\n\n{} {} {}\n",
            self.tree,
            self.profile.label(),
            self.repository,
            self.attempt
        )
        .into_bytes()
    }
}
fn parse_commit(bytes: &[u8]) -> Result<Commit> {
    let c = gix_object::CommitRef::from_bytes(bytes, SHA256).map_err(|_| Damaged)?;
    require(c.parents.len() <= 1)?;
    let tree = id(c.tree)?;
    let parent = c.parents.first().map(|raw| id(raw)).transpose()?;
    let mut fields = c
        .message
        .strip_suffix(b"\n")
        .ok_or(Damaged)?
        .splitn(2, |&b| b == b' ');
    let label = fields.next().ok_or(Damaged)?;
    let profile = [Profile::Plain, Profile::Encrypted]
        .into_iter()
        .find(|p| p.label().as_bytes() == label)
        .ok_or(Damaged)?;
    let msg = fields.next().ok_or(Damaged)?;
    let (repo, attempt) = msg.split_at_checked(32).ok_or(Damaged)?;
    let repo = hex(repo, 32)?;
    let attempt = hex(attempt.strip_prefix(b" ").ok_or(Damaged)?, 32)?;
    let commit = Commit {
        profile,
        tree,
        parent,
        repository: repo.to_owned(),
        attempt: attempt.to_owned(),
    };
    require(bytes == commit.encode())?;
    Ok(commit)
}

pub(super) struct Graph {
    pub(super) meta: Commit,
    pub(super) files: MemoryFiles,
    pub(super) members: Vec<ObjectId>,
}
fn entry(data: &mut &[u8], name: &str) -> Result<ObjectId> {
    let body = data
        .strip_prefix(format!("100644 {name}\0").as_bytes())
        .ok_or(Damaged)?;
    let (raw, rest) = body.split_at_checked(32).ok_or(Damaged)?;
    *data = rest;
    Ok(ObjectId::Sha256(raw.try_into().map_err(|_| Damaged)?))
}

pub(super) fn load(objects: Dir, commit: ObjectId) -> Result<Graph> {
    let mut store = Store {
        objects,
        remaining: 80 * MIB as u64,
    };
    let meta = parse_commit(&store.load(commit, Kind::Commit, 4096)?)?;
    let tree = store.load(meta.tree, Kind::Tree, 32 * 1024)?;
    let mut data = tree.as_slice();
    let mut ids = vec![];
    while !data.starts_with(b"100644 manifest\0") {
        if ids.len() == SLOTS {
            return Err(LimitExceeded);
        }
        ids.push(entry(&mut data, &format!("{:03}", ids.len()))?);
    }
    let manifest = entry(&mut data, "manifest")?;
    require(data.is_empty())?;
    let mut members = vec![commit, meta.tree, manifest];
    members.extend_from_slice(&ids);
    let manifest = store.load(manifest, Kind::Blob, MANIFEST)?;
    let mut remaining = DATA;
    let mut blobs = Vec::with_capacity(ids.len());
    for id in ids {
        let bytes = store.load(id, Kind::Blob, remaining)?;
        remaining -= bytes.len();
        blobs.push(bytes);
    }
    Ok(Graph {
        meta,
        files: MemoryFiles { manifest, blobs },
        members,
    })
}

#[test]
fn commit_requires_one_profile_and_at_most_one_parent() {
    let tree = "a".repeat(64);
    let parent = format!("parent {}\n", "b".repeat(64));
    let genesis = format!(
        "tree {tree}\nauthor {IDENTITY}\ncommitter {IDENTITY}\n\njv-plain-1 {} {}\n",
        "0".repeat(32),
        "1".repeat(32)
    );
    parse_commit(genesis.as_bytes()).unwrap();
    let child = genesis.replace("author", &format!("{parent}author"));
    parse_commit(child.as_bytes()).unwrap();
    for invalid in [
        genesis.replace("jv-plain-1", "jv-plain-2"),
        genesis.replace(&tree, &tree.to_uppercase()),
        genesis.replace(" 0 +0000", " 1 +0000"),
        child.replace("author", &format!("{parent}author")),
        child.replace(&parent, "parent 123\n"),
        child.replace("1111", "ZZZZ"),
        format!("{child}\n"),
    ] {
        assert_eq!(parse_commit(invalid.as_bytes()), Err(Damaged));
    }
}

#[test]
fn distinct_profiles_round_trip_without_changing_plain_bytes() {
    for (profile, label) in [
        (Profile::Plain, "jv-plain-1"),
        (Profile::Encrypted, "jv-encrypted-2"),
    ] {
        let bytes = format!(
            "tree {}\nauthor {IDENTITY}\ncommitter {IDENTITY}\n\n{} {} {}\n",
            "a".repeat(64),
            label,
            "0".repeat(32),
            "1".repeat(32)
        );
        let meta = parse_commit(bytes.as_bytes()).unwrap();
        assert_eq!(meta.profile, profile);
        assert_eq!(meta.encode(), bytes.as_bytes());
    }
}
