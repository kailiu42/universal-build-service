use std::{io, path::Path, time::Duration};

use bytes::{Bytes, BytesMut};
use futures_util::stream;
use reqwest::{
    Body, Response, StatusCode,
    header::{
        ACCEPT_ENCODING, AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, IF_NONE_MATCH,
    },
};
use tokio::{
    fs::File,
    io::{AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, Take},
};
use ubs_model::types::Sha256;
use ubs_proto::{capability::CapabilityToken, dataplane::REPR_DIGEST};
use url::Url;

use super::{
    CapabilitySource, ConflictKind, DataPlaneError, TrustedOrigins, WorkerDataPlane,
    WorkerDataPlaneBuilder, capability::authorization, decimal,
};
use crate::{
    ServiceToken, ServiceTokenError,
    cache::{
        CACHE_CAPABILITY, CONTENT_DIGEST, CacheBody, CacheBodyError, CacheClass, CacheCommitStatus,
        CacheCreation, CacheDelta, CacheKey, CacheMetadata, CacheQuery, CacheQueryResult,
        MAX_CACHE_TASKS, identity_encoding, single_header,
    },
    v1::{decode_repr_digest, lower_hex, matches_sha256, repr_digest_header},
};

const BUFFER_BYTES: usize = 64 * 1024;

/// Cache request failures. URLs, credentials and server-supplied text are omitted.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CacheError {
    /// The key is already occupied by different immutable content.
    #[error("cache key already contains different content")]
    Conflict,
    /// A build attempted to write to the trusted download mirror.
    #[error("download mirror is writable only by the trusted fetch service")]
    DownloadWriteForbidden,
    /// A cache transfer failed or violated the wire contract.
    #[error(transparent)]
    Transfer(#[from] DataPlaneError),
    /// No valid service credential could be loaded.
    #[error(transparent)]
    Credential(#[from] ServiceTokenError),
}

impl From<reqwest::Error> for CacheError {
    fn from(error: reqwest::Error) -> Self {
        Self::Transfer(error.into())
    }
}

impl From<io::Error> for CacheError {
    fn from(error: io::Error) -> Self {
        Self::Transfer(error.into())
    }
}

impl From<CacheBodyError> for CacheError {
    fn from(error: CacheBodyError) -> Self {
        Self::Transfer(match error {
            CacheBodyError::Length => DataPlaneError::Protocol,
            CacheBodyError::Digest => DataPlaneError::DigestMismatch,
        })
    }
}

/// Cache transfers to a single locally configured HTTPS origin.
///
/// Objects identify their domain and key, not an endpoint. Redirects are never
/// followed, proxies are disabled, and responses are not decompressed.
#[derive(Clone)]
pub struct CacheClient {
    origin: Url,
    http: WorkerDataPlane,
}

impl CacheClient {
    /// Configures the independently trusted cache origin, not a URL from a job.
    ///
    /// # Errors
    ///
    /// Returns an error for a non-HTTPS origin, credentials, or a non-root path,
    /// query or fragment.
    pub fn builder<'a>(origin: &str) -> Result<CacheClientBuilder<'a>, DataPlaneError> {
        let trusted = TrustedOrigins::new([origin])?;
        Ok(CacheClientBuilder {
            origin: trusted.parse(origin)?,
            http: WorkerDataPlane::builder(trusted),
        })
    }

    /// Looks up structured cache state under the active assignment's signed lease.
    ///
    /// # Errors
    ///
    /// Returns an error for an unauthorized or stale job, a busy feed, or an
    /// unsuccessful or invalid response.
    pub async fn query_cache(
        &self,
        domain: i64,
        query: &CacheQuery,
        cap: &impl CapabilitySource,
    ) -> Result<CacheQueryResult, CacheError> {
        if let CacheQuery::Tasks(keys) = query
            && keys.len() > MAX_CACHE_TASKS
        {
            return Err(DataPlaneError::TooLarge.into());
        }
        let result = self
            .staged_request("cache-query", domain, query, cap)
            .await?;
        match (query, &result) {
            (CacheQuery::Begin, CacheQueryResult::Begun)
            | (CacheQuery::Task { .. }, CacheQueryResult::Task(_))
            | (CacheQuery::Output { .. }, CacheQueryResult::Output(_))
            | (CacheQuery::Pr { .. }, CacheQueryResult::Pr(_)) => Ok(result),
            (CacheQuery::Tasks(keys), CacheQueryResult::Tasks(values))
                if keys.len() == values.len() =>
            {
                Ok(result)
            }
            _ => Err(DataPlaneError::Protocol.into()),
        }
    }

    /// Atomically applies the job-local hash and PR delta under the current lease.
    ///
    /// An identical retry is safe while the same job lease is still active.
    ///
    /// # Errors
    ///
    /// Returns an error for an unauthorized or stale lease, a different prior
    /// commit, a stale revision observation, or an unsuccessful transfer.
    pub async fn commit_cache(
        &self,
        domain: i64,
        delta: &CacheDelta,
        cap: &impl CapabilitySource,
    ) -> Result<CacheCommitStatus, CacheError> {
        self.staged_request("cache-commit", domain, delta, cap)
            .await
    }

    async fn staged_request<T: serde::de::DeserializeOwned>(
        &self,
        operation: &str,
        domain: i64,
        value: &impl serde::Serialize,
        cap: &impl CapabilitySource,
    ) -> Result<T, CacheError> {
        const MAX_RESPONSE_BYTES: usize = 256 * 1024;
        if domain <= 0 {
            return Err(DataPlaneError::InvalidName.into());
        }
        let mut url = self.origin.clone();
        url.path_segments_mut()
            .map_err(|()| DataPlaneError::UntrustedUrl)?
            .clear()
            .extend(["v1", operation, &domain.to_string()]);
        let bytes = serde_json::to_vec(value).map_err(|_| DataPlaneError::Protocol)?;
        let request = self
            .http
            .client
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .timeout(self.http.request_timeout)
            .body(bytes);
        let mut requests = 0;
        let mut response = self.http.send(request, cap, &mut requests).await?;
        if response.status() != StatusCode::OK {
            return Err(DataPlaneError::response(response).await.into());
        }
        let mut body = BytesMut::new();
        while let Some(chunk) = response.chunk().await? {
            if chunk.len() > MAX_RESPONSE_BYTES - body.len() {
                return Err(DataPlaneError::Protocol.into());
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body).map_err(|_| DataPlaneError::Protocol.into())
    }

    /// Streams and verifies the full representation against a pinned SHA-256.
    ///
    /// Write to a private temporary destination and discard it on failure or
    /// cancellation. The caller must publish only after verification succeeds.
    ///
    /// # Errors
    ///
    /// Returns an error for a failed transfer, rejected access, local write
    /// failure, or when the representation metadata or bytes do not match.
    pub async fn read(
        &self,
        key: &CacheKey,
        expected: &Sha256,
        cap: &impl CapabilitySource,
        sink: &mut (impl AsyncWrite + Unpin + Send),
    ) -> Result<CacheMetadata, CacheError> {
        self.read_object(key, Some(expected), cap, sink).await
    }

    /// Reads a trusted plan or attribution object from the internal service route.
    ///
    /// The caller derives the trust domain and expected digest from installed
    /// metadata, not an untrusted report. Discard the sink on failure.
    ///
    /// # Errors
    ///
    /// Rejects other classes, invalid service credentials, failed transfers,
    /// objects larger than `max_bytes`, and mismatched lengths or digests.
    pub async fn read_internal(
        &self,
        key: &CacheKey,
        expected: &Sha256,
        credential: &ServiceToken,
        max_bytes: u64,
        sink: &mut (impl AsyncWrite + Unpin + Send),
    ) -> Result<CacheMetadata, CacheError> {
        self.read_internal_object(key, Some(expected), credential, max_bytes, sink)
            .await
    }

    /// Looks up metadata in exactly the requested domain without fetching the body
    /// or refreshing the object's cache lease.
    ///
    /// Returns `None` only for a missing object. To check ancestors, probe their
    /// keys in lookup order.
    ///
    /// # Errors
    ///
    /// Rejects sstate keys, invalid credentials or metadata, and unexpected
    /// statuses, including redirects.
    pub async fn head_internal(
        &self,
        key: &CacheKey,
        credential: &ServiceToken,
    ) -> Result<Option<CacheMetadata>, CacheError> {
        if key.class() == CacheClass::Sstate {
            return Err(DataPlaneError::InvalidName.into());
        }
        let response = self
            .http
            .client
            .head(self.url(key, "cache-internal")?)
            .header(ACCEPT_ENCODING, "identity")
            .header(AUTHORIZATION, credential.authorization().await?)
            .timeout(self.http.request_timeout)
            .send()
            .await?;
        head_metadata(response).await
    }

    async fn read_internal_object(
        &self,
        key: &CacheKey,
        expected: Option<&Sha256>,
        credential: &ServiceToken,
        max_bytes: u64,
        sink: &mut (impl AsyncWrite + Unpin + Send),
    ) -> Result<CacheMetadata, CacheError> {
        if !matches!(key.class(), CacheClass::Plan | CacheClass::Attribution) {
            return Err(DataPlaneError::InvalidName.into());
        }
        let response = self
            .http
            .client
            .get(self.url(key, "cache-internal")?)
            .header(ACCEPT_ENCODING, "identity")
            .header(AUTHORIZATION, credential.authorization().await?)
            .timeout(self.http.request_timeout)
            .send()
            .await?;
        verify_read(response, expected, max_bytes, sink).await
    }

    /// Reads an sstate archive by its name, verifying the response's length and digest.
    ///
    /// BitBake can know the archive name without knowing the SHA-256 of its
    /// bytes. If an input already has a pinned digest, use [`Self::read`].
    /// Write to a private destination and publish only after verification succeeds.
    ///
    /// # Errors
    ///
    /// Rejects keys outside sstate, unauthorized reads, failed transfers and
    /// invalid or mismatched response metadata.
    pub async fn read_sstate_by_name(
        &self,
        key: &CacheKey,
        cap: &impl CapabilitySource,
        sink: &mut (impl AsyncWrite + Unpin + Send),
    ) -> Result<CacheMetadata, CacheError> {
        if key.class() != CacheClass::Sstate {
            return Err(DataPlaneError::InvalidName.into());
        }
        self.read_object(key, None, cap, sink).await
    }

    async fn read_object(
        &self,
        key: &CacheKey,
        expected: Option<&Sha256>,
        cap: &impl CapabilitySource,
        sink: &mut (impl AsyncWrite + Unpin + Send),
    ) -> Result<CacheMetadata, CacheError> {
        let request = self
            .http
            .client
            .get(self.url(key, "cache")?)
            .header(ACCEPT_ENCODING, "identity");
        let mut requests = 0;
        let response = self.http.send(request, cap, &mut requests).await?;
        verify_read(response, expected, u64::MAX, sink).await
    }

    /// Creates an sstate object without overwriting an existing key.
    ///
    /// Keep `src` unchanged until the operation completes; for capability rotation
    /// the file can be reopened once. Replaying a successful create with the same
    /// bytes is idempotent even when the capability has write-only access.
    ///
    /// # Errors
    ///
    /// Returns an error for a non-sstate key, a failed transfer, rejected access,
    /// invalid source length or checksum, or different content at the same key.
    pub async fn create(
        &self,
        key: &CacheKey,
        metadata: &CacheMetadata,
        cap: &impl CapabilitySource,
        src: &Path,
    ) -> Result<CacheCreation, CacheError> {
        match key.class() {
            CacheClass::Sstate => {}
            CacheClass::Download => return Err(CacheError::DownloadWriteForbidden),
            CacheClass::Plan | CacheClass::Attribution => {
                return Err(DataPlaneError::Forbidden.into());
            }
        }
        let url = self.url(key, "cache")?;
        self.create_object(&url, metadata, None, cap, src).await
    }

    async fn create_object(
        &self,
        url: &Url,
        metadata: &CacheMetadata,
        credential: Option<&ServiceToken>,
        cap: &impl CapabilitySource,
        src: &Path,
    ) -> Result<CacheCreation, CacheError> {
        let token = cap.current();
        let response = self.put(url, metadata, credential, &token, src).await;
        // An early authorization rejection can close the connection while the
        // body is still being sent, before HTTP delivers the 401. Reopen once
        // only if the capability changed; conditional creation is replay-safe.
        let rejected = match &response {
            Ok(response) => response.status() == StatusCode::UNAUTHORIZED,
            Err(CacheError::Transfer(DataPlaneError::Transport)) => true,
            Err(_) => false,
        };
        if rejected {
            let renewed = cap.current();
            if renewed != token {
                drop(response);
                let response = self.put(url, metadata, credential, &renewed, src).await?;
                return create_result(response).await;
            }
        }
        create_result(response?).await
    }

    /// Ingests a download using both the trusted fetch service credential and the
    /// current fetch assignment's capability. A worker capability alone cannot ingest.
    ///
    /// The supervisor must verify the source and stage a stable regular file
    /// without following sandbox symlinks before using this method. The source
    /// path must be in that private staging area, not the sandbox's `DL_DIR`.
    ///
    /// # Errors
    ///
    /// Returns an error if `key` is not a download, the service credential is
    /// invalid, the transfer fails, the bytes do not match, or the key conflicts.
    pub async fn create_download(
        &self,
        key: &CacheKey,
        metadata: &CacheMetadata,
        credential: &ServiceToken,
        cap: &impl CapabilitySource,
        src: &Path,
    ) -> Result<CacheCreation, CacheError> {
        if key.class() != CacheClass::Download {
            return Err(DataPlaneError::InvalidName.into());
        }
        let url = self.url(key, "cache-fetch")?;
        self.create_object(&url, metadata, Some(credential), cap, src)
            .await
    }

    /// Creates a verified immutable plan or attribution using the internal service
    /// credential and the current plan assignment's capability.
    ///
    /// # Errors
    ///
    /// Rejects other classes, invalid source metadata, rejected access and key conflicts.
    pub async fn create_artifact(
        &self,
        key: &CacheKey,
        metadata: &CacheMetadata,
        credential: &ServiceToken,
        cap: &impl CapabilitySource,
        src: &Path,
    ) -> Result<CacheCreation, CacheError> {
        if !matches!(key.class(), CacheClass::Plan | CacheClass::Attribution) {
            return Err(DataPlaneError::InvalidName.into());
        }
        let url = self.url(key, "cache-internal")?;
        self.create_object(&url, metadata, Some(credential), cap, src)
            .await
    }

    fn url(&self, key: &CacheKey, namespace: &str) -> Result<Url, DataPlaneError> {
        let mut url = self.origin.clone();
        url.path_segments_mut()
            .map_err(|()| DataPlaneError::UntrustedUrl)?
            .clear()
            .extend([
                "v1",
                namespace,
                &key.domain().to_string(),
                key.class().as_str(),
            ])
            .extend(key.path().as_str().split('/'));
        self.http.trusted.check(&url)?;
        Ok(url)
    }

    async fn put(
        &self,
        url: &Url,
        metadata: &CacheMetadata,
        credential: Option<&ServiceToken>,
        cap: &CapabilityToken,
        src: &Path,
    ) -> Result<Response, CacheError> {
        let file = File::open(src).await?;
        let stat = file.metadata().await?;
        if !stat.is_file() || stat.len() != metadata.size {
            return Err(DataPlaneError::Protocol.into());
        }
        let mut request = self
            .http
            .client
            .put(url.clone())
            .header(IF_NONE_MATCH, "*")
            .header(CONTENT_TYPE, "application/octet-stream")
            .header(CONTENT_LENGTH, metadata.size)
            .header(CONTENT_DIGEST, repr_digest_header(&metadata.sha256))
            .timeout(self.http.request_timeout);
        request = if let Some(credential) = credential {
            request
                .header(AUTHORIZATION, credential.authorization().await?)
                .header(CACHE_CAPABILITY, authorization(cap)?)
        } else {
            request.header(AUTHORIZATION, authorization(cap)?)
        };
        if metadata.size != 0 {
            request = request.body(Body::wrap_stream(stream::try_unfold(
                file.take(metadata.size),
                next_chunk,
            )));
        }
        Ok(request.send().await?)
    }
}

async fn head_metadata(response: Response) -> Result<Option<CacheMetadata>, CacheError> {
    match response.status() {
        StatusCode::OK => {
            let (size, digest) = parse_read_headers(response.headers(), u64::MAX)?;
            Ok(Some(metadata_from_digest(size, &digest)?))
        }
        StatusCode::NOT_FOUND => Ok(None),
        _ => Err(DataPlaneError::response(response).await.into()),
    }
}

async fn verify_read(
    mut response: Response,
    expected: Option<&Sha256>,
    max_bytes: u64,
    sink: &mut (impl AsyncWrite + Unpin + Send),
) -> Result<CacheMetadata, CacheError> {
    if response.status() != StatusCode::OK {
        return Err(DataPlaneError::response(response).await.into());
    }
    let (size, digest) = parse_read_headers(response.headers(), max_bytes)?;
    if expected.is_some_and(|expected| !matches_sha256(&digest, expected)) {
        return Err(DataPlaneError::DigestMismatch.into());
    }
    let mut body = CacheBody::new(size, digest);
    while let Some(chunk) = response.chunk().await? {
        body.update(&chunk)?;
        sink.write_all(&chunk).await?;
    }
    body.finish()?;
    sink.flush().await?;
    match expected {
        Some(expected) => Ok(CacheMetadata {
            sha256: expected.clone(),
            size,
        }),
        None => metadata_from_digest(size, &digest),
    }
}

fn parse_read_headers(
    headers: &HeaderMap,
    max_bytes: u64,
) -> Result<(u64, [u8; 32]), DataPlaneError> {
    if !identity_encoding(headers) {
        return Err(DataPlaneError::Protocol);
    }
    let size = single_header(headers, CONTENT_LENGTH)
        .and_then(decimal)
        .ok_or(DataPlaneError::Protocol)?;
    if size > max_bytes {
        return Err(DataPlaneError::TooLarge);
    }
    let digest = single_header(headers, REPR_DIGEST)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| decode_repr_digest(value).ok())
        .ok_or(DataPlaneError::Protocol)?;
    Ok((size, digest))
}

fn metadata_from_digest(size: u64, digest: &[u8; 32]) -> Result<CacheMetadata, CacheError> {
    let sha256 = lower_hex(digest)
        .try_into()
        .map_err(|_| DataPlaneError::Protocol)?;
    Ok(CacheMetadata { sha256, size })
}

async fn next_chunk(mut file: Take<File>) -> io::Result<Option<(Bytes, Take<File>)>> {
    if file.limit() == 0 {
        return Ok(None);
    }
    let mut buffer = BytesMut::with_capacity(BUFFER_BYTES);
    if file.read_buf(&mut buffer).await? == 0 {
        return Ok(None);
    }
    Ok(Some((buffer.freeze(), file)))
}

async fn create_result(response: Response) -> Result<CacheCreation, CacheError> {
    match response.status() {
        StatusCode::CREATED => Ok(CacheCreation::Created),
        StatusCode::NO_CONTENT => Ok(CacheCreation::AlreadyPresent),
        StatusCode::CONFLICT => match DataPlaneError::response(response).await {
            DataPlaneError::Conflict(ConflictKind::Unknown) => Err(CacheError::Conflict),
            error => Err(error.into()),
        },
        StatusCode::UNPROCESSABLE_ENTITY => Err(DataPlaneError::DigestMismatch.into()),
        _ => Err(DataPlaneError::response(response).await.into()),
    }
}

/// Configures the cache endpoint's network and TLS policy.
#[must_use]
pub struct CacheClientBuilder<'a> {
    origin: Url,
    http: WorkerDataPlaneBuilder<'a>,
}

impl<'a> CacheClientBuilder<'a> {
    /// Replaces platform trust roots with this cache-specific PEM bundle.
    pub fn ca_pem(mut self, pem: &'a [u8]) -> Self {
        self.http = self.http.ca_pem(pem);
        self
    }

    /// Configures client credentials for mutual TLS.
    pub fn client_identity_pem(mut self, pem: &'a [u8]) -> Self {
        self.http = self.http.client_identity_pem(pem);
        self
    }

    /// Deadline for establishing the HTTPS connection.
    pub fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.http = self.http.connect_timeout(timeout);
        self
    }

    /// Idle timeout when streaming response bytes.
    pub fn read_timeout(mut self, timeout: Duration) -> Self {
        self.http = self.http.read_timeout(timeout);
        self
    }

    /// Deadline for an individual conditional PUT or bounded service request.
    pub fn create_timeout(mut self, timeout: Duration) -> Self {
        self.http = self.http.request_timeout(timeout);
        self
    }

    /// Builds the client with the configured TLS settings.
    ///
    /// # Errors
    ///
    /// Returns an error if the HTTP client or configured TLS material is invalid.
    pub fn build(self) -> Result<CacheClient, DataPlaneError> {
        Ok(CacheClient {
            origin: self.origin,
            http: self.http.build()?,
        })
    }
}
