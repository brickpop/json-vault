//! Limit what Git can read before it parses a list of refs or a report.
use super::*;
use http::{GetResponse, Http, PostBodyDataKind, PostResponse, reqwest::Remote as Client};
use std::io::{BufRead, Read};

const REPLY: u64 = wire::REPLY as u64;
const DOWNLOAD: u64 = 4 << 30;
#[derive(Clone, Default)]
pub(super) struct Budget {
    used: Rc<Cell<u64>>,
    failure: Rc<Cell<Option<VaultError>>>,
}
impl Budget {
    pub fn error(&self) -> VaultError {
        self.failure.get().unwrap_or(Io(io::ErrorKind::Other))
    }
    fn limit<R>(&self, inner: R, pack: bool) -> Reader<R> {
        Reader {
            inner,
            budget: self.clone(),
            remaining: if pack { DOWNLOAD } else { REPLY },
        }
    }
}

pub(super) struct Reader<R> {
    inner: R,
    budget: Budget,
    remaining: u64,
}
impl<R: BufRead> BufRead for Reader<R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        let buf = self.inner.fill_buf().inspect_err(|e| {
            // gix reports 401 directly and retains the reqwest cause for other statuses.
            if e.kind() == io::ErrorKind::PermissionDenied
                || e.get_ref()
                    .and_then(|e| e.downcast_ref::<gix::Error>())
                    .and_then(|e| e.downcast_any_ref::<reqwest::Error>())
                    .and_then(|e| e.status())
                    .is_some_and(|s| matches!(s.as_u16(), 403 | 404))
            {
                self.budget.failure.set(Some(Denied));
            }
        })?;
        let n = self
            .remaining
            .min(DOWNLOAD - self.budget.used.get())
            .min(buf.len() as u64) as usize;
        if n == 0 && !buf.is_empty() {
            self.budget.failure.set(Some(Limits));
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        Ok(&buf[..n])
    }
    fn consume(&mut self, n: usize) {
        self.remaining -= n as u64;
        self.budget.used.set(self.budget.used.get() + n as u64);
        self.inner.consume(n)
    }
}
impl<R: BufRead> Read for Reader<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let n = self.fill_buf()?.read(out)?;
        self.consume(n);
        Ok(n)
    }
}

pub(super) struct Counted {
    pub client: Client,
    pub budget: Budget,
    pub download: bool,
}
impl Http for Counted {
    type Headers = Reader<<Client as Http>::Headers>;
    type ResponseBody = Reader<<Client as Http>::ResponseBody>;
    type PostBody = <Client as Http>::PostBody;
    fn get(
        &mut self,
        url: &str,
        base: &str,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> gix::Result<GetResponse<Self::Headers, Self::ResponseBody>> {
        let r = self.client.get(url, base, headers)?;
        Ok(GetResponse {
            headers: self.budget.limit(r.headers, false),
            body: self.budget.limit(r.body, false),
        })
    }
    fn post(
        &mut self,
        url: &str,
        base: &str,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
        kind: PostBodyDataKind,
    ) -> gix::Result<PostResponse<Self::Headers, Self::ResponseBody, Self::PostBody>> {
        let r = self.client.post(url, base, headers, kind)?;
        Ok(PostResponse {
            headers: self.budget.limit(r.headers, false),
            body: self.budget.limit(r.body, self.download),
            post_body: r.post_body,
        })
    }
    fn configure(&mut self, c: &dyn std::any::Any) -> gix::Result<()> {
        self.client.configure(c)
    }
}

#[test]
fn exact_body_and_aggregate_limits() {
    for pack in [false, true] {
        let budget = Budget::default();
        let size = if pack { 4096 } else { REPLY as usize };
        if pack {
            budget.used.set(DOWNLOAD - size as u64);
        }
        let data = vec![0; size + 1];
        let mut reader = budget.limit(data.as_slice(), pack);
        reader.read_exact(&mut vec![0; size]).unwrap();
        assert!(reader.fill_buf().is_err());
        assert_eq!(budget.error(), Limits);
    }
}
