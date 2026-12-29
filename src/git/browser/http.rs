//! Smart HTTP v1. A shallow clone needs only the tip and its trees.
use super::*;
use remote::Remote;
use wasm_bindgen::prelude::*;

const READ: &str = "git-upload-pack";
const WRITE: &str = "git-receive-pack";
use wire::REPLY;
const NETWORK: VaultError = Io(io::ErrorKind::Other);

#[wasm_bindgen(module = "/src/git/fetch.js")]
extern "C" {
    #[wasm_bindgen(catch)]
    async fn exchange(
        url: &str,
        key: &str,
        service: &str,
        body: &[u8],
        limit: usize,
    ) -> std::result::Result<js_sys::Uint8Array, JsValue>;
}
struct Packets<'a>(&'a [u8]);
impl<'a> Packets<'a> {
    fn next(&mut self) -> Result<Option<&'a [u8]>> {
        let (prefix, data) = self.0.split_at_checked(4).ok_or(NETWORK)?;
        if !prefix.iter().all(u8::is_ascii_hexdigit) {
            return Err(NETWORK);
        }
        let len = usize::from_str_radix(std::str::from_utf8(prefix).map_err(|_| NETWORK)?, 16)
            .map_err(|_| NETWORK)?;
        self.0 = data;
        if len == 0 {
            return Ok(None);
        }
        if !(5..=65520).contains(&len) {
            return Err(NETWORK);
        }
        let (line, rest) = data.split_at_checked(len - 4).ok_or(NETWORK)?;
        self.0 = rest;
        Ok(Some(line))
    }
    fn end(&mut self) -> Result<()> {
        if self.next()?.is_none() && self.0.is_empty() {
            Ok(())
        } else {
            Err(NETWORK)
        }
    }
}
fn pkt(line: &str) -> Vec<u8> {
    format!("{:04x}{line}", line.len() + 4).into_bytes()
}

impl Remote {
    async fn request(&self, service: &str, body: &[u8], limit: usize) -> Result<Vec<u8>> {
        let base = self.url.as_str().trim_end_matches('/');
        let url = if body.is_empty() {
            format!("{base}/info/refs?service={service}")
        } else {
            format!("{base}/{service}")
        };
        let reply = exchange(&url, &self.authorization, service, body, limit)
            .await
            .map_err(|e| {
                // An oversized status reply can follow a successful switch.
                if e.as_f64() == Some(413.)
                    || (e.as_string().as_deref() == Some("limit")
                        && (service != WRITE || body.is_empty()))
                {
                    Limits
                } else if matches!(e.as_f64(), Some(401.0 | 403.0 | 404.0)) {
                    Denied
                } else {
                    NETWORK
                }
            })?;
        Ok(reply.to_vec())
    }
    pub(crate) async fn refs(&self, write: bool) -> Result<(Hash, Option<CommitId>)> {
        let service = if write { WRITE } else { READ };
        let bytes = self.request(service, &[], REPLY).await?;
        let mut packets = Packets(&bytes);
        if packets.next()? != Some(format!("# service={service}\n").as_bytes())
            || packets.next()?.is_some()
        {
            return Err(NETWORK);
        }
        let mut hash = Hash::Sha1;
        let mut head = None;
        let mut first = true;
        while let Some(line) = packets.next()? {
            if first && line == b"version 1\n" {
                continue;
            }
            let line = line.strip_suffix(b"\n").unwrap_or(line);
            let mut fields = line.splitn(2, |&b| b == 0);
            let reference = fields.next().ok_or(NETWORK)?;
            if first {
                first = false;
                for cap in fields.next().ok_or(NETWORK)?.split(|&b| b == b' ') {
                    if let Some(fmt) = cap.strip_prefix(b"object-format=") {
                        hash = match fmt {
                            b"sha1" => Hash::Sha1,
                            b"sha256" => Hash::Sha256,
                            _ => return Err(Unsupported),
                        };
                    }
                }
            }
            let (hex, name) = reference
                .split_at_checked(hash.len_in_bytes() * 2)
                .ok_or(NETWORK)?;
            let id = ObjectId::from_hex(hex).map_err(|_| NETWORK)?;
            if name.strip_prefix(b" ") == Some(MAIN.as_bytes())
                && (head.replace(CommitId(id)).is_some() || id.is_null())
            {
                return Err(NETWORK);
            }
        }
        if !packets.0.is_empty() {
            return Err(NETWORK);
        }
        Ok((hash, head))
    }

    pub(crate) async fn download(
        &self,
        head: CommitId,
        have: Option<CommitId>,
    ) -> Result<Repository> {
        let hash = head.0.kind();
        let mut want = pkt(&format!("{}\n", wire::want(head.0)));
        if let Some(id) = have {
            want.extend(pkt(&format!("shallow {id}\n")));
            want.extend(b"0000");
            want.extend(pkt(&format!("have {id}\n")));
        } else {
            want.extend(pkt("deepen 1\n"));
            want.extend(b"0000");
        }
        want.extend(pkt("done\n"));
        // Allow framing overhead, but enforce PACK on channel one separately.
        let mut bytes = self.request(READ, &want, PACK + REPLY).await?;
        let mut packets = Packets(&bytes);
        if have.is_none() {
            while let Some(line) = packets.next()? {
                if line.strip_suffix(b"\n").unwrap_or(line) != format!("shallow {head}").as_bytes()
                {
                    return Err(NETWORK);
                }
            }
        }
        let ack = packets.next()?.ok_or(NETWORK)?;
        if ack != b"NAK\n" && !have.is_some_and(|id| ack == format!("ACK {id}\n").as_bytes()) {
            return Err(NETWORK);
        }
        let mut pos = bytes.len() - packets.0.len();
        let mut used = 0;
        loop {
            let mut packets = Packets(&bytes[pos..]);
            let Some(line) = packets.next()? else {
                if !packets.0.is_empty() {
                    return Err(NETWORK);
                }
                break;
            };
            pos = bytes.len() - packets.0.len();
            match line {
                [1, data @ ..] => {
                    let n = data.len();
                    if n > PACK - used {
                        return Err(Limits);
                    }
                    bytes.copy_within(pos - n..pos, used);
                    used += n;
                }
                [2, ..] => (),
                _ => return Err(NETWORK),
            }
        }
        bytes.truncate(used);
        Repository::parse(bytes, hash)
    }
    pub(crate) async fn send(&self, upload: &Upload) -> Result<bool> {
        let reply = self.request(WRITE, &upload.bytes, REPLY).await?;
        let mut packets = Packets(&reply);
        let unpack = packets.next()?.ok_or(NETWORK)?;
        let status = packets.next()?.ok_or(NETWORK)?;
        packets.end()?;
        wire::report(
            std::str::from_utf8(unpack).map_err(|_| NETWORK)?,
            std::str::from_utf8(status).map_err(|_| NETWORK)?,
        )
        .ok_or(NETWORK)
    }
}

pub(super) fn command(parent: Option<CommitId>, head: CommitId) -> Vec<u8> {
    let old = parent.map_or(head.0.kind().null(), |id| id.0);
    let mut request = pkt(&wire::update(old, head.0));
    request.extend(b"0000");
    request
}
