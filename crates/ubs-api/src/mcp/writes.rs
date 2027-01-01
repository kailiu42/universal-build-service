mod archive;
mod build;
pub(crate) mod conditional;
mod key;
mod source;
mod upload;

use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU32,
    time::{Duration, Instant},
};

use anyhow::{Context, ensure};
use axum::{
    Json,
    body::{Body, to_bytes},
    extract::Request,
    http::{Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use base64::prelude::{BASE64_STANDARD, Engine as _};
use governor::{DefaultKeyedRateLimiter, Quota, RateLimiter, clock::Clock};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt as _;
use url::form_urlencoded;
use uuid::Uuid;

use super::{ConditionalWrite, Dispatch, Identity, Mode, authenticate, ops, pages, trace_id};
use crate::{
    app::REQUEST_ID,
    auth::AuthPolicy,
    authz::Authz,
    error::{ApiError, CurrentValidator, ERROR_CODE, ErrorCode},
    middleware::audit::ClientIp,
};

const MANIFEST: &str = include_str!("../../../ubs-mcp/contracts/v1/writes.tsv");
const REQUEST_MAX: usize = 96 * 1024;
const BODY_MAX: usize = 64 * 1024;
const API_BUDGET: Duration = Duration::from_secs(60);

#[derive(Clone, Copy)]
struct Outcome(&'static str);

pub(super) struct Catalog(Vec<WriteOp>);

#[derive(Clone, Copy)]
pub(super) struct WriteOp {
    tool: &'static str,
    action: &'static str,
    kind: &'static str,
    condition: &'static str,
    body: &'static str,
    target: &'static str,
    query: &'static str,
}

impl Catalog {
    pub(super) fn load() -> anyhow::Result<Self> {
        let mut seen = BTreeSet::new();
        let mut entries = Vec::new();
        for line in MANIFEST
            .lines()
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
        {
            let [tool, action, kind, condition, body, target, query] = line
                .split('\t')
                .collect::<Vec<_>>()
                .try_into()
                .ok()
                .context("MCP write columns")?;
            ensure!(
                seen.insert((tool, action))
                    && target.starts_with('/')
                    && matches!(
                        kind,
                        "create" | "replace" | "delete" | "command" | "upload" | "evaluate"
                    )
                    && matches!(
                        condition,
                        "if_match" | "if_match_or_absent" | "base_rev" | "none"
                    )
                    && matches!(body, "none" | "xml" | "json" | "text" | "file")
                    && (kind == "upload") == (body == "file"),
                "invalid MCP write {tool}/{action}"
            );
            entries.push(WriteOp {
                tool,
                action,
                kind,
                condition,
                body,
                target,
                query,
            });
        }
        Ok(Self(entries))
    }

    pub(super) fn get(&self, tool: &str, action: &str) -> Option<WriteOp> {
        self.0
            .iter()
            .find(|op| op.tool == tool && op.action == action)
            .copied()
    }
}

impl WriteOp {
    fn admin_only(&self) -> bool {
        matches!(self.tool, "ubs_instance_write" | "ubs_scm_admin_write")
    }

    fn paths(&self) -> impl Iterator<Item = &str> {
        self.path().split('/').filter_map(placeholder)
    }

    fn queries(&self) -> impl Iterator<Item = &str> {
        self.query.split(',').filter(|value| *value != "-")
    }

    fn path(&self) -> &str {
        self.target
            .split_once('?')
            .map_or(self.target, |(path, _)| path)
    }
}

fn placeholder(part: &str) -> Option<&str> {
    part.strip_prefix('{')?.strip_suffix('}')
}

fn field(value: &str) -> &str {
    value.strip_suffix("[]").unwrap_or(value)
}

pub(super) struct WriteCall<'a> {
    op: &'a WriteOp,
    params: BTreeMap<String, String>,
    if_match: Option<String>,
    body: Option<String>,
    body_base64: Option<Vec<u8>>,
}

impl<'a> WriteCall<'a> {
    fn parse(op: &'a WriteOp, args: Map<String, Value>) -> Result<Self, ApiError> {
        let mut call = Self {
            op,
            params: BTreeMap::new(),
            if_match: None,
            body: None,
            body_base64: None,
        };
        for (name, value) in args {
            match name.as_str() {
                "action" if value.as_str() == Some(op.action) => {}
                "if_match" if op.condition != "none" => {
                    let value = string(value, 256)?;
                    if !strong_etag(&value) {
                        return Err(invalid());
                    }
                    call.if_match = Some(value);
                }
                "body_base64" if op.body == "file" => {
                    let encoded = string(value, BODY_MAX)?;
                    call.body_base64 =
                        Some(BASE64_STANDARD.decode(encoded).map_err(|_| invalid())?);
                }
                "body" if op.body != "none" => call.body = Some(string(value, BODY_MAX)?),
                name if op.paths().any(|key| key == name) => {
                    let value = selector(value)?;
                    ops::push_segment(&mut String::new(), name, &value).map_err(|_| invalid())?;
                    call.params.insert(name.into(), value);
                }
                name if op.queries().any(|key| field(key) == name) => {
                    let value = if op
                        .queries()
                        .any(|key| key.ends_with("[]") && field(key) == name)
                    {
                        let Value::Array(values) = value else {
                            return Err(invalid());
                        };
                        if values.len() > 100 {
                            return Err(invalid());
                        }
                        let values = values
                            .into_iter()
                            .map(selector)
                            .collect::<Result<Vec<_>, _>>()?;
                        serde_json::to_string(&values).map_err(ApiError::internal)?
                    } else {
                        selector(value)?
                    };
                    call.params.insert(name.into(), value);
                }
                _ => return Err(invalid()),
            }
        }
        if op.paths().any(|key| !call.params.contains_key(key))
            || match op.body {
                "none" => false,
                "file" => call.body.is_some() == call.body_base64.is_some(),
                _ => call.body.is_none(),
            }
        {
            return Err(invalid());
        }
        if op.condition != "none" {
            call.condition()?;
        }
        Ok(call)
    }

    fn take_file(&mut self) -> Result<axum::body::Bytes, ApiError> {
        self.body_base64
            .take()
            .map(axum::body::Bytes::from)
            .or_else(|| self.body.take().map(axum::body::Bytes::from))
            .ok_or_else(invalid)
    }

    fn param(&self, key: &str) -> Result<&str, ApiError> {
        self.params.get(key).map(String::as_str).ok_or_else(invalid)
    }

    fn condition(&self) -> Result<&str, ApiError> {
        self.if_match.as_deref().ok_or_else(|| {
            ApiError::new(
                StatusCode::PRECONDITION_REQUIRED,
                "precondition_required",
                "if_match is required",
            )
        })
    }

    fn uri(&self) -> Result<Uri, ApiError> {
        let mut path = String::new();
        for part in self.op.path()[1..].split('/') {
            path.push('/');
            if let Some(name) = placeholder(part) {
                ops::push_segment(&mut path, name, self.param(name)?).map_err(|_| invalid())?;
            } else {
                path.push_str(part);
            }
        }
        let mut query = form_urlencoded::Serializer::new(String::new());
        if let Some((name, value)) = self
            .op
            .target
            .split_once('?')
            .and_then(|(_, fixed)| fixed.split_once('='))
        {
            query.append_pair(name, value);
        }
        for key in self.op.queries() {
            let name = field(key);
            if self.op.paths().any(|key| key == name) {
                continue;
            }
            if let Some(value) = self.params.get(name) {
                if key.ends_with("[]") {
                    for value in
                        serde_json::from_str::<Vec<String>>(value).map_err(|_| invalid())?
                    {
                        query.append_pair(name, &value);
                    }
                } else {
                    query.append_pair(name, value);
                }
            }
        }
        let query = query.finish();
        if !query.is_empty() {
            path.push('?');
            path.push_str(&query);
        }
        path.parse().map_err(|_| invalid())
    }
}

fn invalid() -> ApiError {
    ApiError::new(
        StatusCode::BAD_REQUEST,
        "invalid_params",
        "Invalid write arguments",
    )
}

fn string(value: Value, max: usize) -> Result<String, ApiError> {
    match value {
        Value::String(text) if text.len() <= max && !text.contains('\0') => Ok(text),
        _ => Err(invalid()),
    }
}

fn strong_etag(value: &str) -> bool {
    value
        .strip_prefix('"')
        .and_then(|tag| tag.strip_suffix('"'))
        .is_some_and(|tag| tag.bytes().all(|b| matches!(b, b'!' | b'#'..=b'~')))
}

fn selector(value: Value) -> Result<String, ApiError> {
    let value = string(value, 4096)?;
    if value.chars().any(char::is_control) {
        return Err(invalid());
    }
    Ok(value)
}

pub(super) fn rate_limits() -> DefaultKeyedRateLimiter<i64> {
    RateLimiter::keyed(Quota::per_minute(
        NonZeroU32::new(20).expect("nonzero quota"),
    ))
}

/// Admitted writes continue even if the caller disconnects or stops waiting.
/// The task owns the audit record; the budget only limits the wait.
pub(super) async fn dispatch(state: &Dispatch, op: WriteOp, request: Request) -> Response {
    let started = Instant::now();
    let trace = match trace_id(request.headers()) {
        Ok(id) => id.unwrap_or_else(Uuid::new_v4),
        Err(()) => {
            let trace = Uuid::new_v4();
            let response = write_error(invalid(), trace);
            record(&response, trace, op, None, started);
            return response;
        }
    };
    let (identity, body) = match admit(state, request).await {
        Ok(admitted) => admitted,
        Err(error) => {
            let response = write_error(error, trace);
            record(&response, trace, op, None, started);
            return response;
        }
    };
    let subject_id = identity.body.subject_id;
    if op.admin_only() && !identity.body.admin {
        let response = super::hidden_tool();
        record(&response, trace, op, Some(subject_id), started);
        return response;
    }
    let permit = match state.auth.enter(Mode::Rw, subject_id) {
        Ok(permit) => permit,
        Err(response) => {
            record(&response, trace, op, Some(subject_id), started);
            return response;
        }
    };
    let limits = &state.auth.write_limits;
    if let Err(wait) = limits.check_key(&subject_id) {
        let wait = wait.wait_time_from(limits.clock().now());
        let seconds = wait.as_secs() + u64::from(wait.subsec_nanos() != 0);
        let response = super::rate_limited(seconds.max(1));
        record(&response, trace, op, Some(subject_id), started);
        return response;
    }
    let Ok(args) = serde_json::from_slice(&body) else {
        let response = write_error(invalid(), trace);
        record(&response, trace, op, Some(subject_id), started);
        return response;
    };
    let state = state.clone();
    // Capture the guard even if the task is cancelled before its first poll.
    let audit = WriteRecord {
        trace,
        op,
        subject_id,
        bytes: body.len(),
        target_digest: None,
        started,
        armed: true,
    };
    let work = tokio::spawn(async move {
        let _permit = permit;
        let mut audit = audit;
        let response = Authz::uncached_read(async {
            let result = async {
                let call = WriteCall::parse(&op, args)?;
                if tracing::enabled!(tracing::Level::INFO) && op.paths().next().is_some() {
                    let mut target = Sha256::new();
                    for key in op.paths() {
                        target.update(call.param(key)?.as_bytes());
                        target.update([0]);
                    }
                    audit.target_digest = Some(target.finalize().into());
                }
                execute(&state, &identity, call, trace).await
            }
            .await;
            match result {
                Ok(response) => bounded_response(response, trace).await,
                Err(error) => write_error(error, trace),
            }
        })
        .await;
        audit.finish(&response);
        response
    });
    wait_for_write(work, trace).await
}

async fn wait_for_write(work: tokio::task::JoinHandle<Response>, trace: Uuid) -> Response {
    match tokio::time::timeout(API_BUDGET, work).await {
        Ok(Ok(response)) => response,
        Ok(Err(_)) => {
            tracing::error!(trace_id = %trace, "MCP internal write task failed");
            envelope(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"code":"outcome_unknown","outcome":"unknown"}),
                None,
                false,
                trace,
            )
        }
        Err(_) => {
            tracing::warn!(trace_id = %trace, "MCP internal write detached");
            envelope(
                StatusCode::GATEWAY_TIMEOUT,
                json!({"code":"timeout","outcome":"unknown"}),
                None,
                false,
                trace,
            )
        }
    }
}

struct WriteRecord {
    trace: Uuid,
    op: WriteOp,
    subject_id: i64,
    bytes: usize,
    target_digest: Option<[u8; 32]>,
    started: Instant,
    armed: bool,
}

impl WriteRecord {
    fn finish(mut self, response: &Response) {
        self.armed = false;
        record_fields(
            response.status(),
            outcome(response),
            self.trace,
            self.op,
            Some(&self),
            self.started,
        );
    }
}

impl Drop for WriteRecord {
    fn drop(&mut self) {
        if self.armed {
            record_fields(
                StatusCode::INTERNAL_SERVER_ERROR,
                "unknown",
                self.trace,
                self.op,
                Some(self),
                self.started,
            );
        }
    }
}

fn record(
    response: &Response,
    trace: Uuid,
    op: WriteOp,
    subject_id: Option<i64>,
    started: Instant,
) {
    tracing::info!(
        trace_id = %trace, mode = "rw", tool = op.tool, action = op.action, subject_id,
        status = response.status().as_u16(), outcome = outcome(response),
        authorization = authorization(response.status()),
        elapsed_ms = started.elapsed().as_millis(), "MCP internal write"
    );
}

fn outcome(response: &Response) -> &'static str {
    response.extensions().get::<Outcome>().map_or_else(
        || {
            if response.status().is_success() {
                "succeeded"
            } else {
                "failed"
            }
        },
        |outcome| outcome.0,
    )
}

fn authorization(status: StatusCode) -> &'static str {
    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => "denied",
        status if status.is_success() => "allowed",
        _ => "undetermined",
    }
}

fn record_fields(
    status: StatusCode,
    outcome: &'static str,
    trace: Uuid,
    op: WriteOp,
    write: Option<&WriteRecord>,
    started: Instant,
) {
    tracing::info!(
        trace_id = %trace, mode = "rw", tool = op.tool, action = op.action,
        subject_id = write.map(|write| write.subject_id),
        bytes = write.map(|write| write.bytes),
        target_digest = ?write.and_then(|write| write.target_digest),
        status = status.as_u16(), outcome, authorization = authorization(status),
        elapsed_ms = started.elapsed().as_millis(),
        "MCP internal write"
    );
}

async fn admit(
    state: &Dispatch,
    request: Request,
) -> Result<(Identity, axum::body::Bytes), ApiError> {
    let (parts, body) = request.into_parts();
    if parts.uri.scheme().is_some()
        || parts.uri.authority().is_some()
        || parts.uri.query().is_some()
        || !parts.headers.keys().all(|name| {
            matches!(
                name.as_str(),
                "authorization"
                    | "x-request-id"
                    | "host"
                    | "accept"
                    | "accept-encoding"
                    | "user-agent"
                    | "connection"
                    | "content-type"
                    | "content-length"
            )
        })
        || parts
            .headers
            .get(header::CONTENT_TYPE)
            .is_none_or(|value| value != "application/json")
    {
        return Err(invalid());
    }
    let identity = authenticate(state, &parts.headers)
        .await
        .map_err(|status| ApiError::new(status, "not_authorized", "Write authorization failed"))?;
    let body = tokio::time::timeout(Duration::from_secs(2), to_bytes(body, REQUEST_MAX))
        .await
        .map_err(|_| invalid())?
        .map_err(|_| ApiError::body_too_large())?;
    Ok((identity, body))
}

async fn execute(
    state: &Dispatch,
    identity: &Identity,
    call: WriteCall<'_>,
    trace: Uuid,
) -> Result<Response, ApiError> {
    if call.op.tool == "ubs_token_write" && !identity.is_login(Some(call.param("login")?)) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "change_userinfo_no_permission",
            "Only the token owner can manage this token",
        ));
    }
    match (call.op.tool, call.op.action) {
        ("ubs_project_write", "delete_project" | "delete_package" | "delete_empty_project") => {
            archive::execute(state, identity, call, trace).await
        }
        ("ubs_build_write" | "ubs_build_evaluate", _) => {
            build::execute(state, identity, call, trace).await
        }
        ("ubs_key_write", _) => key::execute(state, identity, &call).await,
        ("ubs_artifact_write", _) => upload::execute(state, identity, call).await,
        ("ubs_source_write" | "ubs_service_write", _) => {
            source::execute(state, identity, call).await
        }
        (_, _) if conditional::handles(call.op.action) => {
            conditional::execute(state, identity, call, trace).await
        }
        _ => {
            let method = match call.op.kind {
                "create" | "command" => Method::POST,
                "replace" => Method::PUT,
                "delete" => Method::DELETE,
                _ => return Err(invalid()),
            };
            let uri = call.uri()?;
            let (body, mime) = if matches!(
                call.op.action,
                "put_project_meta" | "put_package_meta" | "put_prjconf"
            ) {
                let edit = json!({"content":call.body, "comment":call.params.get("comment")});
                (
                    Body::from(serde_json::to_vec(&edit).map_err(ApiError::internal)?),
                    Some("application/json"),
                )
            } else {
                let mime = match call.op.body {
                    "json" => Some("application/json"),
                    "xml" => Some("application/xml"),
                    "text" => Some("text/plain"),
                    _ => None,
                };
                (call.body.map_or_else(Body::empty, Body::from), mime)
            };
            proxy(
                state,
                identity,
                method,
                uri,
                body,
                mime,
                call.if_match.as_deref(),
                trace,
            )
            .await
        }
    }
}

#[expect(clippy::too_many_arguments, reason = "explicit trusted proxy inputs")]
async fn proxy(
    state: &Dispatch,
    identity: &Identity,
    method: Method,
    uri: Uri,
    body: Body,
    mime: Option<&str>,
    condition: Option<&str>,
    trace: Uuid,
) -> Result<Response, ApiError> {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header(REQUEST_ID, trace.to_string());
    if let Some(mime) = mime {
        request = request.header(header::CONTENT_TYPE, mime);
    }
    if let Some(condition) = condition {
        request = request.header(header::IF_MATCH, condition);
    }
    let mut request = request.body(body).map_err(|_| invalid())?;
    request.extensions_mut().insert(identity.principal.clone());
    request.extensions_mut().insert(identity.subject.uncached());
    request.extensions_mut().insert(ClientIp(None));
    request.extensions_mut().insert(AuthPolicy::Authenticated);
    if condition.is_some() {
        request.extensions_mut().insert(ConditionalWrite);
    }
    match state.business.clone().oneshot(request).await {
        Ok(response) => Ok(response),
        Err(never) => match never {},
    }
}

async fn bounded_response(response: Response, trace: Uuid) -> Response {
    let (parts, body) = response.into_parts();
    if parts.status == StatusCode::NO_CONTENT {
        return envelope(
            StatusCode::OK,
            json!({"outcome":"committed"}),
            parts
                .headers
                .get(header::ETAG)
                .and_then(|tag| tag.to_str().ok()),
            false,
            trace,
        );
    }
    let validator = parts.headers.get(header::ETAG).or_else(|| {
        parts
            .extensions
            .get::<CurrentValidator>()
            .map(|etag| &etag.0)
    });
    let revision = validator.and_then(|value| value.to_str().ok());
    let mime = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let mut truncated = false;
    let mut data = json!({});
    if !parts.status.is_success() {
        let code = parts
            .extensions
            .get::<ErrorCode>()
            .map(|code| code.0.as_ref())
            .or_else(|| {
                parts
                    .headers
                    .get(ERROR_CODE)
                    .and_then(|code| code.to_str().ok())
            });
        if let Some(code) = code {
            data = json!({"code":code});
        } else if mime.contains("json") {
            let parsed = to_bytes(body, BODY_MAX)
                .await
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
            let code = parsed
                .as_ref()
                .and_then(|value| value.get("code"))
                .and_then(Value::as_str)
                .unwrap_or("write_failed");
            data = json!({"code":code});
        } else {
            data = json!({"code":"write_failed"});
        }
    } else if mime.contains("json") {
        match to_bytes(body, BODY_MAX)
            .await
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        {
            Some(mut value) => {
                if let Some(object) = value.as_object_mut() {
                    object.remove("content");
                }
                data = value;
            }
            None => truncated = true,
        }
    } else if mime.contains("xml") {
        if let Ok(bytes) = to_bytes(body, BODY_MAX).await
            && let Ok(text) = std::str::from_utf8(&bytes)
        {
            if let Ok(end) = pages::text_prefix(text, 16 * 1024) {
                data = json!({"text":&text[..end]});
                truncated = end != text.len();
            }
        } else {
            truncated = true;
        }
    }
    let mut result = envelope(parts.status, data, revision, truncated, trace);
    if let Some(value) = parts.headers.get(header::RETRY_AFTER) {
        result
            .headers_mut()
            .insert(header::RETRY_AFTER, value.clone());
    }
    if parts.status == StatusCode::PRECONDITION_FAILED
        && let Some(value) = validator
    {
        result.headers_mut().insert(header::ETAG, value.clone());
    }
    result
}

fn write_error(error: ApiError, trace: Uuid) -> Response {
    let status = error.status();
    let data = json!({"code":error.code()});
    let problem = error.into_problem();
    let validator = problem.headers().get(header::ETAG).or_else(|| {
        problem
            .extensions()
            .get::<CurrentValidator>()
            .map(|tag| &tag.0)
    });
    let revision = validator.and_then(|value| value.to_str().ok());
    let mut response = envelope(status, data, revision, false, trace);
    if let Some(value) = problem.headers().get(header::RETRY_AFTER) {
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, value.clone());
    }
    if let Some(value) = validator {
        response.headers_mut().insert(header::ETAG, value.clone());
    }
    response
}

fn envelope(
    status: StatusCode,
    mut data: Value,
    revision: Option<&str>,
    truncated: bool,
    trace: Uuid,
) -> Response {
    if status == StatusCode::PRECONDITION_FAILED
        && let Some(revision) = revision
    {
        data["current_revision"] = json!(revision);
    }
    let outcome = match data.get("outcome").and_then(Value::as_str) {
        Some("committed") => Some("committed"),
        Some("unknown") => Some("unknown"),
        _ => None,
    };
    let mut response = match pages::envelope(data, revision, None, truncated, trace) {
        Ok(mut response) => {
            *response.status_mut() = status;
            response
        }
        Err(_) => (
            status,
            Json(json!({"data":{},"truncated":true,"trace_id":trace.to_string()})),
        )
            .into_response(),
    };
    if let Some(outcome) = outcome {
        response.extensions_mut().insert(Outcome(outcome));
    }
    response
}

#[cfg(test)]
mod tests {
    use std::{
        io,
        sync::{Arc, Mutex},
    };

    use tokio::sync::oneshot;

    use super::*;

    #[derive(Clone, Default)]
    struct LogCapture(Arc<Mutex<Vec<u8>>>);

    impl io::Write for LogCapture {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .expect("audit buffer")
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn write_task_records_one_outcome_even_if_it_panics_after_timeout() {
        let capture = LogCapture::default();
        let logs = capture.clone();
        let _subscriber = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .json()
                .with_writer(move || logs.clone())
                .finish(),
        );
        let op = Catalog::load()
            .expect("write catalog")
            .get("ubs_source_write", "put_file")
            .expect("source write operation");
        let audit = |trace| WriteRecord {
            trace,
            op,
            subject_id: 7,
            bytes: 0,
            target_digest: None,
            started: Instant::now(),
            armed: true,
        };

        let success_trace = Uuid::new_v4();
        let record = audit(success_trace);
        let complete = tokio::spawn(async move {
            let response = envelope(
                StatusCode::OK,
                json!({"outcome":"committed"}),
                None,
                false,
                success_trace,
            );
            record.finish(&response);
            response
        });
        assert_eq!(wait_for_write(complete, success_trace).await.status(), 200);

        let panic_trace = Uuid::new_v4();
        let record = audit(panic_trace);
        let panicking = tokio::spawn(async move {
            let _record = record;
            panic!("sensitive panic payload");
        });
        let response = wait_for_write(panicking, panic_trace).await;
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            response.extensions().get::<Outcome>().map(|o| o.0),
            Some("unknown")
        );
        let bytes = to_bytes(response.into_body(), BODY_MAX)
            .await
            .expect("error body");
        let body: Value = serde_json::from_slice(&bytes).expect("error envelope");
        assert_eq!(
            body["data"],
            json!({"code":"outcome_unknown","outcome":"unknown"})
        );

        let detached_trace = Uuid::new_v4();
        let record = audit(detached_trace);
        let (resume, gate) = oneshot::channel();
        let (done, finished) = oneshot::channel::<()>();
        let detaching = tokio::spawn(async move {
            let _done = done;
            let _record = record;
            gate.await.expect("resume detached write");
            panic!("sensitive panic payload");
        });
        assert_eq!(
            wait_for_write(detaching, detached_trace).await.status(),
            StatusCode::GATEWAY_TIMEOUT,
        );
        resume.send(()).expect("detached write is still running");
        assert!(
            finished.await.is_err(),
            "wait for the panic to drop the audit guard"
        );

        let cancelled_trace = Uuid::new_v4();
        let record = audit(cancelled_trace);
        let cancelled = tokio::spawn(async move {
            let _record = record;
            std::future::pending::<Response>().await
        });
        cancelled.abort();
        assert_eq!(
            wait_for_write(cancelled, cancelled_trace).await.status(),
            StatusCode::INTERNAL_SERVER_ERROR,
        );

        let bytes = capture.0.lock().expect("audit buffer");
        let logs = std::str::from_utf8(&bytes).expect("UTF-8 logs");
        assert!(!logs.contains("sensitive panic payload"));
        let records: Vec<_> = logs
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).expect("JSON log")["fields"].clone())
            .filter(|fields| fields["message"] == "MCP internal write")
            .collect();
        for (trace, status, outcome) in [
            (success_trace, 200, "committed"),
            (panic_trace, 500, "unknown"),
            (detached_trace, 500, "unknown"),
            (cancelled_trace, 500, "unknown"),
        ] {
            let trace = trace.to_string();
            let mut matching = records.iter().filter(|fields| fields["trace_id"] == trace);
            let fields = matching.next().expect("audit record for trace");
            assert!(matching.next().is_none(), "duplicate audit for {trace}");
            assert_eq!(fields["status"], status);
            assert_eq!(fields["outcome"], outcome);
            assert_eq!(fields["tool"], "ubs_source_write");
            assert_eq!(fields["action"], "put_file");
            assert_eq!(fields["subject_id"], 7);
        }
    }
}
