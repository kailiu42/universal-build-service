mod adapters;
mod diag;
mod downloads;
mod egress;
mod ops;
mod pages;
mod source;
mod transport;
mod writes;
pub(crate) use writes::conditional;

use std::{
    collections::{BTreeMap, HashMap},
    num::NonZeroU32,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::Context;
use axum::{
    Json, Router,
    body::{Body, HttpBody as _, to_bytes},
    extract::Request,
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine as _};
use governor::clock::Clock as _;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use tower::ServiceExt as _;
use ubs_config::{components::McpConfig, sections::ApiOidcConfig};
use ubs_oidc::{TokenSource, Verifier, VerifierConfig};
use uuid::Uuid;

use crate::{
    app::{AppState, REQUEST_ID},
    auth::{AuthPolicy, Principal},
    authz::{Authz, Subject},
    middleware::audit::ClientIp,
    routes::instance::about_data,
};

use self::{ops::Adapter, transport::ListenerSettings};
pub(crate) use pages::PIN_HEADER;
pub use transport::McpListener;

type Params = BTreeMap<String, String>;

/// The request is a bounded MCP read and must use the pure backend paths.
#[derive(Clone, Copy, Default)]
pub(crate) struct PureRead;

#[derive(Clone, Copy)]
pub(crate) struct ConditionalWrite;

pub(crate) struct Mcp {
    listener: ListenerSettings,
    state: Arc<StateInner>,
}

struct StateInner {
    verifier: Verifier,
    audience: String,
    catalog: ops::Catalog,
    writes: writes::Catalog,
    write_limits: governor::DefaultKeyedRateLimiter<i64>,
    read_limits: governor::DefaultKeyedRateLimiter<(Mode, i64)>,
    diagnostic_limits: governor::DefaultKeyedRateLimiter<(Mode, i64)>,
    in_flight: Mutex<HashMap<(Mode, i64), u8>>,
}

impl StateInner {
    fn enter(self: &Arc<Self>, mode: Mode, subject: i64) -> Result<SubjectPermit, Response> {
        let key = (mode, subject);
        let mut in_flight = self.in_flight.lock().expect("MCP quota lock");
        let count = in_flight.entry(key).or_default();
        if *count == 4 {
            return Err(rate_limited(1));
        }
        *count += 1;
        Ok(SubjectPermit {
            state: Arc::clone(self),
            key,
        })
    }
}

struct SubjectPermit {
    state: Arc<StateInner>,
    key: (Mode, i64),
}

impl Drop for SubjectPermit {
    fn drop(&mut self) {
        let mut in_flight = self.state.in_flight.lock().expect("MCP quota lock");
        if let std::collections::hash_map::Entry::Occupied(mut entry) = in_flight.entry(self.key) {
            if *entry.get() == 1 {
                entry.remove();
            } else {
                *entry.get_mut() -= 1;
            }
        }
    }
}

#[derive(Clone)]
struct Dispatch {
    auth: Arc<StateInner>,
    app: AppState,
    business: Router,
}

impl Mcp {
    pub(crate) fn new(config: &McpConfig, oidc: &ApiOidcConfig) -> anyhow::Result<Self> {
        let audience = config.resource().to_owned();
        let verifier = Verifier::new(VerifierConfig {
            issuer: oidc.issuer.clone(),
            audiences: vec![audience.clone()],
            clock_skew: Duration::ZERO,
            jwks_cache_ttl: oidc.jwks_cache_ttl.as_std(),
            insecure_allow_http_issuer: oidc.insecure_allow_http_issuer,
            ca_file: oidc.ca_file.clone(),
            introspection: None,
        })
        .context("configure MCP OIDC verifier")?;
        Ok(Self {
            listener: ListenerSettings::from(config),
            state: Arc::new(StateInner {
                verifier,
                audience,
                catalog: ops::Catalog::load()?,
                writes: writes::Catalog::load()?,
                write_limits: writes::rate_limits(),
                read_limits: governor::RateLimiter::keyed(governor::Quota::per_minute(
                    NonZeroU32::new(120).expect("nonzero read quota"),
                )),
                diagnostic_limits: governor::RateLimiter::keyed(governor::Quota::per_minute(
                    NonZeroU32::new(10).expect("nonzero diagnostic quota"),
                )),
                in_flight: Mutex::new(HashMap::new()),
            }),
        })
    }

    pub(crate) async fn bind(&self, app: &AppState) -> anyhow::Result<McpListener> {
        let business = crate::routes::router()
            .merge(crate::ui::documented_business().split_for_parts().0)
            .merge(crate::routes::files::uploads())
            .merge(crate::routes::build::uploads())
            .merge(crate::ui::documented_uploads())
            .with_state(app.clone());
        let router = Router::new().fallback(egress::record).with_state(Dispatch {
            auth: Arc::clone(&self.state),
            app: app.clone(),
            business,
        });
        McpListener::bind(&self.listener, router).await
    }

    pub(crate) fn retain_recent(&self) {
        self.state.write_limits.retain_recent();
        self.state.read_limits.retain_recent();
        self.state.diagnostic_limits.retain_recent();
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Mode {
    Rw,
    Ro,
}

#[derive(Clone, Copy)]
enum Read<'a> {
    Principal,
    About,
    Business(&'a ops::ReadOp),
}

#[derive(Serialize)]
struct PrincipalBody {
    subject_id: i64,
    admin: bool,
}

#[derive(Serialize)]
struct AboutBody {
    title: String,
    description: String,
    revision: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    commit: Option<String>,
}

struct Identity {
    principal: Principal,
    subject: Subject,
    body: PrincipalBody,
}

impl Identity {
    fn is_login(&self, login: Option<&str>) -> bool {
        matches!(&self.principal, Principal::User { login: own, .. } if login == Some(own.as_str()))
    }
}

fn read_route<'a>(catalog: &'a ops::Catalog, path: &str) -> Option<(Mode, Read<'a>)> {
    let (mode, path) = path.strip_prefix("/internal/mcp/v1/")?.split_once('/')?;
    let mode = match mode {
        "rw" => Mode::Rw,
        "ro" => Mode::Ro,
        _ => return None,
    };
    let operation = match path {
        "principal" => Read::Principal,
        "instance/about" => Read::About,
        _ => {
            let (tool, action) = path.strip_prefix("read/")?.split_once('/')?;
            Read::Business(catalog.get(tool, action)?)
        }
    };
    Some((mode, operation))
}

fn write_route(catalog: &writes::Catalog, path: &str) -> Option<writes::WriteOp> {
    let (tool, action) = path
        .strip_prefix("/internal/mcp/v1/rw/write/")?
        .split_once('/')?;
    catalog.get(tool, action)
}

fn hidden_tool() -> Response {
    (StatusCode::FORBIDDEN, [("x-ubs-mcp-tool-hidden", "1")]).into_response()
}

fn rate_limited(seconds: u64) -> Response {
    (
        StatusCode::TOO_MANY_REQUESTS,
        [
            (header::RETRY_AFTER, HeaderValue::from(seconds)),
            (
                axum::http::HeaderName::from_static("x-ubs-mcp-rate-limited"),
                HeaderValue::from_static("1"),
            ),
        ],
    )
        .into_response()
}

async fn dispatch(state: Dispatch, request: Request) -> Response {
    let path = request.uri().path();
    if request.method() == Method::POST
        && let Some(operation) = write_route(&state.auth.writes, path)
    {
        return crate::ui::no_store(writes::dispatch(&state, operation, request).await);
    }
    let operation = if request.method() == Method::GET {
        read_route(&state.auth.catalog, path)
    } else {
        None
    };
    let Some((mode, operation)) = operation else {
        return crate::ui::no_store(StatusCode::NOT_FOUND.into_response());
    };
    let start = std::time::Instant::now();
    let (trace_id, result) = match trace_id(request.headers()) {
        Ok(id) => (id.unwrap_or_else(Uuid::new_v4), Ok(request)),
        Err(()) => (Uuid::new_v4(), Err(StatusCode::BAD_REQUEST)),
    };
    let mut subject_id = None;
    let mut object_digest = None;
    let result = async {
        let request = result?;
        let (parts, body) = request.into_parts();
        let identity = read(&state, &parts, body).await?;
        subject_id = Some(identity.body.subject_id);
        let diagnostic = matches!(operation, Read::Business(op) if matches!(op.adapter, Some(Adapter::Diagnostic(_))));
        if diagnostic && !identity.body.admin {
            return Ok(hidden_tool());
        }
        let _permit = match state.auth.enter(mode, identity.body.subject_id) {
            Ok(permit) => permit,
            Err(response) => return Ok(response),
        };
        let quota = if diagnostic { &state.auth.diagnostic_limits } else { &state.auth.read_limits };
        if let Err(limit) = quota.check_key(&(mode, identity.body.subject_id)) {
            let seconds = limit.wait_time_from(quota.clock().now());
            let seconds = seconds.as_secs() + u64::from(seconds.subsec_nanos() != 0);
            return Ok(rate_limited(seconds.max(1)));
        }
        if let Read::Business(op) = operation {
            let params = op.params(parts.uri.query())?;
            if tracing::enabled!(tracing::Level::INFO) {
                object_digest = read_object_digest(&params);
            }
            if let Err(error) = state.app.limits.check(Some(&identity.principal), None) {
                let response = error.into_response();
                let mut limited = response.status().into_response();
                if let Some(retry) = response.headers().get(header::RETRY_AFTER) {
                    limited
                        .headers_mut()
                        .insert(header::RETRY_AFTER, retry.clone());
                }
                return Ok(limited);
            }
            let read = pages::ReadRequest {
                tool: op.tool,
                action: op.action,
                params: &params,
                trace: trace_id,
            };
            if let Some(Adapter::Diagnostic(adapter)) = op.adapter {
                let params = &params;
                let app = &state.app;
                return pages::execute_native(
                    read,
                    |limit, boundary| async move {
                        diag::fetch(
                            app,
                            &identity.subject,
                            adapter,
                            params,
                            limit,
                            boundary.as_deref(),
                            &trace_id.to_string(),
                        )
                        .await
                    },
                )
                .await;
            }
            return pages::execute(read, op.profile, |fetch| {
                fetch_business(&state, op, &identity, &params, trace_id, fetch)
            })
            .await;
        }
        if parts.uri.query().is_some() {
            return Err(StatusCode::BAD_REQUEST);
        }
        Ok(match operation {
            Read::Principal => Json(identity.body).into_response(),
            Read::About => about(),
            Read::Business(_) => return Err(StatusCode::BAD_REQUEST),
        })
    }
    .await;
    let mut response = match result {
        Ok(response) => response,
        Err(status) => status.into_response(),
    };
    let (tool, action) = match operation {
        Read::Principal => ("ubs_instance_read", "current_principal"),
        Read::About => ("ubs_instance_read", "about"),
        Read::Business(op) => (op.tool, op.action),
    };
    tracing::info!(
        %trace_id, ?mode, tool, action, subject_id,
        object = object_digest.as_deref(),
        status = response.status().as_u16(),
        bytes = response.body().size_hint().exact(),
        elapsed_ms = start.elapsed().as_millis(),
        "MCP internal read"
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn read_object_digest(params: &Params) -> Option<String> {
    let mut hasher = None;
    for key in [
        "project",
        "package",
        "repository",
        "arch",
        "file",
        "login",
        "job_id",
    ] {
        if let Some(value) = params.get(key) {
            let hash = hasher.get_or_insert_with(Sha256::new);
            hash.update(key);
            hash.update((value.len() as u64).to_be_bytes());
            hash.update(value);
        }
    }
    hasher.map(|hash| BASE64_URL_SAFE_NO_PAD.encode(hash.finalize()))
}

async fn fetch_business(
    state: &Dispatch,
    op: &ops::ReadOp,
    identity: &Identity,
    params: &Params,
    trace_id: Uuid,
    fetch: pages::Fetch,
) -> Result<Response, StatusCode> {
    if op.tool == "ubs_token_read" && !identity.is_login(params.get("login").map(String::as_str)) {
        return Err(StatusCode::FORBIDDEN);
    }
    if let Some(adapter) = op.adapter {
        return match adapter {
            Adapter::About => Ok(about()),
            Adapter::CurrentPrincipal => Ok(Json(&identity.body).into_response()),
            Adapter::Diagnostic(_) => Err(StatusCode::INTERNAL_SERVER_ERROR),
            Adapter::Source(adapter) => {
                source::execute(&state.app, adapter, &identity.subject, params, fetch).await
            }
            Adapter::Backend(adapter) => {
                adapters::execute(
                    &state.app,
                    adapter,
                    identity.principal.clone(),
                    identity.subject.clone(),
                    params,
                )
                .await
            }
        };
    }
    let mut request = Request::new(Body::empty());
    *request.uri_mut() = op.uri(params)?;
    request.headers_mut().insert(
        REQUEST_ID,
        HeaderValue::from_str(&trace_id.to_string())
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
    );
    for (header, value) in [
        (header::RANGE, fetch.range),
        (header::IF_MATCH, fetch.if_match),
    ] {
        if let Some(value) = value {
            request.headers_mut().insert(
                header,
                HeaderValue::from_str(&value).map_err(|_| StatusCode::BAD_REQUEST)?,
            );
        }
    }
    request.extensions_mut().insert(identity.principal.clone());
    request.extensions_mut().insert(identity.subject.clone());
    request.extensions_mut().insert(ClientIp(None));
    request.extensions_mut().insert(AuthPolicy::Authenticated);
    request.extensions_mut().insert(PureRead);
    match Authz::uncached_read(state.business.clone().oneshot(request)).await {
        Ok(response) => Ok(response),
        Err(never) => match never {},
    }
}

fn about() -> Response {
    let about = about_data();
    Json(AboutBody {
        title: about.title,
        description: about.description,
        revision: about.revision,
        commit: about.commit,
    })
    .into_response()
}

async fn read(
    state: &Dispatch,
    parts: &axum::http::request::Parts,
    body: Body,
) -> Result<Identity, StatusCode> {
    if parts.uri.scheme().is_some()
        || parts.uri.authority().is_some()
        || !valid_headers(&parts.headers)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    // No request body or auxiliary credentials are part of this API.
    to_bytes(body, 0)
        .await
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    authenticate(state, &parts.headers).await
}

async fn authenticate(state: &Dispatch, headers: &HeaderMap) -> Result<Identity, StatusCode> {
    let compact = bearer(headers).ok_or(StatusCode::UNAUTHORIZED)?;
    let token = state.auth.verifier.verify(compact).await.map_err(|error| {
        if error.is_unavailable() {
            StatusCode::SERVICE_UNAVAILABLE
        } else {
            StatusCode::UNAUTHORIZED
        }
    })?;
    if token.source != TokenSource::Jwt
        || !matches!(token.audiences.as_slice(), [audience] if audience == &state.auth.audience)
        || !access_type(compact, &token.claims)
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let mut principal = state
        .app
        .bearer
        .identity
        .resolve_existing(token)
        .await
        .map_err(identity_status)?;
    let subject = state
        .app
        .authz
        .subject_uncached(&principal)
        .await
        .map_err(identity_status)?;
    let Principal::User {
        user_id,
        global_roles,
        ..
    } = &mut principal
    else {
        return Err(StatusCode::FORBIDDEN);
    };
    global_roles.extend_from_slice(subject.global_roles());
    let body = PrincipalBody {
        subject_id: *user_id,
        admin: subject.is_admin(),
    };
    Ok(Identity {
        principal,
        body,
        subject,
    })
}

fn identity_status(error: crate::error::ApiError) -> StatusCode {
    match error.status() {
        StatusCode::FORBIDDEN => StatusCode::FORBIDDEN,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}

fn valid_headers(headers: &HeaderMap) -> bool {
    headers.keys().all(|name| match name.as_str() {
        "authorization" | "x-request-id" | "host" | "accept" | "accept-encoding" | "user-agent"
        | "connection" => true,
        "content-length" => {
            let mut values = headers.get_all(name).iter();
            values.next().is_some_and(|value| value == "0") && values.next().is_none()
        }
        _ => false,
    })
}

fn trace_id(headers: &HeaderMap) -> Result<Option<Uuid>, ()> {
    let mut values = headers.get_all(&REQUEST_ID).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    let raw = value.as_bytes();
    if raw.len() != 36 || values.next().is_some() {
        return Err(());
    }
    Uuid::try_parse_ascii(raw).map(Some).map_err(|_| ())
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let (scheme, compact) = values.next()?.to_str().ok()?.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") || values.next().is_some() {
        return None;
    }
    let compact = compact.trim_start_matches(' ');
    let mut segments = compact.split('.');
    let valid = (&mut segments).take(3).filter(|part| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    });
    (valid.count() == 3 && segments.next().is_none()).then_some(compact)
}

fn access_type(verified_compact: &str, claims: &Value) -> bool {
    // The compact token has already passed signature and claims verification. Its
    // protected header can identify RFC 9068 tokens; Keycloak uses JWT/Bearer.
    let Some(header) = verified_compact
        .split_once('.')
        .and_then(|(part, _)| BASE64_URL_SAFE_NO_PAD.decode(part).ok())
        .and_then(|encoded| serde_json::from_slice::<Value>(&encoded).ok())
    else {
        return false;
    };
    let mut access = false;
    for (value, access_markers, neutral) in [
        (
            header.get("typ"),
            &["at+jwt", "application/at+jwt"][..],
            Some("JWT"),
        ),
        (claims.get("typ"), &["Bearer"][..], None),
        (claims.get("token_use"), &["access"][..], None),
    ] {
        if let Some(value) = value {
            let Some(value) = value.as_str() else {
                return false;
            };
            if access_markers
                .iter()
                .any(|marker| value.eq_ignore_ascii_case(marker))
            {
                access = true;
            } else if !neutral.is_some_and(|marker| value.eq_ignore_ascii_case(marker)) {
                return false;
            }
        }
    }
    access
}
