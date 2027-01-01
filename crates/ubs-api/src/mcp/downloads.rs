//! Snapshot-bound access to download bodies without buffering whole files.

use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::Response,
};
use base64::prelude::{BASE64_STANDARD, BASE64_URL_SAFE_NO_PAD, Engine as _};
use futures_util::StreamExt as _;
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::pages::{self, DOWNLOAD_KEYS, Fetch, MAX_PIN, PIN_HEADER, ReadRequest, hash_field};

const MAX_SCAN: u64 = 64 * 1024 * 1024;
const MAX_BINARY: usize = 48 * 1024;
const MAX_TEXT: usize = 64 * 1024;
const DEFAULT_TEXT: usize = 16 * 1024;
const BAD_RANGE: StatusCode = StatusCode::RANGE_NOT_SATISFIABLE;
const STALE: StatusCode = StatusCode::PRECONDITION_FAILED;
const BAD_UPSTREAM: StatusCode = StatusCode::BAD_GATEWAY;

pub(super) struct Snapshot {
    size: Option<u64>,
    mime: String,
    etag: String,
    range_supported: bool,
    pin: Option<String>,
    digest: Option<[u8; 32]>,
}

impl Snapshot {
    pub(super) fn etag(&self) -> &str {
        &self.etag
    }

    pub(super) fn id(&self, request: &ReadRequest<'_>) -> String {
        BASE64_URL_SAFE_NO_PAD.encode(self.version(request))
    }

    fn version(&self, request: &ReadRequest<'_>) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(b"ubs/mcp/download/v1\0");
        hash.update([u8::from(self.digest.is_some())]);
        for field in [
            request.tool,
            request.action,
            &self.etag,
            self.pin.as_deref().unwrap_or_default(),
        ] {
            hash_field(&mut hash, field);
        }
        for (key, value) in request.params {
            if !DOWNLOAD_KEYS.contains(&key.as_str()) {
                hash_field(&mut hash, key);
                hash_field(&mut hash, value);
            }
        }
        hash.finalize().into()
    }
}

#[derive(Serialize)]
pub(super) struct Descriptor<'a> {
    id: &'a str,
    size: Option<u64>,
    mime: &'a str,
    etag: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    digest: Option<&'a str>,
    range_supported: bool,
}

pub(super) fn descriptor<'a>(snapshot: &'a Snapshot, id: &'a str) -> Descriptor<'a> {
    let digest = snapshot
        .digest
        .as_ref()
        .and_then(|_| snapshot.etag.strip_prefix("\"sha256:")?.strip_suffix('"'));
    Descriptor {
        id,
        size: snapshot.size,
        mime: &snapshot.mime,
        etag: &snapshot.etag,
        digest,
        range_supported: snapshot.range_supported,
    }
}

pub(super) fn is_file(response: &Response) -> bool {
    // Published directory responses use the same XML MIME as some files, but
    // only the file route supplies download headers.
    response.headers().contains_key(header::ACCEPT_RANGES)
        || response.headers().contains_key(header::CONTENT_DISPOSITION)
        || response.headers().contains_key("x-ubs-mcp-download")
}

pub(super) async fn metadata(response: Response) -> Result<Snapshot, StatusCode> {
    inspect(response, 0, 0).await.map(|(snapshot, _)| snapshot)
}

// Without a strong validator we must hash the complete bounded stream. Retain
// the requested window during that same scan instead of downloading it twice.
async fn inspect(
    response: Response,
    offset: u64,
    length: usize,
) -> Result<(Snapshot, Option<Scan>), StatusCode> {
    if response.status() != StatusCode::OK {
        return Err(BAD_UPSTREAM);
    }
    let (parts, body) = response.into_parts();
    let headers = &parts.headers;
    let mut size = size(headers)?;
    let mut range_supported = headers
        .get(header::ACCEPT_RANGES)
        .is_some_and(|value| value == "bytes");
    let (etag, scan) = if let Some(etag) = strong_etag(headers) {
        (etag.to_owned(), None)
    } else {
        // A missing/weak validator cannot pin byte ranges. Hash the entire
        // bounded stream instead and verify it again before releasing a chunk.
        if size.is_some_and(|size| size > MAX_SCAN) {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        let scan = scan(body, offset, length, ScanMode::Digest).await?;
        if size.is_some_and(|size| size != scan.seen) {
            return Err(BAD_UPSTREAM);
        }
        size = Some(scan.seen);
        range_supported = false;
        let digest = scan.digest.ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
        (digest_tag(&digest), Some(scan))
    };
    Ok((
        Snapshot {
            size,
            mime: pages::mime(headers).to_owned(),
            etag,
            range_supported,
            pin: pin(headers)?.map(str::to_owned),
            digest: scan.as_ref().and_then(|scan| scan.digest),
        },
        scan,
    ))
}

fn pin(headers: &HeaderMap) -> Result<Option<&str>, StatusCode> {
    headers
        .get(PIN_HEADER)
        .map(|value| {
            if value.len() > MAX_PIN {
                return Err(StatusCode::PAYLOAD_TOO_LARGE);
            }
            value.to_str().map_err(|_| BAD_UPSTREAM)
        })
        .transpose()
}

fn strong_etag(headers: &HeaderMap) -> Option<&str> {
    let tag = pages::bounded_header(headers, header::ETAG.as_str())?;
    let opaque = tag.strip_prefix('"')?.strip_suffix('"')?;
    opaque
        .bytes()
        .all(|byte| byte == b'!' || (b'#'..=b'~').contains(&byte))
        .then_some(tag)
}

fn digest_tag(digest: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut tag = String::with_capacity(73);
    tag.push_str("\"sha256:");
    for byte in digest {
        tag.push(char::from(HEX[(byte >> 4) as usize]));
        tag.push(char::from(HEX[(byte & 0x0f) as usize]));
    }
    tag.push('"');
    tag
}

fn size(headers: &HeaderMap) -> Result<Option<u64>, StatusCode> {
    headers
        .get(header::CONTENT_LENGTH)
        .map(|value| {
            value
                .to_str()
                .ok()
                .and_then(|value| value.parse().ok())
                .ok_or(BAD_UPSTREAM)
        })
        .transpose()
}

#[derive(Clone, Copy)]
enum Encoding {
    Text,
    Base64,
}

#[derive(Serialize)]
struct Chunk<'a> {
    #[serde(flatten)]
    data: ChunkData<'a>,
    byte_offset: u64,
    total_known: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    total_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_offset: Option<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum ChunkData<'a> {
    Text(&'a str),
    Base64(String),
}

pub(super) async fn chunk<F>(
    request: &ReadRequest<'_>,
    dynamic: bool,
    id: &str,
    fetch: impl Fn(Fetch) -> F,
) -> Result<Response, StatusCode>
where
    F: Future<Output = Result<Response, StatusCode>>,
{
    let mut decoded = [0; 33];
    if id.len() != 43
        || !matches!(
            BASE64_URL_SAFE_NO_PAD.decode_slice(id, &mut decoded),
            Ok(32)
        )
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let encoding = match request.param("encoding") {
        Some("base64") => Encoding::Base64,
        None | Some("utf8") => Encoding::Text,
        _ => return Err(StatusCode::BAD_REQUEST),
    };
    let offset = request
        .param("offset")
        .map_or(Ok(0), str::parse::<u64>)
        .map_err(|_| BAD_RANGE)?;
    let (default, max) = match encoding {
        Encoding::Text => (DEFAULT_TEXT, MAX_TEXT),
        Encoding::Base64 => (MAX_BINARY, MAX_BINARY),
    };
    let length = request
        .param("length")
        .map_or(Ok(default), str::parse::<usize>)
        .map_err(|_| BAD_RANGE)?;
    if length == 0 || length > max {
        return Err(BAD_RANGE);
    }
    let end = offset.checked_add(length as u64).ok_or(BAD_RANGE)? - 1;

    // Resolve the object afresh through the authorized read. No ID carries
    // authority, client-supplied metadata, or a replay pin.
    let response = pages::upstream(fetch(Fetch::default()).await?)?;
    if dynamic && !is_file(&response) {
        return Err(STALE);
    }
    if matches!(encoding, Encoding::Text) && !pages::is_text(pages::mime(response.headers())) {
        return Err(StatusCode::NOT_ACCEPTABLE);
    }
    let (snapshot, scanned) = inspect(response, offset, length).await?;
    if decoded[..32] != snapshot.version(request) {
        return Err(STALE);
    }
    if snapshot.size.is_some_and(|size| offset >= size) {
        return Err(BAD_RANGE);
    }
    let end = snapshot.size.map_or(end, |size| end.min(size - 1));
    if !snapshot.range_supported && end >= MAX_SCAN {
        return Err(BAD_RANGE);
    }
    let (scan, total) = if let Some(scan) = scanned {
        (scan, snapshot.size)
    } else {
        let range = snapshot
            .range_supported
            .then(|| format!("bytes={offset}-{end}"));
        let response = pages::upstream(
            fetch(Fetch {
                range,
                if_match: Some(snapshot.etag.clone()),
                pin: snapshot.pin.clone(),
            })
            .await?,
        )?;
        let (parts, body) = response.into_parts();
        let headers = &parts.headers;
        if pin(headers)? != snapshot.pin.as_deref()
            || pages::mime(headers) != snapshot.mime
            || strong_etag(headers) != Some(snapshot.etag.as_str())
        {
            return Err(STALE);
        }
        if snapshot.range_supported {
            if parts.status != StatusCode::PARTIAL_CONTENT {
                return Err(STALE);
            }
            let (last, total) = validate_range(headers, offset, end, snapshot.size)?;
            let count = (last - offset + 1) as usize;
            if size(headers)?.is_some_and(|size| size != count as u64) {
                return Err(BAD_RANGE);
            }
            let scan = scan(body, 0, count, ScanMode::Exact).await?;
            (scan, total)
        } else {
            if parts.status != StatusCode::OK || headers.contains_key(header::CONTENT_RANGE) {
                return Err(BAD_RANGE);
            }
            let advertised = size(headers)?;
            if let (Some(before), Some(after)) = (snapshot.size, advertised)
                && before != after
            {
                return Err(STALE);
            }
            let known = advertised.or(snapshot.size);
            let count = (end - offset + 1) as usize;
            let scan = scan(body, offset, count, ScanMode::Window).await?;
            if known.is_some_and(|size| scan.seen > size || scan.eof && scan.seen != size) {
                return Err(STALE);
            }
            let total = known.or_else(|| scan.eof.then_some(scan.seen));
            (scan, total)
        }
    };
    if scan.bytes.is_empty() {
        return Err(BAD_RANGE);
    }
    let upper = offset
        .checked_add(scan.bytes.len() as u64)
        .ok_or(BAD_RANGE)?;
    let (data, used) = match encoding {
        Encoding::Base64 => (
            ChunkData::Base64(BASE64_STANDARD.encode(&scan.bytes)),
            scan.bytes.len(),
        ),
        Encoding::Text => {
            let bytes = &scan.bytes;
            if bytes
                .first()
                .is_some_and(|byte| (0x80..=0xbf).contains(byte))
            {
                return Err(BAD_RANGE);
            }
            let text = match std::str::from_utf8(bytes) {
                Ok(text) => text,
                Err(error) if error.error_len().is_none() && total != Some(upper) => {
                    std::str::from_utf8(&bytes[..error.valid_up_to()]).map_err(|_| BAD_UPSTREAM)?
                }
                Err(_) => return Err(StatusCode::NOT_ACCEPTABLE),
            };
            if text.is_empty() {
                return Err(BAD_RANGE);
            }
            let used = pages::text_prefix(text, MAX_TEXT)?;
            (ChunkData::Text(&text[..used]), used)
        }
    };
    let end = offset + used as u64;
    let next_offset = total.is_none_or(|total| end < total).then_some(end);
    let mut response = pages::envelope(
        Chunk {
            data,
            byte_offset: offset,
            total_known: total.is_some(),
            total_bytes: total,
            next_offset,
        },
        Some(snapshot.etag()),
        None,
        next_offset.is_some(),
        request.trace,
    )?;
    *response.status_mut() = StatusCode::PARTIAL_CONTENT;
    let total = total.map_or_else(|| "*".to_owned(), |size| size.to_string());
    response.headers_mut().insert(
        header::CONTENT_RANGE,
        HeaderValue::from_str(&format!("bytes {offset}-{}/{total}", end - 1))
            .map_err(|_| BAD_UPSTREAM)?,
    );
    response.headers_mut().insert(
        header::ETAG,
        HeaderValue::from_str(&snapshot.etag).map_err(|_| BAD_UPSTREAM)?,
    );
    Ok(response)
}

fn validate_range(
    headers: &HeaderMap,
    offset: u64,
    requested_end: u64,
    known: Option<u64>,
) -> Result<(u64, Option<u64>), StatusCode> {
    let range = pages::bounded_header(headers, header::CONTENT_RANGE.as_str()).ok_or(BAD_RANGE)?;
    let (interval, size) = range
        .strip_prefix("bytes ")
        .and_then(|value| value.split_once('/'))
        .ok_or(BAD_RANGE)?;
    let (start, end) = interval.split_once('-').ok_or(BAD_RANGE)?;
    let start = start.parse::<u64>().map_err(|_| BAD_RANGE)?;
    let end = end.parse::<u64>().map_err(|_| BAD_RANGE)?;
    let total = if size == "*" {
        None
    } else {
        Some(size.parse::<u64>().map_err(|_| BAD_RANGE)?)
    };
    if known.is_some() && known != total {
        return Err(STALE);
    }
    let expected = total
        .and_then(|total| total.checked_sub(1))
        .map_or(requested_end, |last| requested_end.min(last));
    if start != offset || end < start || end != expected || total == Some(0) {
        return Err(BAD_RANGE);
    }
    Ok((end, total))
}

#[derive(Clone, Copy)]
enum ScanMode {
    Digest,
    Exact,
    Window,
}

struct Scan {
    bytes: Vec<u8>,
    digest: Option<[u8; 32]>,
    seen: u64,
    eof: bool,
}

async fn scan(body: Body, offset: u64, count: usize, mode: ScanMode) -> Result<Scan, StatusCode> {
    let end = offset.checked_add(count as u64).ok_or(BAD_RANGE)?;
    let mut bytes = Vec::with_capacity(count);
    let mut digest = matches!(mode, ScanMode::Digest).then(Sha256::new);
    let mut seen = 0;
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| BAD_UPSTREAM)?;
        let length = chunk.len() as u64;
        let next = seen + length;
        if let Some(hash) = &mut digest {
            if next > MAX_SCAN {
                return Err(StatusCode::PAYLOAD_TOO_LARGE);
            }
            hash.update(&chunk);
        }
        if matches!(mode, ScanMode::Exact) && next > end {
            return Err(BAD_RANGE);
        }
        if offset < next && seen < end {
            let start = offset.saturating_sub(seen) as usize;
            let stop = (end - seen).min(length) as usize;
            bytes.extend_from_slice(&chunk[start..stop]);
        }
        seen = next;
        if matches!(mode, ScanMode::Window) && seen > end {
            return Ok(Scan {
                bytes,
                digest: None,
                seen,
                eof: false,
            });
        }
    }
    if matches!(mode, ScanMode::Exact) && seen != end {
        return Err(BAD_RANGE);
    }
    Ok(Scan {
        bytes,
        digest: digest.map(|hash| hash.finalize().into()),
        seen,
        eof: true,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use axum::body::to_bytes;
    use bytes::Bytes;
    use futures_util::stream;
    use serde_json::Value;
    use uuid::Uuid;

    use super::*;
    use crate::mcp::pages::execute;

    fn request(params: &BTreeMap<String, String>) -> ReadRequest<'_> {
        ReadRequest {
            tool: "ubs_artifact_read",
            action: "download_binary",
            params,
            trace: Uuid::nil(),
        }
    }

    fn response(
        body: impl Into<Body>,
        mime: &'static str,
        etag: &'static str,
        size: u64,
        range: Option<&'static str>,
    ) -> Response {
        let mut response = Response::new(body.into());
        if range.is_some() {
            *response.status_mut() = StatusCode::PARTIAL_CONTENT;
        }
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(size));
        headers.insert(header::ETAG, HeaderValue::from_static(etag));
        headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        headers.insert(PIN_HEADER, HeaderValue::from_static("immutable"));
        if let Some(range) = range {
            headers.insert(header::CONTENT_RANGE, HeaderValue::from_static(range));
        }
        response
    }

    async fn data(response: Response) -> Value {
        let body = to_bytes(response.into_body(), 68 * 1024)
            .await
            .expect("bounded JSON envelope");
        serde_json::from_slice(&body).expect("JSON envelope")
    }

    fn head(mime: &'static str, size: u64) -> Response {
        // A strong ETag allows the caller to drop the metadata body unread.
        let unread = stream::poll_fn(
            |_| -> std::task::Poll<Option<Result<Bytes, std::io::Error>>> {
                panic!("metadata must not poll a validated download body")
            },
        );
        response(Body::from_stream(unread), mime, "\"a\"", size, None)
    }

    async fn handle(mime: &'static str, size: u64) -> String {
        let params = BTreeMap::new();
        let output = execute(request(&params), "download", async |_| Ok(head(mime, size)))
            .await
            .expect("metadata");
        let json = data(output).await;
        assert_eq!(json["data"]["size"], size);
        assert_eq!(json["data"]["range_supported"], true);
        json["data"]["id"].as_str().expect("handle").into()
    }

    #[tokio::test]
    async fn independently_resolved_ids_match_only_the_same_object_version() {
        let id = handle("text/plain", 6).await;
        assert_eq!(handle("text/plain", 6).await, id);
        for (selection, etag) in [(Some("other-object"), "\"a\""), (None, "\"new\"")] {
            let mut params = BTreeMap::from([("handle".into(), id.clone())]);
            if let Some(file) = selection {
                params.insert("file".into(), file.into());
            }
            let read = execute(request(&params), "download", async |fetch: Fetch| {
                assert!(fetch.if_match.is_none(), "must not read a stale object");
                Ok(response(Body::empty(), "text/plain", etag, 6, None))
            })
            .await;
            assert_eq!(read.err(), Some(STALE));
        }
    }

    #[tokio::test]
    async fn binary_requires_opt_in_and_original_bytes_stay_within_cap() {
        let id = handle("application/octet-stream", MAX_BINARY as u64).await;
        let mut params = BTreeMap::from([("handle".into(), id)]);
        let missing = execute(request(&params), "download", async |_| {
            Ok(head("application/octet-stream", MAX_BINARY as u64))
        })
        .await;
        assert_eq!(missing.err(), Some(StatusCode::NOT_ACCEPTABLE));
        params.insert("encoding".into(), "base64".into());
        params.insert("length".into(), (MAX_BINARY + 1).to_string());
        let oversized = execute(request(&params), "download", async |_| {
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        })
        .await;
        assert_eq!(oversized.err(), Some(BAD_RANGE));
        params.insert("length".into(), MAX_BINARY.to_string());
        let chunk = execute(request(&params), "download", async |fetch: Fetch| {
            if fetch.range.is_none() {
                assert!(fetch.if_match.is_none());
                return Ok(head("application/octet-stream", MAX_BINARY as u64));
            }
            assert_eq!(fetch.range.as_deref(), Some("bytes=0-49151"));
            assert_eq!(fetch.if_match.as_deref(), Some("\"a\""));
            assert_eq!(fetch.pin.as_deref(), Some("immutable"));
            Ok(response(
                vec![0xff; MAX_BINARY],
                "application/octet-stream",
                "\"a\"",
                MAX_BINARY as u64,
                Some("bytes 0-49151/49152"),
            ))
        })
        .await
        .expect("base64 chunk");
        assert_eq!(chunk.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            chunk.headers()[header::CONTENT_RANGE],
            "bytes 0-49151/49152"
        );
        assert_eq!(chunk.headers()[header::ETAG], "\"a\"");
        let json = data(chunk).await;
        let source = BASE64_STANDARD
            .decode(json["data"]["base64"].as_str().expect("base64"))
            .expect("valid base64");
        assert_eq!(source, vec![0xff; MAX_BINARY]);
        assert_eq!(json["truncated"], false);
    }

    #[tokio::test]
    async fn range_mismatch_and_stale_validator_do_not_release_bytes() {
        let id = handle("text/plain", 6).await;
        let params = BTreeMap::from([("handle".into(), id), ("length".into(), "4".into())]);
        let unauthorized = execute(request(&params), "download", async |_| {
            Err(StatusCode::FORBIDDEN)
        })
        .await;
        assert_eq!(unauthorized.err(), Some(StatusCode::FORBIDDEN));
        let stale = execute(request(&params), "download", async |fetch: Fetch| {
            if fetch.range.is_none() {
                return Ok(head("text/plain", 6));
            }
            Ok(response(
                "defg",
                "text/plain",
                "\"b\"",
                4,
                Some("bytes 0-3/6"),
            ))
        })
        .await;
        assert_eq!(stale.err(), Some(STALE));
        let wrong = execute(request(&params), "download", async |fetch: Fetch| {
            if fetch.range.is_none() {
                return Ok(head("text/plain", 6));
            }
            Ok(response(
                "defg",
                "text/plain",
                "\"a\"",
                4,
                Some("bytes 1-4/6"),
            ))
        })
        .await;
        assert_eq!(wrong.err(), Some(BAD_RANGE));
        let short = execute(request(&params), "download", async |fetch: Fetch| {
            if fetch.range.is_none() {
                return Ok(head("text/plain", 6));
            }
            Ok(response(
                "de",
                "text/plain",
                "\"a\"",
                4,
                Some("bytes 0-3/6"),
            ))
        })
        .await;
        assert_eq!(short.err(), Some(BAD_RANGE));
    }

    #[tokio::test]
    async fn text_chunks_end_at_utf8_boundaries() {
        let id = handle("text/plain", 6).await;
        let mut params = BTreeMap::from([("handle".into(), id), ("length".into(), "3".into())]);
        let first = execute(request(&params), "download", async |fetch: Fetch| {
            if fetch.range.is_none() {
                return Ok(head("text/plain", 6));
            }
            Ok(response(
                &b"ab\xe2"[..],
                "text/plain",
                "\"a\"",
                3,
                Some("bytes 0-2/6"),
            ))
        })
        .await
        .expect("trimmed range");
        assert_eq!(first.headers()[header::CONTENT_RANGE], "bytes 0-1/6");
        let first = data(first).await;
        assert_eq!(first["data"]["text"], "ab");
        assert_eq!(first["data"]["next_offset"], 2);
        params.insert("offset".into(), "3".into());
        let invalid = execute(request(&params), "download", async |fetch: Fetch| {
            if fetch.range.is_none() {
                return Ok(head("text/plain", 6));
            }
            Ok(response(
                &b"\x98\x80c"[..],
                "text/plain",
                "\"a\"",
                3,
                Some("bytes 3-5/6"),
            ))
        })
        .await;
        assert_eq!(invalid.err(), Some(BAD_RANGE));
    }

    fn streamed(parts: [&'static [u8]; 3]) -> Response {
        let body = Body::from_stream(stream::iter(
            parts.map(|part| Ok::<_, std::io::Error>(Bytes::from_static(part))),
        ));
        let mut response = Response::new(body);
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
        response
    }

    #[tokio::test]
    async fn non_range_chunk_validates_full_digest_including_bytes_outside_window() {
        let mut params = BTreeMap::new();
        let initial = execute(request(&params), "download", async |_| {
            Ok(streamed([b"skip", b"read", b"tail"]))
        })
        .await
        .expect("digest metadata");
        let initial = data(initial).await;
        assert_eq!(initial["data"]["range_supported"], false);
        assert_eq!(initial["data"]["size"], 12);
        params.insert(
            "handle".into(),
            initial["data"]["id"].as_str().expect("handle").into(),
        );
        params.insert("offset".into(), "4".into());
        params.insert("length".into(), "4".into());
        let chunk = execute(request(&params), "download", async |fetch: Fetch| {
            assert!(fetch.range.is_none());
            assert!(fetch.if_match.is_none());
            Ok(streamed([b"skip", b"read", b"tail"]))
        })
        .await
        .expect("streamed chunk");
        assert_eq!(chunk.headers()[header::CONTENT_RANGE], "bytes 4-7/12");
        assert_eq!(
            chunk.headers()[header::ETAG].to_str().ok(),
            initial["data"]["etag"].as_str(),
        );
        assert_eq!(data(chunk).await["data"]["text"], "read");
        let changed = execute(request(&params), "download", async |_| {
            Ok(streamed([b"skip", b"read", b"fail"]))
        })
        .await;
        assert_eq!(changed.err(), Some(STALE));
    }

    #[tokio::test]
    async fn no_range_downloads_bound_offset_even_if_size_is_valid() {
        let mut params = BTreeMap::new();
        let initial = execute(request(&params), "download", async |_| {
            let mut file = response(Body::empty(), "text/plain", "\"a\"", MAX_SCAN + 2, None);
            file.headers_mut().remove(header::ACCEPT_RANGES);
            Ok(file)
        })
        .await
        .expect("metadata");
        let initial = data(initial).await;
        params.insert(
            "handle".into(),
            initial["data"]["id"].as_str().expect("handle").into(),
        );
        params.insert("offset".into(), (MAX_SCAN + 1).to_string());
        let oversized = execute(request(&params), "download", async |fetch: Fetch| {
            assert!(fetch.if_match.is_none());
            let mut file = head("text/plain", MAX_SCAN + 2);
            file.headers_mut().remove(header::ACCEPT_RANGES);
            Ok(file)
        })
        .await;
        assert_eq!(oversized.err(), Some(BAD_RANGE));
    }

    #[tokio::test]
    async fn non_range_with_validator_stops_after_reading_window() {
        let mut params = BTreeMap::new();
        let initial = execute(request(&params), "download", async |_| {
            let mut file = response(Body::empty(), "text/plain", "\"a\"", 17, None);
            file.headers_mut().remove(header::ACCEPT_RANGES);
            Ok(file)
        })
        .await
        .expect("metadata");
        let initial = data(initial).await;
        params.insert(
            "handle".into(),
            initial["data"]["id"].as_str().expect("handle").into(),
        );
        params.insert("offset".into(), "4".into());
        params.insert("length".into(), "4".into());
        let chunk = execute(request(&params), "download", async |fetch: Fetch| {
            assert!(fetch.range.is_none());
            if fetch.if_match.is_none() {
                let mut file = head("text/plain", 17);
                file.headers_mut().remove(header::ACCEPT_RANGES);
                return Ok(file);
            }
            assert_eq!(fetch.if_match.as_deref(), Some("\"a\""));
            let body = Body::from_stream(stream::iter([
                Ok(Bytes::from_static(b"skip")),
                Ok(Bytes::from_static(b"read-more")),
                Err(std::io::Error::other("must not read remainder")),
            ]));
            let mut file = response(body, "text/plain", "\"a\"", 17, None);
            file.headers_mut().remove(header::ACCEPT_RANGES);
            Ok(file)
        })
        .await
        .expect("bounded stream window");
        assert_eq!(chunk.headers()[header::CONTENT_RANGE], "bytes 4-7/17");
        assert_eq!(data(chunk).await["data"]["text"], "read");
    }
}
