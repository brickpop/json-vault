use super::*;

/// Trusted evidence retained outside the repository before dispatch.
#[derive(Clone, PartialEq, Eq)]
pub struct Receipt {
    pub(super) target: Head,
    pub(super) parent: Option<ObjectId>,
    pub(super) attempt: String,
}

impl fmt::Debug for Receipt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Receipt(..)")
    }
}

impl Receipt {
    pub fn target(&self) -> Head {
        self.target.clone()
    }

    // A checked basename cannot contain NUL. Absence of a parent means create.
    pub fn to_bytes(&self) -> Vec<u8> {
        self.encode(graph::Profile::Plain)
    }
    pub(super) fn encode(&self, profile: graph::Profile) -> Vec<u8> {
        let h = &self.target;
        let base = self.parent.map(|id| id.to_string()).unwrap_or_default();
        format!(
            "jv-receipt-1\0{}\0{}\0{}\0{}\0{base}\0{}\0{}",
            profile.label(),
            h.name,
            h.repository,
            h.binding,
            h.commit,
            self.attempt
        )
        .into_bytes()
    }

    pub fn from_bytes(raw: &[u8]) -> Result<Self> {
        Self::decode(raw, graph::Profile::Plain)
    }
    pub(super) fn decode(raw: &[u8], profile: graph::Profile) -> Result<Self> {
        if raw.len() > 1024 {
            return Err(InvalidInput);
        }
        let mut fields = raw.split(|&b| b == 0);
        let mut next = || fields.next().ok_or(InvalidInput);
        if next()? != b"jv-receipt-1" || next()? != profile.label().as_bytes() {
            return Err(InvalidInput);
        }
        let name = std::str::from_utf8(next()?).map_err(|_| InvalidInput)?;
        engine::basename(name)?;
        let mut hex = |n| {
            graph::hex(next()?, n)
                .map(str::to_owned)
                .map_err(|_| InvalidInput)
        };
        let repository = hex(32)?;
        let binding = hex(64)?;
        let parse = |v: &[u8]| graph::id(v).map_err(|_| InvalidInput);
        let base = next()?;
        let parent = if base.is_empty() {
            None
        } else {
            Some(parse(base)?)
        };
        let commit = parse(next()?)?;
        let attempt = graph::hex(next()?, 32)
            .map_err(|_| InvalidInput)?
            .to_owned();
        if fields.next().is_some() || parent == Some(commit) {
            return Err(InvalidInput);
        }
        Ok(Self {
            target: Head {
                name: name.into(),
                repository,
                binding,
                commit,
            },
            parent,
            attempt,
        })
    }
}
