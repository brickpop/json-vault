use super::*;
pub(super) const MAX_HEADERS: usize = 16 * 1024;

pub(super) async fn headers(
    input: &mut (impl AsyncRead + Unpin),
) -> Result<(StatusCode, String, Bytes)> {
    let mut prefix = Vec::new();
    let mut chunk = [0; 1024];
    loop {
        let len = chunk.len().min(MAX_HEADERS - prefix.len());
        if len == 0 {
            return Err("CGI headers too large".into());
        }
        let read = timeout(CHILD_TIMEOUT, input.read(&mut chunk[..len])).await??;
        if read == 0 {
            return Err("CGI headers missing".into());
        }
        prefix.extend_from_slice(&chunk[..read]);
        if let Some(at) = prefix.windows(4).position(|w| w == b"\r\n\r\n") {
            let (status, content_type) = cgi_headers(&prefix[..at])?;
            return Ok((status, content_type, Bytes::from(prefix).slice(at + 4..)));
        }
    }
}

fn cgi_headers(bytes: &[u8]) -> Result<(StatusCode, String)> {
    let header = std::str::from_utf8(bytes)?;
    let mut status = StatusCode::OK;
    let mut content_type = "application/octet-stream".to_owned();
    for line in header.split("\r\n") {
        if let Some(value) = line.strip_prefix("Status: ") {
            status = StatusCode::from_bytes(value.as_bytes().get(..3).ok_or("CGI status")?)?;
        }
        if let Some(value) = line.strip_prefix("Content-Type: ") {
            content_type = value.to_owned();
        }
    }
    Ok((status, content_type))
}
pub(super) async fn reply(mut file: File, origin: Option<&str>) -> Result<Reply> {
    let size = file.metadata().await?.len();
    let (status, content_type, initial) = headers(&mut file).await?;
    let body_at = file
        .seek(std::io::SeekFrom::Current(-(initial.len() as i64)))
        .await?;
    let stream = ReaderStream::new(file).map_ok(Frame::data);
    let body = BodyExt::boxed(StreamBody::new(stream));
    Ok(builder(status, content_type, origin)
        .header(header::CONTENT_LENGTH, size - body_at)
        .body(body)?)
}

pub(super) fn builder(
    status: StatusCode,
    content_type: String,
    origin: Option<&str>,
) -> hyper::http::response::Builder {
    let mut reply = Response::builder()
        .status(status)
        .header(header::VARY, "Origin")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::CONTENT_TYPE, content_type);
    if let Some(origin) = origin {
        reply = reply.header(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    }
    reply
}
