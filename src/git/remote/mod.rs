//! Smart HTTP, protocol v1. Only the saved history of main crosses the wire.
use super::*;

use gix::protocol::transport::{
    Protocol, Service,
    client::{
        MessageKind, TransportWithoutIO, WriteMode,
        blocking_io::{Transport, http},
    },
};
use reqwest::header::{AUTHORIZATION, HeaderValue};
use std::{
    cell::Cell,
    io::{BufRead, Write},
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};

mod count;
mod fetch;
pub(crate) use fetch::Fetched;
mod history;
use count::{Budget, Counted};

#[path = "../address.rs"]
mod address;
pub use address::Remote;
impl Remote {
    fn connect(&self, service: Service) -> Result<Connection> {
        let url =
            gix::url::parse(self.url.as_str()).map_err(|_| Io(io::ErrorKind::InvalidInput))?;
        let download = service == Service::UploadPack;
        let budget = Budget::default();
        let http = Counted {
            client: Default::default(),
            budget: budget.clone(),
            download,
        };
        let mut wire = http::Transport::new_http(http, url, Protocol::V1, false);
        let https = self.url.scheme() == "https";
        let origin = self.url.origin();
        let loopback = matches!(self.url.host_str(), Some("127.0.0.1" | "[::1]"));
        let mut auth = HeaderValue::from_bytes(self.authorization.as_bytes())
            .map_err(|_| Io(io::ErrorKind::InvalidInput))?;
        auth.set_sensitive(true);
        #[cfg(test)]
        let mut watch = tests::WATCH.take();
        let backend = http::reqwest::Options {
            configure_client: Some(Box::new(move |builder| {
                #[cfg(test)]
                if let Some(tx) = watch.take() {
                    tx.send(()).unwrap();
                    tests::WORKER.set(Some(tx));
                }
                #[cfg(test)]
                let idle = Duration::from_millis(500);
                #[cfg(not(test))]
                let idle = Duration::from_secs(30);
                let builder = if loopback {
                    builder.no_proxy()
                } else {
                    builder
                };
                let builder = builder
                    .https_only(https)
                    .connect_timeout(Duration::from_secs(30))
                    // Blocking reqwest applies this per read. A request override would cap the whole download.
                    .timeout(idle)
                    .tcp_keepalive(Duration::from_secs(30));
                #[cfg(target_os = "linux")]
                let builder = builder.tcp_user_timeout(Duration::from_secs(60));
                Ok(builder)
            })),
            configure_request: Some(Box::new(move |request| {
                if request.url().origin() != origin {
                    return Err(gix::Error::from_error(io::Error::from(
                        io::ErrorKind::InvalidInput,
                    )));
                }
                if !download && request.method() == reqwest::Method::POST {
                    *request.timeout_mut() = Some(Duration::from_secs(3600));
                }
                request.headers_mut().insert(AUTHORIZATION, auth.clone());
                Ok(())
            })),
        };
        wire.configure(&http::Options {
            follow_redirects: http::options::FollowRedirects::None,
            backend: Some(Arc::new(Mutex::new(backend))),
            ..Default::default()
        })
        .map_err(|_| budget.error())?;
        let hello = gix::protocol::handshake(
            &mut wire,
            service,
            |_| Ok(None),
            vec![],
            &mut gix::progress::Discard,
        )
        .map_err(|_| budget.error())?;
        let hash = match hello
            .capabilities
            .capability("object-format")
            .and_then(|c| c.value().map(|v| v.to_string()))
            .as_deref()
        {
            Some("sha256") => gix::hash::Kind::Sha256,
            Some("sha1") | None => gix::hash::Kind::Sha1,
            _ => return Err(Unsupported),
        };
        let mut head = None;
        for r in hello.refs.iter().flatten() {
            let (name, id, _) = r.unpack();
            if name == MAIN {
                if head.is_some() {
                    return Err(Damaged);
                }
                head = Some(id.ok_or(Damaged)?.to_owned());
            }
        }
        if head.is_some_and(|id| id.kind() != hash) {
            return Err(Damaged);
        }
        Ok(Connection {
            wire,
            head,
            hash,
            budget,
        })
    }
}
struct Connection {
    wire: http::Transport<Counted>,
    head: Option<ObjectId>,
    hash: gix::hash::Kind,
    budget: Budget,
}

impl Remote {
    pub(crate) fn push(&self, repo: &Repository, head: CommitId, max: usize) -> Result<()> {
        let mut connection = self.connect(Service::ReceivePack)?;
        if connection.hash != head.0.kind() {
            return Err(Unsupported);
        }
        if connection.head == Some(head.0) {
            return Ok(());
        }
        // Absence rules out ancestry. Presence alone never proves it.
        if let Some(id) = connection.head
            && repo.try_find_header(id).map_err(read_error)?.is_none()
        {
            return Err(Conflict);
        }
        let history = history::History::walk(repo, head.0, connection.head, max)?;
        let old = connection.head;
        if connection.send(repo, head.0, &history, max)? {
            return Ok(());
        }
        // An ng report can mean either a race or a host policy. Never parse host prose.
        drop(connection);
        match self.connect(Service::ReceivePack)?.head {
            Some(id) if id == head.0 => Ok(()),
            id if id == old || id.is_none_or(|id| history.contains_commit(id)) => {
                Err(Io(io::ErrorKind::Other))
            }
            _ => Err(Conflict),
        }
    }

    pub(crate) fn download(&self, path: &Path, max: usize) -> Result<()> {
        let connection = self.connect(Service::UploadPack)?;
        let id = connection.head.ok_or(NotFound)?;
        receive_pack(connection, id, path, max, &[])?;
        let repo = options(max).open(path).map_err(io_error)?;
        history::History::walk(&repo, id, None, max)?;
        repo.reference(MAIN, id, PreviousValue::MustNotExist, "Download")
            .map_err(io_error)?;
        Ok(())
    }
}

fn receive_pack(
    mut connection: Connection,
    id: ObjectId,
    path: &Path,
    max: usize,
    have: &[ObjectId],
) -> Result<std::path::PathBuf> {
    let format = match id.kind() {
        gix::hash::Kind::Sha1 => ObjectFormat::Sha1,
        gix::hash::Kind::Sha256 => ObjectFormat::Sha256,
        _ => return Err(Unsupported),
    };
    let repo = init(path, format, max)?;
    let objects = repo.git_dir().join("objects/pack");
    fs::create_dir_all(&objects)?;
    let incoming = objects.join("incoming");
    let mut file = File::create_new(&incoming)?;
    connection.receive(id, &mut file, have)?;
    drop(connection);
    drop(file);
    let idx = incoming.with_extension("idx");
    let digest = pack::index(&incoming, &idx, id.kind(), max)?;
    let pack = incoming.with_file_name(format!("pack-{digest}"));
    fs::rename(&incoming, pack.with_extension("pack"))?;
    fs::rename(idx, pack.with_extension("idx"))?;
    drop(repo);
    Ok(pack)
}

impl Connection {
    fn send(
        &mut self,
        repo: &Repository,
        head: ObjectId,
        history: &history::History,
        max: usize,
    ) -> Result<bool> {
        let old = self.head.unwrap_or_else(|| self.hash.null());
        let mut req = self
            .wire
            .request(WriteMode::Binary, MessageKind::Flush, false)
            .map_err(|_| self.budget.error())?;
        req.write_all(wire::update(old, head).as_bytes())?;
        req.write_message(MessageKind::Flush)?;
        let (mut output, mut reply) = req.into_parts();
        history.write(repo, &mut output, max)?;
        drop(output);
        let mut unpack = String::new();
        let mut status = String::new();
        for line in [&mut unpack, &mut status] {
            reply.read_line(line).map_err(|_| self.budget.error())?;
        }
        if reply
            .read_line(&mut String::new())
            .map_err(|_| self.budget.error())?
            != 0
            || !matches!(reply.stopped_at(), Some(MessageKind::Flush))
        {
            return Err(self.budget.error());
        }
        wire::report(&unpack, &status).ok_or_else(|| self.budget.error())
    }

    fn receive(&mut self, head: ObjectId, file: &mut File, have: &[ObjectId]) -> Result<()> {
        let mut req = self
            .wire
            .request(
                WriteMode::OneLfTerminatedLinePerWriteCall,
                MessageKind::Text(b"done"),
                false,
            )
            .map_err(|_| self.budget.error())?;
        req.write_all(wire::want(head).as_bytes())?;
        req.write_message(MessageKind::Flush)?;
        for id in have {
            req.write_all(format!("have {id}").as_bytes())?;
        }
        let mut reply = req.into_read()?;
        let mut ack = false;
        for _ in 0..=have.len() {
            let line = reply
                .peek_data_line()
                .and_then(|r| r.ok()?.ok())
                .ok_or_else(|| self.budget.error())?;
            if !line.starts_with(b"ACK ") && line != b"NAK\n" {
                break;
            }
            let mut status = String::new();
            reply
                .readline_str(&mut status)
                .map_err(|_| self.budget.error())?;
            if status.trim_end() == "NAK" {
                ack = true;
                break;
            }
            let id = ObjectId::from_hex(status[4..].trim_end().as_bytes())
                .map_err(|_| self.budget.error())?;
            if !have.contains(&id) {
                return Err(self.budget.error());
            }
            ack = true;
        }
        if !ack {
            return Err(self.budget.error());
        }
        reply.set_progress_handler(Some(Box::new(|_, _| std::ops::ControlFlow::Continue(()))));
        #[cfg(test)]
        if crate::vault::faults::receiving() {
            io::copy(&mut io::Read::take(&mut reply, 4), file)?;
            crate::vault::faults::hit("receive")?;
        }
        io::copy(&mut reply, file).map_err(|e| {
            if self.budget.error() == Limits {
                Limits
            } else {
                e.into()
            }
        })?;
        if !matches!(reply.stopped_at(), Some(MessageKind::Flush)) {
            return Err(self.budget.error());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
