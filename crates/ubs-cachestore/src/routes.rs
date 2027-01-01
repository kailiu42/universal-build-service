use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, FromRef, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use sqlx::PgPool;
use tokio::io::AsyncReadExt as _;
use tokio_util::io::ReaderStream;
use ubs_db::yocto::cache_commit::{self, CacheCommitError, CachePublishStage};
use ubs_filestore::{ObjectWriter, StoreError};
use ubs_storage_client::{
    cache::{CacheClass, CacheKey},
    routes::{
        CACHE_COMMIT_PATH, CACHE_FETCH_PATH, CACHE_INTERNAL_PATH, CACHE_OBJECT_PATH,
        CACHE_QUERY_PATH,
    },
    server::{
        auth::{
            ArtifactReadCaller, AuthError, CallerAuthenticator, FetchServiceCaller, ServiceCaller,
            WorkerCaller,
        },
        cache::{CacheCreate, CacheStaging, authorize_read, read_response},
        response::ApiError,
    },
};

use crate::{CacheObject, CacheStore, staged};

#[derive(Clone)]
pub(super) struct CacheState {
    store: CacheStore,
    pub(super) pool: PgPool,
    auth: CallerAuthenticator,
    max_object_bytes: u64,
}

impl FromRef<CacheState> for CallerAuthenticator {
    fn from_ref(state: &CacheState) -> Self {
        state.auth.clone()
    }
}

/// Mounts immutable object routes and structured, lease-fenced cache operations.
pub fn router(
    store: CacheStore,
    pool: PgPool,
    auth: CallerAuthenticator,
    max_object_bytes: u64,
) -> Router {
    Router::new()
        .route(CACHE_OBJECT_PATH, get(worker_read).put(worker_put))
        .route(CACHE_FETCH_PATH, put(fetch_put))
        .route(
            CACHE_INTERNAL_PATH,
            get(internal_read).head(internal_head).put(internal_put),
        )
        .route(CACHE_QUERY_PATH, post(staged::query))
        .route(
            CACHE_COMMIT_PATH,
            post(staged::commit).layer(DefaultBodyLimit::max(staged::MAX_DELTA_BYTES)),
        )
        .with_state(CacheState {
            store,
            pool,
            auth,
            max_object_bytes,
        })
}

fn expiry(caller: &WorkerCaller) -> Result<SystemTime, AuthError> {
    UNIX_EPOCH
        .checked_add(Duration::from_secs(caller.0.not_after()))
        .ok_or(AuthError::InvalidToken)
}

async fn worker_read(
    State(state): State<CacheState>,
    caller: WorkerCaller,
    key: CacheKey,
    method: Method,
) -> Result<Response, Response> {
    authorize_read(&caller, &key).map_err(IntoResponse::into_response)?;
    match key.class() {
        CacheClass::Plan | CacheClass::Attribution => {
            staged::authorize_artifact_read(&state.pool, &caller, &key).await?;
        }
        CacheClass::Download | CacheClass::Sstate => {}
    }
    let lease = expiry(&caller).map_err(IntoResponse::into_response)?;
    read(&state.store, &key, &method, Some(lease))
        .await
        .map_err(IntoResponse::into_response)
}

async fn internal_read(
    State(state): State<CacheState>,
    _: ArtifactReadCaller,
    key: CacheKey,
) -> Result<Response, Response> {
    if !matches!(key.class(), CacheClass::Plan | CacheClass::Attribution) {
        return Err(AuthError::Forbidden.into_response());
    }
    read(&state.store, &key, &Method::GET, None)
        .await
        .map_err(IntoResponse::into_response)
}

async fn internal_head(
    State(state): State<CacheState>,
    caller: ArtifactReadCaller,
    key: CacheKey,
) -> Result<Response, Response> {
    match key.class() {
        CacheClass::Plan | CacheClass::Attribution => {}
        CacheClass::Download if caller == ArtifactReadCaller::Service => {}
        _ => return Err(AuthError::Forbidden.into_response()),
    }
    let object = state
        .store
        .get_untouched(&key)
        .await
        .map_err(|error| store_error(error).into_response())?;
    Ok(read_response(&object.metadata, Body::empty()))
}

async fn read(
    store: &CacheStore,
    key: &CacheKey,
    method: &Method,
    lease: Option<SystemTime>,
) -> Result<Response, ApiError> {
    let object = store.get(key, lease).await.map_err(store_error)?;
    Ok(object_response(object, method))
}

fn object_response(object: CacheObject, method: &Method) -> Response {
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from_stream(ReaderStream::new(object.file.take(object.metadata.size)))
    };
    read_response(&object.metadata, body)
}

async fn worker_put(
    State(state): State<CacheState>,
    caller: WorkerCaller,
    key: CacheKey,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, Response> {
    let create = CacheCreate::worker(&caller, key, &headers, state.max_object_bytes)
        .map_err(IntoResponse::into_response)?;
    publish(state, &caller, CachePublishStage::Build, create, body).await
}

async fn fetch_put(
    State(state): State<CacheState>,
    caller: FetchServiceCaller,
    key: CacheKey,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, Response> {
    let create = CacheCreate::download(&caller, key, &headers, state.max_object_bytes)
        .map_err(IntoResponse::into_response)?;
    let caller = state
        .auth
        .cache_publish_caller(&headers)
        .map_err(IntoResponse::into_response)?;
    publish(state, &caller, CachePublishStage::Fetch, create, body).await
}

async fn internal_put(
    State(state): State<CacheState>,
    caller: ServiceCaller,
    key: CacheKey,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, Response> {
    let create = CacheCreate::artifact(&caller, key, &headers, state.max_object_bytes)
        .map_err(IntoResponse::into_response)?;
    let caller = state
        .auth
        .cache_publish_caller(&headers)
        .map_err(IntoResponse::into_response)?;
    publish(state, &caller, CachePublishStage::Plan, create, body).await
}

struct Staging(ObjectWriter);

impl CacheStaging for Staging {
    async fn write_chunk(&mut self, chunk: Bytes) -> Result<(), ApiError> {
        self.0.write_bytes(chunk).await.map_err(store_error)
    }
}

async fn publish(
    state: CacheState,
    caller: &WorkerCaller,
    phase: CachePublishStage,
    create: CacheCreate,
    body: Body,
) -> Result<Response, Response> {
    let CacheState { store, pool, .. } = state;
    let domain = create.key().domain();
    let lease = staged::authorize(caller, domain, true)?;
    let expires = expiry(caller).map_err(IntoResponse::into_response)?;
    let mut staging = Staging(
        store
            .stage()
            .await
            .map_err(|error| store_error(error).into_response())?,
    );
    let verified = create
        .verify_into(body, &mut staging)
        .await
        .map_err(IntoResponse::into_response)?;
    store
        .publish_with(staging.0, verified.into_key(), Some(expires), async move {
            if SystemTime::now() >= expires {
                return Err(PublishError::Expired);
            }
            let mut tx = pool
                .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED READ WRITE")
                .await?;
            let lease_deadline: SystemTime =
                cache_commit::authorize_cache_publish(&mut tx, lease, domain, phase)
                    .await?
                    .into();
            Ok(move || {
                let now = SystemTime::now();
                if now >= expires {
                    return Err(PublishError::Expired);
                }
                if now >= lease_deadline {
                    return Err(CacheCommitError::Fenced.into());
                }
                Ok(tx)
            })
        })
        .await
        .map(IntoResponse::into_response)
        .map_err(IntoResponse::into_response)
}

#[derive(Debug, thiserror::Error)]
enum PublishError {
    #[error(transparent)]
    Storage(#[from] StoreError),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error(transparent)]
    Fence(#[from] CacheCommitError),
    #[error("job capability expired while staging the cache object")]
    Expired,
}

impl IntoResponse for PublishError {
    fn into_response(self) -> Response {
        match self {
            Self::Storage(error) => store_error(error).into_response(),
            Self::Database(error) => staged::unavailable(error),
            Self::Fence(error) => staged::commit_error(error),
            Self::Expired => AuthError::InvalidToken.into_response(),
        }
    }
}

fn store_error(error: StoreError) -> ApiError {
    let (status, code, message) = match error {
        StoreError::NotFound => (StatusCode::NOT_FOUND, "not_found", "cache object not found"),
        StoreError::InsufficientSpace => (
            StatusCode::INSUFFICIENT_STORAGE,
            "insufficient_storage",
            "insufficient cache volume space",
        ),
        StoreError::ObjectTooLarge => (
            StatusCode::PAYLOAD_TOO_LARGE,
            "cache_object_too_large",
            "cache object exceeds the configured size limit",
        ),
        StoreError::Collision => (
            StatusCode::CONFLICT,
            "cache_content_conflict",
            "key already contains different immutable content",
        ),
        _ => {
            tracing::warn!(%error, "cache volume operation failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "cache_storage_failure",
                "cache volume operation failed",
            )
        }
    };
    ApiError::new(status, code, message)
}
