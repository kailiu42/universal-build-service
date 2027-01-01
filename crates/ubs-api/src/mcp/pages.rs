//! Bounded read envelopes and ordinary positions in the current read result.

use std::{collections::BTreeMap, io};

use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::Response,
};
use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine as _};
use bytes::Bytes;
use futures_util::StreamExt as _;
use serde::Serialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::downloads;

const MAX_PARAMS: usize = 16 * 1024;
const MAX_PAGE_INPUT: usize = 4 * 1024 * 1024;
const DATA_LIMIT: usize = 64 * 1024;
const RESPONSE_LIMIT: usize = DATA_LIMIT + 4 * 1024;
const PAGE_KEYS: [&str; 3] = ["cursor", "page_limit", "revision"];
pub(super) const DOWNLOAD_KEYS: [&str; 4] = ["handle", "offset", "length", "encoding"];

pub(crate) const PIN_HEADER: &str = "x-ubs-mcp-pin";
pub(super) const MAX_PIN: usize = 8 * 1024;
const MAX_VALIDATOR: usize = 256;

pub(super) struct ReadRequest<'a> {
    pub(super) tool: &'a str,
    pub(super) action: &'a str,
    pub(super) params: &'a BTreeMap<String, String>,
    pub(super) trace: Uuid,
}

#[derive(Default)]
pub(super) struct Fetch {
    pub(super) range: Option<String>,
    pub(super) if_match: Option<String>,
    pub(super) pin: Option<String>,
}

impl ReadRequest<'_> {
    pub(super) fn param(&self, key: &str) -> Option<&str> {
        self.params.get(key).map(String::as_str)
    }

    fn limit(&self, default: usize, max: usize) -> Result<usize, StatusCode> {
        self.param("page_limit").map_or(Ok(default), |value| {
            decimal(value)
                .filter(|n| (1..=max).contains(n))
                .ok_or(StatusCode::BAD_REQUEST)
        })
    }
}

fn decimal(value: &str) -> Option<usize> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

pub(super) fn hash_field(hash: &mut Sha256, value: &str) {
    hash.update((value.len() as u64).to_be_bytes());
    hash.update(value.as_bytes());
}

pub(super) type NativePage = (StatusCode, Value, Option<String>);

pub(super) async fn execute_native<F>(
    request: ReadRequest<'_>,
    fetch: impl FnOnce(usize, Option<String>) -> F,
) -> Result<Response, StatusCode>
where
    F: Future<Output = Result<NativePage, StatusCode>>,
{
    let invalid = StatusCode::BAD_REQUEST;
    // `offset` is an action-specific log filter for failures, not a download argument.
    if ["handle", "length", "encoding", "revision"]
        .iter()
        .any(|key| request.param(key).is_some())
    {
        return Err(invalid);
    }
    let boundary = request.param("cursor");
    if boundary.is_some_and(|position| {
        position.is_empty() || position.len() > 20 || !position.bytes().all(|b| b.is_ascii_digit())
    }) {
        return Err(invalid);
    }
    let (status, data, next) = fetch(request.limit(25, 100)?, boundary.map(str::to_owned)).await?;
    let mut response = envelope(data, None, next.as_deref(), next.is_some(), request.trace)?;
    *response.status_mut() = status;
    Ok(response)
}

pub(super) async fn execute<F>(
    request: ReadRequest<'_>,
    profile: &str,
    fetch: impl Fn(Fetch) -> F,
) -> Result<Response, StatusCode>
where
    F: Future<Output = Result<Response, StatusCode>>,
{
    let size = request
        .params
        .iter()
        .map(|(key, value)| key.len() + value.len())
        .sum::<usize>();
    if size > MAX_PARAMS {
        return Err(StatusCode::BAD_REQUEST);
    }
    if !matches!(profile, "page" | "download" | "dynamic") {
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    let chunk_requested = DOWNLOAD_KEYS
        .iter()
        .any(|key| (profile != "page" || *key != "offset") && request.param(key).is_some());
    let page_requested = PAGE_KEYS.iter().any(|key| request.param(key).is_some());
    if (chunk_requested && page_requested)
        || (chunk_requested && profile == "page")
        || (page_requested && profile == "download")
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    if chunk_requested {
        let id = request.param("handle").ok_or(StatusCode::BAD_REQUEST)?;
        return downloads::chunk(&request, profile == "dynamic", id, fetch).await;
    }
    let response = upstream(fetch(Fetch::default()).await?)?;
    if profile == "download" || profile == "dynamic" && downloads::is_file(&response) {
        if page_requested {
            return Err(StatusCode::BAD_REQUEST);
        }
        let meta = downloads::metadata(response).await?;
        let id = meta.id(&request);
        return envelope(
            downloads::descriptor(&meta, &id),
            Some(meta.etag()),
            None,
            false,
            request.trace,
        );
    }
    page(&request, response).await
}

pub(super) fn upstream(response: Response) -> Result<Response, StatusCode> {
    if response.status().is_success() {
        Ok(response)
    } else if response.status().is_redirection() {
        Err(StatusCode::BAD_GATEWAY)
    } else {
        Err(response.status())
    }
}

pub(super) fn bounded_header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)?
        .to_str()
        .ok()
        .filter(|value| !value.is_empty() && value.len() <= MAX_VALIDATOR)
}

pub(super) fn mime(headers: &HeaderMap) -> &str {
    bounded_header(headers, header::CONTENT_TYPE.as_str()).unwrap_or("application/octet-stream")
}

fn media_type(mime: &str) -> &str {
    mime.split_once(';').map_or(mime, |(kind, _)| kind.trim())
}

fn is_json(mime: &str) -> bool {
    let media = media_type(mime);
    media == "application/json" || media.ends_with("+json")
}

pub(super) fn is_text(mime: &str) -> bool {
    let media = media_type(mime);
    media.starts_with("text/")
        || is_json(mime)
        || media == "application/xml"
        || media.ends_with("+xml")
}

async fn page(request: &ReadRequest<'_>, response: Response) -> Result<Response, StatusCode> {
    if response.status() != StatusCode::OK {
        return Err(StatusCode::BAD_GATEWAY);
    }
    let (parts, body) = response.into_parts();
    let bounded = page_body(body).await?;
    let upstream_revision = bounded_header(&parts.headers, header::ETAG.as_str());
    let content_type = mime(&parts.headers);
    let cursor = request.param("cursor");
    let pos = cursor.map_or(Ok(0), |raw| decimal(raw).ok_or(StatusCode::BAD_REQUEST))?;
    let supplied_revision = request.param("revision");
    if cursor.is_some() && supplied_revision.is_none() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let fingerprint = || {
        // Fingerprint the authorized view; an ETag alone can omit ACL filtering.
        let mut hash = Sha256::new();
        hash.update(b"ubs/mcp/page/v1\0");
        hash_field(&mut hash, upstream_revision.unwrap_or_default());
        hash_field(&mut hash, content_type);
        hash.update(&bounded);
        BASE64_URL_SAFE_NO_PAD.encode(hash.finalize())
    };
    let revision = supplied_revision.map(|_| fingerprint());
    if supplied_revision != revision.as_deref() {
        return Err(StatusCode::CONFLICT);
    }
    let continuation = |next: Option<usize>| {
        let revision = revision.or_else(|| next.map(|_| fingerprint()));
        (next.map(|n| n.to_string()), revision)
    };
    if is_json(content_type) {
        let mut value: Value =
            serde_json::from_slice(&bounded).map_err(|_| StatusCode::BAD_GATEWAY)?;
        let limit = request.limit(25, 100)?;
        if let Value::Array(items) = &value {
            let end = json_page_end(items, pos, limit, Budget(DATA_LIMIT - 2))?;
            let (next, revision) = continuation((end < items.len()).then_some(end));
            return envelope(
                &items[pos..end],
                revision.as_deref().or(upstream_revision),
                next.as_deref(),
                next.is_some(),
                request.trace,
            );
        }
        if let Some(key) = collection_key(request)
            && let Value::Object(object) = &mut value
            && let Some((items, budget)) = wrapped_collection(object, key)?
        {
            let end = json_page_end(items, pos, limit, budget)?;
            let (next, revision) = continuation((end < items.len()).then_some(end));
            items.truncate(end);
            drop(items.drain(..pos));
            return envelope(
                &value,
                revision.as_deref().or(upstream_revision),
                next.as_deref(),
                next.is_some(),
                request.trace,
            );
        }
        if cursor.is_some() || supplied_revision.is_some() {
            return Err(StatusCode::BAD_REQUEST);
        }
        envelope(&value, upstream_revision, None, false, request.trace)
    } else {
        let text = std::str::from_utf8(&bounded).map_err(|_| StatusCode::BAD_GATEWAY)?;
        let remaining = text.get(pos..).ok_or(StatusCode::BAD_REQUEST)?;
        let limit = request.limit(16 * 1024, DATA_LIMIT)?;
        let end = pos + text_prefix(remaining, limit)?;
        let (next, revision) = continuation((end < text.len()).then_some(end));
        envelope(
            TextData {
                text: &text[pos..end],
                byte_offset: pos,
                total_known: true,
                total_bytes: text.len(),
            },
            revision.as_deref().or(upstream_revision),
            next.as_deref(),
            next.is_some(),
            request.trace,
        )
    }
}

fn collection_key(request: &ReadRequest<'_>) -> Option<&'static str> {
    Some(match (request.tool, request.action) {
        ("ubs_source_read", "list_files") => "files",
        // Row codes are positional: every page needs the full target list.
        ("ubs_build_read", "get_project_results") => "rows",
        ("ubs_build_read", "get_project_result_summary") => "targets",
        ("ubs_source_read", "list_revisions")
        | ("ubs_meta_read", "get_project_role_principals" | "get_package_role_principals")
        | ("ubs_yocto_read", "list_yocto_config_revisions" | "list_layer_snapshots") => "items",
        ("ubs_meta_read", "get_project_flags" | "get_package_flags") => "flags",
        ("ubs_yocto_read", "get_layer_tree") => "entries",
        ("ubs_yocto_read", "get_layer_diff") => "changes",
        ("ubs_instance_read", "get_components") => "components",
        ("ubs_resource_read", "get_resource_pools" | "get_resource_statistics") => "pools",
        _ => return None,
    })
}

fn wrapped_collection<'a>(
    object: &'a mut Map<String, Value>,
    collection: &str,
) -> Result<Option<(&'a mut Vec<Value>, Budget)>, StatusCode> {
    if !object.get(collection).is_some_and(Value::is_array) {
        return Ok(None);
    }
    let mut budget = Budget(DATA_LIMIT);
    // Count braces, brackets, one colon per field, and the inter-field commas.
    budget
        .spend(4 + object.len() * 2 - 1)
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
    for (key, value) in &*object {
        serde_json::to_writer(&mut budget, key).map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
        if key != collection {
            serde_json::to_writer(&mut budget, value).map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
        }
    }
    Ok(object
        .get_mut(collection)
        .and_then(Value::as_array_mut)
        .map(|items| (items, budget)))
}

fn json_page_end(
    items: &[Value],
    pos: usize,
    limit: usize,
    mut budget: Budget,
) -> Result<usize, StatusCode> {
    let remaining = items.get(pos..).ok_or(StatusCode::BAD_REQUEST)?;
    let mut count = 0;
    for item in remaining.iter().take(limit) {
        if count > 0 && budget.spend(1).is_err()
            || serde_json::to_writer(&mut budget, item).is_err()
        {
            break;
        }
        count += 1;
    }
    if count == 0 && !remaining.is_empty() {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    Ok(pos + count)
}

async fn page_body(body: Body) -> Result<Bytes, StatusCode> {
    let mut stream = body.into_data_stream();
    let read_error = |_| StatusCode::BAD_GATEWAY;
    let Some(first) = stream.next().await.transpose().map_err(read_error)? else {
        return Ok(Bytes::new());
    };
    if first.len() > MAX_PAGE_INPUT {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let Some(second) = stream.next().await.transpose().map_err(read_error)? else {
        return Ok(first);
    };
    if second.len() > MAX_PAGE_INPUT - first.len() {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let mut bytes = Vec::with_capacity(first.len() + second.len());
    bytes.extend_from_slice(&first);
    bytes.extend_from_slice(&second);
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(read_error)?;
        if chunk.len() > MAX_PAGE_INPUT - bytes.len() {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes.into())
}

// Limit both source bytes and their JSON representation; control characters
// may expand into six-byte escapes even though they occupy one source byte.
pub(super) fn text_prefix(text: &str, limit: usize) -> Result<usize, StatusCode> {
    let boundary = text.floor_char_boundary(text.len().min(limit));
    let mut used = 0;
    for (index, ch) in text[..boundary].char_indices() {
        used += match ch {
            '"' | '\\' | '\u{8}' | '\u{c}' | '\n' | '\r' | '\t' => 2,
            '\u{0}'..='\u{1f}' => 6,
            _ => ch.len_utf8(),
        };
        if used > DATA_LIMIT {
            return Ok(index);
        }
    }
    if boundary == 0 && !text.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(boundary)
}

#[derive(Serialize)]
struct TextData<'a> {
    text: &'a str,
    byte_offset: usize,
    total_known: bool,
    total_bytes: usize,
}

#[derive(Serialize)]
struct Envelope<'a, T> {
    data: T,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_cursor: Option<&'a str>,
    truncated: bool,
    trace_id: &'a str,
}

pub(super) fn envelope(
    data: impl Serialize,
    revision: Option<&str>,
    next_cursor: Option<&str>,
    truncated: bool,
    trace_id: Uuid,
) -> Result<Response, StatusCode> {
    let mut bytes = Bounded {
        bytes: Vec::new(),
        budget: Budget(RESPONSE_LIMIT),
    };
    let mut trace_buffer = Uuid::encode_buffer();
    serde_json::to_writer(
        &mut bytes,
        &Envelope {
            data,
            revision,
            next_cursor,
            truncated,
            trace_id: trace_id.as_hyphenated().encode_lower(&mut trace_buffer),
        },
    )
    .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
    let mut response = Response::new(Body::from(bytes.bytes));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    Ok(response)
}

struct Budget(usize);

impl Budget {
    fn spend(&mut self, len: usize) -> io::Result<()> {
        self.0 = self
            .0
            .checked_sub(len)
            .ok_or_else(|| io::Error::other("MCP read byte budget exceeded"))?;
        Ok(())
    }
}

impl io::Write for Budget {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.spend(buf.len())?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Bounded {
    bytes: Vec<u8>,
    budget: Budget,
}

impl io::Write for Bounded {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.budget.spend(buf.len())?;
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use axum::{body::to_bytes, response::IntoResponse as _};
    use serde_json::json;

    use super::*;

    fn request(params: &BTreeMap<String, String>) -> ReadRequest<'_> {
        ReadRequest {
            tool: "ubs_source_read",
            action: "history",
            params,
            trace: Uuid::nil(),
        }
    }

    #[tokio::test]
    async fn native_continuation_uses_plain_position() {
        let params = BTreeMap::new();
        let first = execute_native(request(&params), |_, _| async {
            Ok((StatusCode::OK, json!({"first": 1}), Some("2".into())))
        })
        .await
        .expect("first page");
        assert_eq!(data(first).await["next_cursor"], "2");
        let params = BTreeMap::from([("cursor".into(), "2".into())]);
        let next = execute_native(request(&params), |_, boundary| async move {
            let position = boundary.unwrap().parse::<u64>().unwrap();
            Ok((StatusCode::OK, json!({"position": position}), None))
        })
        .await
        .expect("second page");
        assert_eq!(data(next).await["data"]["position"], 2);
    }

    #[tokio::test]
    async fn native_does_not_accept_chunk_parameters_or_out_of_range_limits() {
        for (key, value) in [
            ("handle", "opaque"),
            ("length", "20"),
            ("encoding", "base64"),
            ("revision", "v1"),
            ("cursor", "-1"),
            ("cursor", "invalid!"),
            ("page_limit", "0"),
            ("page_limit", "101"),
        ] {
            let params = BTreeMap::from([(key.into(), value.into())]);
            assert_eq!(
                execute_native(request(&params), |_, _| async { panic!("must not query") })
                    .await
                    .expect_err("invalid pagination"),
                StatusCode::BAD_REQUEST
            );
        }
    }

    fn resume(params: &mut BTreeMap<String, String>, page: &Value) {
        for (param, field) in [("cursor", "next_cursor"), ("revision", "revision")] {
            params.insert(param.into(), page[field].as_str().expect(field).into());
        }
    }

    fn text(body: impl Into<Body>) -> Response {
        let mut response = Response::new(body.into());
        response
            .headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
        response
    }

    async fn data(response: Response) -> Value {
        let body = to_bytes(response.into_body(), RESPONSE_LIMIT)
            .await
            .expect("bounded serialized envelope");
        serde_json::from_slice(&body).expect("JSON envelope")
    }

    async fn read_json(
        params: &BTreeMap<String, String>,
        tool: &str,
        action: &str,
        body: &Value,
    ) -> Result<Response, StatusCode> {
        let request = ReadRequest {
            tool,
            action,
            ..request(params)
        };
        execute(request, "page", async |_| {
            Ok(axum::Json(body).into_response())
        })
        .await
    }

    #[tokio::test]
    async fn utf8_pages_resume_at_byte_boundaries_and_reject_changed_snapshot() {
        let mut params = BTreeMap::from([("page_limit".into(), "5".into())]);
        let response = execute(request(&params), "page", async |_| Ok(text("ab☀éz")))
            .await
            .expect("first page");
        let first = data(response).await;
        assert_eq!(first["data"]["text"], "ab☀");
        assert_eq!(first["data"]["byte_offset"], 0);
        assert_eq!(first["data"]["total_bytes"], 8);
        assert_eq!(first["truncated"], true);
        resume(&mut params, &first);
        let response = execute(request(&params), "page", async |_| Ok(text("ab☀éz")))
            .await
            .expect("second page");
        let second = data(response).await;
        assert_eq!(second["data"]["text"], "éz");
        assert_eq!(second["data"]["byte_offset"], 5);
        assert_eq!(second["truncated"], false);
        assert!(second.get("next_cursor").is_none());
        assert_eq!(first["next_cursor"], "5");
        assert_eq!(second["revision"], first["revision"]);
        let stale = execute(request(&params), "page", async |_| Ok(text("a"))).await;
        assert_eq!(stale.err(), Some(StatusCode::CONFLICT));
        params.insert("cursor".into(), "3".into());
        let invalid = execute(request(&params), "page", async |_| Ok(text("ab☀éz"))).await;
        assert_eq!(invalid.err(), Some(StatusCode::BAD_REQUEST));
        params.remove("revision");
        let missing = execute(request(&params), "page", async |_| Ok(text("ab☀éz"))).await;
        assert_eq!(missing.err(), Some(StatusCode::BAD_REQUEST));
    }

    #[tokio::test]
    async fn escaped_text_and_upstream_input_have_independent_byte_caps() {
        let params = BTreeMap::from([("page_limit".into(), DATA_LIMIT.to_string())]);
        let escaped = "\0".repeat(DATA_LIMIT);
        let response = execute(request(&params), "page", async |_| {
            Ok(text(escaped.clone()))
        })
        .await
        .expect("escaped text fits after truncation");
        let first = data(response).await;
        assert_eq!(
            first["data"]["text"].as_str().expect("text").len(),
            DATA_LIMIT / 6,
        );
        assert_eq!(first["truncated"], true);
        let too_large = execute(request(&params), "page", async |_| {
            Ok(text(vec![b'x'; MAX_PAGE_INPUT + 1]))
        })
        .await;
        assert_eq!(too_large.err(), Some(StatusCode::PAYLOAD_TOO_LARGE));
    }

    #[tokio::test]
    async fn json_arrays_default_to_25_items_and_resume_without_overlap() {
        let values: Vec<_> = (0..30).collect();
        let mut params = BTreeMap::new();
        let first = execute(request(&params), "page", async |_| {
            Ok(axum::Json(&values).into_response())
        })
        .await
        .expect("first page");
        let first = data(first).await;
        assert_eq!(first["data"], serde_json::json!(&values[..25]));
        resume(&mut params, &first);
        let last = execute(request(&params), "page", async |_| {
            Ok(axum::Json(&values).into_response())
        })
        .await
        .expect("last page");
        assert_eq!(data(last).await["data"], serde_json::json!(&values[25..]));
    }

    #[tokio::test]
    async fn file_list_pages_preserve_metadata_and_bind_the_full_snapshot() {
        let mut params = BTreeMap::from([("page_limit".into(), "1".into())]);
        let read = async |params: &BTreeMap<String, String>, body: &Value| {
            read_json(params, "ubs_source_read", "list_files", body).await
        };
        let metadata = json!({
            "rev": "3",
            "vrev": "2",
            "srcmd5": "00000000000000000000000000000000",
            "linkinfo": {"project": "upstream", "package": "base"},
        });
        let a = json!({"name": "a", "md5": "11111111111111111111111111111111", "size": 1, "mtime": null});
        let b = json!({"name": "b", "md5": "22222222222222222222222222222222", "size": 2, "mtime": null});
        let mut body = metadata.clone();
        body["files"] = json!([a, b]);
        let first = data(read(&params, &body).await.expect("first page")).await;
        let mut expected = metadata;
        expected["files"] = json!([a]);
        assert_eq!(first["data"], expected);
        assert_eq!(first["truncated"], true);
        resume(&mut params, &first);
        let last = data(read(&params, &body).await.expect("last page")).await;
        expected["files"] = json!([b]);
        assert_eq!(last["data"], expected);
        assert_eq!(last["truncated"], false);
        assert!(last.get("next_cursor").is_none());

        let mut changed_item = body.clone();
        changed_item["files"][1]["size"] = json!(3);
        body["linkinfo"]["project"] = json!("other");
        for changed in [&changed_item, &body] {
            assert_eq!(
                read(&params, changed).await.err(),
                Some(StatusCode::CONFLICT)
            );
        }
    }

    #[tokio::test]
    async fn result_matrix_pages_rows_but_summary_pages_targets() {
        let params = BTreeMap::from([("page_limit".into(), "1".into())]);
        let targets = json!([
            {"repository": "standard", "arch": "x86_64", "state": "published", "details": null, "dirty": false},
            {"repository": "standard", "arch": "aarch64", "state": "building", "details": null, "dirty": true},
        ]);
        let matrix = json!({
            "cursor": "snapshot",
            "targets": targets,
            "rows": [
                {"package": "a", "codes": ["succeeded", "building"], "details": {}},
                {"package": "b", "codes": ["failed", null], "details": {"0": "failed to build"}},
            ],
        });
        let summary = json!({
            "cursor": "snapshot",
            "targets": [
                {"repository": "standard", "arch": "x86_64", "state": "published", "details": null,
                    "dirty": false, "counts": {"succeeded": 1, "failed": 1}},
                {"repository": "standard", "arch": "aarch64", "state": "building", "details": null,
                    "dirty": true, "counts": {"building": 1}},
            ],
        });
        for (action, key, body) in [
            ("get_project_results", "rows", matrix),
            ("get_project_result_summary", "targets", summary),
        ] {
            let page = read_json(&params, "ubs_build_read", action, &body)
                .await
                .expect("result page");
            let page = data(page).await;
            let first = json!([body[key][0]]);
            let mut expected = body;
            expected[key] = first;
            assert_eq!(page["data"], expected);
            assert_eq!(page["truncated"], true);
            assert!(page["next_cursor"].is_string());
        }
    }

    #[tokio::test]
    async fn wrapped_collection_counts_metadata_and_delimiters_against_data_budget() {
        let params = BTreeMap::new();
        let row = json!({"package": "example", "codes": ["succeeded"], "details": {}});
        let mut expected = json!({
            "cursor": "snapshot",
            "targets": [{"repository": "standard", "arch": "x86_64", "state": "published",
                "details": "", "dirty": false}],
            "rows": [row],
        });
        let base_size = serde_json::to_vec(&expected).expect("JSON").len();
        let padding = DATA_LIMIT - base_size;
        let details = "\0".repeat(padding / 6) + &"a".repeat(padding % 6);
        expected["targets"][0]["details"] = json!(details);

        let mut body = expected.clone();
        body["rows"] = Value::Array(vec![row; 100]);
        assert!(serde_json::to_vec(&body).expect("JSON").len() > RESPONSE_LIMIT);
        let read = async |body: &Value| {
            read_json(&params, "ubs_build_read", "get_project_results", body).await
        };
        let page = data(read(&body).await.expect("one item fits with its metadata")).await;
        assert_eq!(page["data"], expected);
        assert_eq!(page["truncated"], true);

        body["targets"][0]["details"] = json!(details + "a");
        assert_eq!(read(&body).await.err(), Some(StatusCode::PAYLOAD_TOO_LARGE));
    }

    #[tokio::test]
    async fn revisions_and_layer_diff_keep_upstream_pagination_metadata() {
        let params = BTreeMap::from([("page_limit".into(), "1".into())]);
        for (tool, action, key, mut body) in [
            (
                "ubs_source_read",
                "list_revisions",
                "items",
                json!({"items": [{"rev": 9}, {"rev": 8}], "next_before": 8}),
            ),
            (
                "ubs_yocto_read",
                "get_layer_diff",
                "changes",
                json!({"changes": [{"path": "a", "kind": "added"}, {"path": "b", "kind": "deleted"}],
                    "truncated": false}),
            ),
        ] {
            let response = read_json(&params, tool, action, &body)
                .await
                .expect("first page");
            body[key].as_array_mut().expect("collection").truncate(1);
            let page = data(response).await;
            assert_eq!(page["data"], body);
            assert_eq!(page["truncated"], true);
            assert!(page["next_cursor"].is_string());
        }
    }

    #[tokio::test]
    async fn unrelated_arrays_and_file_diff_objects_are_not_paged() {
        let params = BTreeMap::from([("page_limit".into(), "1".into())]);
        for (tool, action, body) in [
            (
                "ubs_instance_read",
                "get_worker_status",
                json!({"waiting": [{"arch": "x86_64", "count": 1}, {"arch": "aarch64", "count": 2}]}),
            ),
            (
                "ubs_yocto_read",
                "get_layer_diff",
                json!({"kind": "text", "patch": "@@ -1 +1 @@\n-old\n+new\n"}),
            ),
        ] {
            let response = read_json(&params, tool, action, &body)
                .await
                .expect("unpaged object");
            let page = data(response).await;
            assert_eq!(page["data"], body);
            assert_eq!(page["truncated"], false);
            assert!(page.get("next_cursor").is_none());
        }
    }
}
