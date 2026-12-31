//! A bounded bridge between blocking Git and one cancellable HTTP request.
//! Only End is EOF. Losing a producer must abort a partial pack.
use super::*;
use http::{GetResponse, Http, PostBodyDataKind, PostResponse};
use std::{
    io::{BufReader, Cursor, Read},
    thread,
};
use tokio::sync::{oneshot, watch};

const CHUNK: usize = 64 * 1024;
enum Part {
    Data(Vec<u8>),
    End,
}
fn aborted() -> io::Error {
    io::ErrorKind::ConnectionAborted.into()
}

pub(super) struct Input {
    rx: flume::Receiver<Part>,
    current: Option<Cursor<Vec<u8>>>,
}
impl Read for Input {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        while let Some(current) = &mut self.current {
            let n = current.read(out)?;
            if n > 0 {
                return Ok(n);
            }
            match self.rx.recv().map_err(|_| aborted())? {
                Part::Data(data) => *current = Cursor::new(data),
                Part::End => self.current = None,
            }
        }
        Ok(0)
    }
}
fn pipe() -> (flume::Sender<Part>, BufReader<Input>) {
    let (tx, rx) = flume::bounded(8);
    (
        tx,
        BufReader::new(Input {
            rx,
            current: Some(Cursor::default()),
        }),
    )
}
pub(super) struct Output(flume::Sender<Part>, bool);
impl Write for Output {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        self.1 = false;
        let n = data.len().min(CHUNK);
        self.0
            .send(Part::Data(data[..n].to_vec()))
            .map_err(|_| aborted())?;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.1 = true;
        Ok(())
    }
}
impl Drop for Output {
    fn drop(&mut self) {
        // Git flushes a complete negotiation. We flush a pack after its digest.
        if self.1 && !thread::panicking() {
            let _ = self.0.send(Part::End);
        }
    }
}

struct Job {
    stop: Option<oneshot::Sender<()>>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
pub(super) struct Client {
    url: reqwest::Url,
    auth: HeaderValue,
    wake: watch::Receiver<bool>,
    job: Option<Job>,
    failure: Arc<OnceLock<VaultError>>,
}
type Response = PostResponse<BufReader<Input>, BufReader<Input>, Output>;
impl Client {
    pub fn new(remote: &Remote, failure: Arc<OnceLock<VaultError>>) -> Result<Self> {
        let mut auth = HeaderValue::from_bytes(remote.authorization.as_bytes())
            .map_err(|_| Io(io::ErrorKind::InvalidInput))?;
        auth.set_sensitive(true);
        Ok(Self {
            url: remote.url.clone(),
            auth,
            wake: remote.wake.subscribe(),
            job: None,
            failure,
        })
    }

    fn request(
        &mut self,
        url: &str,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
        kind: Option<PostBodyDataKind>,
    ) -> io::Result<Response> {
        self.job.take();
        let url = reqwest::Url::parse(url).map_err(io::Error::other)?;
        if url.origin() != self.url.origin() || *self.wake.borrow() {
            return Err(aborted());
        }
        let mut builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .http1_title_case_headers()
            .https_only(self.url.scheme() == "https")
            .connect_timeout(Duration::from_secs(30))
            .tcp_keepalive(Duration::from_secs(30));
        if matches!(url.host_str(), Some("127.0.0.1" | "[::1]")) {
            builder = builder.no_proxy();
        }
        #[cfg(target_os = "linux")]
        {
            builder = builder.tcp_user_timeout(Duration::from_secs(60));
        }
        #[cfg(test)]
        let idle = Duration::from_millis(500);
        #[cfg(not(test))]
        let idle = Duration::from_secs(30);
        builder = if kind == Some(PostBodyDataKind::Unbounded) {
            builder.timeout(Duration::from_secs(3600))
        } else {
            builder.read_timeout(idle)
        };
        let client = builder.build().map_err(io::Error::other)?;
        let mut request = if kind.is_some() {
            client.post(url)
        } else {
            client.get(url)
        };
        for line in headers {
            if let Some((name, value)) = line.as_ref().split_once(':') {
                request = request.header(name, value.trim());
            }
        }
        let request = request.header(AUTHORIZATION, self.auth.clone());
        let (upload, rx) = flume::bounded(8);
        let (head, headers) = pipe();
        let (data, body) = pipe();
        let (stop, ending) = oneshot::channel();
        let mut wake = self.wake.clone();
        let failure = self.failure.clone();
        #[cfg(test)]
        let watch = tests::WATCH.take();
        let worker = thread::Builder::new()
            .name("lsondb-http".into())
            .spawn(move || {
                #[cfg(test)]
                if let Some(tx) = watch {
                    tx.send(()).unwrap();
                    tests::WORKER.set(Some(tx));
                }
                let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return;
                };
                runtime.block_on(async move {
                    tokio::select! {
                        biased;
                        _ = wake.wait_for(|stop|*stop)=>(),
                        _ = ending=>(),
                        _ = exchange(request,kind,rx,head,data,&failure)=>(),
                    }
                });
                runtime.shutdown_background();
            })?;
        self.job = Some(Job {
            stop: Some(stop),
            worker: Some(worker),
        });
        Ok(PostResponse {
            headers,
            body,
            post_body: Output(upload, false),
        })
    }
}
impl Http for Client {
    type Headers = BufReader<Input>;
    type ResponseBody = BufReader<Input>;
    type PostBody = Output;
    fn get(
        &mut self,
        url: &str,
        _: &str,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> gix::Result<GetResponse<Self::Headers, Self::ResponseBody>> {
        Ok(self
            .request(url, headers, None)
            .map_err(gix::Error::from_error)?
            .into())
    }
    fn post(
        &mut self,
        url: &str,
        _: &str,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
        kind: PostBodyDataKind,
    ) -> gix::Result<Response> {
        self.request(url, headers, Some(kind))
            .map_err(gix::Error::from_error)
    }
    fn configure(&mut self, _: &dyn std::any::Any) -> gix::Result<()> {
        Ok(())
    }
}

async fn part(rx: flume::Receiver<Part>) -> io::Result<Option<(Vec<u8>, flume::Receiver<Part>)>> {
    match rx.recv_async().await {
        Ok(Part::Data(bytes)) => Ok(Some((bytes, rx))),
        Ok(Part::End) => Ok(None),
        _ => Err(aborted()),
    }
}
async fn send(tx: &flume::Sender<Part>, bytes: &[u8]) -> io::Result<()> {
    for chunk in bytes.chunks(CHUNK) {
        tx.send_async(Part::Data(chunk.to_vec()))
            .await
            .map_err(|_| aborted())?;
    }
    Ok(())
}
async fn exchange(
    request: reqwest::RequestBuilder,
    kind: Option<PostBodyDataKind>,
    mut rx: flume::Receiver<Part>,
    head: flume::Sender<Part>,
    body: flume::Sender<Part>,
    failure: &OnceLock<VaultError>,
) -> io::Result<()> {
    // The HTTP client can drop its request body before returning an early
    // response. Keep the writer connected until we know the status.
    let upload = rx.clone();
    let request = match kind {
        None => request,
        Some(PostBodyDataKind::BoundedAndFitsIntoMemory) => {
            let mut bytes = Vec::new();
            while let Some((chunk, next)) = part(rx).await? {
                bytes.extend(chunk);
                rx = next;
            }
            request.body(bytes)
        }
        Some(PostBodyDataKind::Unbounded) => request.body(reqwest::Body::wrap_stream(
            futures_util::stream::try_unfold(rx, part),
        )),
    };
    let mut response = request.send().await.map_err(io::Error::other)?;
    if matches!(response.status().as_u16(), 401 | 403 | 404) {
        let _ = failure.set(Denied);
        return Ok(());
    }
    drop(upload);
    if !response.status().is_success() {
        return Err(aborted());
    }
    let mut headers = Vec::new();
    for (name, value) in response.headers() {
        headers.extend(name.as_str().as_bytes());
        headers.push(b':');
        headers.extend(value.as_bytes());
        headers.push(b'\n');
    }
    send(&head, &headers).await?;
    let _ = head.send_async(Part::End).await;
    while let Some(chunk) = response.chunk().await.map_err(io::Error::other)? {
        send(&body, &chunk).await?;
    }
    let _ = body.send_async(Part::End).await;
    Ok(())
}

#[test]
fn pack_entry_does_not_finish_the_upload() {
    let (send, recv) = flume::bounded(8);
    let mut output = Output(send, false);
    pack::entry(gix_pack::data::entry::Header::Blob, b"one", &mut output).unwrap();
    drop(output);
    assert!(recv.iter().all(|part| matches!(part, Part::Data(_))));
}
