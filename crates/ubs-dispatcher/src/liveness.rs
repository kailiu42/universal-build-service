//! Ephemeral worker heartbeats and dispatcher route hints.

use std::collections::HashMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use ubs_db::build::jobs::JobLease;
use ubs_db::redis::{Redis, RedisOp, best_effort};
use ubs_model::types::{ExecutionCapabilities, ResourceVector};
use uuid::Uuid;

const AVAILABILITY_CACHE: &str = "worker-availability";
const OFFER_CACHE: &str = "worker-execution-offers";

/// Per-assignment liveness as last reported by a worker session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeartbeatDocument {
    session: String,
    assignments: HashMap<String, i64>,
    generation: Option<i64>,
    accepting: Option<bool>,
}

/// The session's advertised readiness, independent of remaining claim credits.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct Readiness<'a> {
    /// The dispatcher session ID.
    pub session: &'a str,
    /// PostgreSQL registration generation for this session.
    #[serde(skip)]
    pub generation: i64,
    /// Whether the session has advertised capacity and is still allowed to claim.
    pub accepting: bool,
    /// Capacity available to a claim scan, when a Ready grants usable credit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free: Option<ResourceVector>,
}

impl HeartbeatDocument {
    pub(crate) fn generation(&self) -> Option<i64> {
        self.generation
    }

    /// Captures last-seen timestamps in Unix seconds for the supplied lease generations.
    #[must_use]
    pub fn new(readiness: Readiness<'_>, assignments: &[(JobLease, i64)]) -> Self {
        Self {
            session: readiness.session.to_owned(),
            assignments: assignments
                .iter()
                .map(|&(lease, seen)| (assignment_key(lease), seen))
                .collect(),
            generation: Some(readiness.generation),
            accepting: Some(readiness.accepting),
        }
    }

    /// Returns the advertised readiness, or `None` for a legacy heartbeat.
    #[must_use]
    pub fn accepting(&self) -> Option<bool> {
        self.accepting
    }

    /// Returns the last sighting of this exact lease generation.
    #[must_use]
    pub fn last_seen(&self, lease: JobLease) -> Option<i64> {
        self.assignments.get(&assignment_key(lease)).copied()
    }
}

/// Writes a generation-fenced readiness hint without refreshing liveness or routing.
pub(crate) async fn record_readiness(
    redis: Option<&Redis>,
    worker: &str,
    readiness: Readiness<'_>,
    ttl: Duration,
) {
    let Some(redis) = redis else { return };
    let key = format!("{worker}:{}", readiness.generation);
    let Ok(value) = serde_json::to_vec(&readiness) else {
        return;
    };
    let _ = best_effort(
        RedisOp::PutCache,
        redis
            .put_cache(AVAILABILITY_CACHE, 1, &key, &value, ttl)
            .await,
    );
}

/// Read the capacity hint for the generation which supplied the offer mirror.
pub(crate) async fn ready_capacity(
    redis: Option<&Redis>,
    worker: &str,
    generation: i64,
) -> ResourceVector {
    #[derive(Deserialize)]
    struct Capacity {
        free: Option<ResourceVector>,
    }
    let Some(redis) = redis else {
        return ResourceVector::default();
    };
    let key = format!("{worker}:{generation}");
    best_effort(
        RedisOp::GetCache,
        redis.get_cache(AVAILABILITY_CACHE, 1, &key).await,
    )
    .flatten()
    .and_then(|encoded| serde_json::from_slice::<Capacity>(&encoded).ok())
    .and_then(|hint| hint.free)
    .unwrap_or_default()
}

/// Mirror an immutable session declaration solely for wait diagnostics.
/// An empty value invalidates a finished generation without touching its
/// heartbeat, which the lease reaper still uses.
pub(crate) async fn record_execution_offers(
    redis: Option<&Redis>,
    worker: &str,
    generation: i64,
    encoded: &[u8],
    ttl: Duration,
) {
    let Some(redis) = redis else { return };
    let key = format!("{worker}:{generation}");
    let _ = best_effort(
        RedisOp::PutCache,
        redis.put_cache(OFFER_CACHE, 1, &key, encoded, ttl).await,
    );
}

/// Read a diagnostic mirror for the exact generation from a live heartbeat.
pub(crate) async fn execution_offers(
    redis: Option<&Redis>,
    worker: &str,
    generation: i64,
) -> Option<ExecutionCapabilities> {
    let key = format!("{worker}:{generation}");
    let encoded = best_effort(
        RedisOp::GetCache,
        redis?.get_cache(OFFER_CACHE, 1, &key).await,
    )??;
    serde_json::from_slice(&encoded).ok()
}

fn assignment_key(lease: JobLease) -> String {
    format!(
        "{}:{}:{}",
        lease.job.id.get(),
        lease.job.attempt.get(),
        lease.lease_id.get(),
    )
}

/// Result of consulting the optional heartbeat store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Heartbeat {
    /// The store is disabled or cannot be contacted.
    Unavailable,
    /// There is no usable heartbeat document for this worker.
    Missing,
    /// The latest worker heartbeat document.
    Present(HeartbeatDocument),
}

/// Records and reads worker liveness hints; PostgreSQL remains authoritative.
#[tonic::async_trait]
pub trait Liveness: Send + Sync {
    /// Replaces the worker heartbeat document and refreshes its TTL.
    ///
    /// Callers include only assignments visible to this session and never advance
    /// the timestamp of an assignment after learning that it is cancelled.
    async fn record(&self, worker: &str, readiness: Readiness<'_>, assignments: &[(JobLease, i64)]);

    /// Looks up a worker heartbeat, distinguishing absence from a store outage.
    async fn heartbeat(&self, worker: &str) -> Heartbeat;
}

/// Stores liveness and route hints using the configured Valkey worker TTL.
#[derive(Debug)]
pub struct RedisLiveness {
    redis: Option<Redis>,
    dispatcher_id: String,
}

impl RedisLiveness {
    /// Creates a best-effort liveness store with a unique dispatcher replica ID.
    #[must_use]
    pub fn new(redis: Option<Redis>) -> Self {
        Self {
            redis,
            dispatcher_id: Uuid::new_v4().to_string(),
        }
    }
}

#[tonic::async_trait]
impl Liveness for RedisLiveness {
    async fn record(
        &self,
        worker: &str,
        readiness: Readiness<'_>,
        assignments: &[(JobLease, i64)],
    ) {
        let Some(redis) = &self.redis else {
            return;
        };
        let document = HeartbeatDocument::new(readiness, assignments);
        let json = match serde_json::to_string(&document) {
            Ok(json) => json,
            Err(error) => {
                tracing::warn!(%error, "could not encode worker heartbeat");
                return;
            }
        };
        let (heartbeat, route) = tokio::join!(
            redis.set_heartbeat(worker, &json),
            redis.set_route(worker, &self.dispatcher_id),
        );
        let _ = best_effort(RedisOp::SetHeartbeat, heartbeat);
        let _ = best_effort(RedisOp::SetRoute, route);
    }

    async fn heartbeat(&self, worker: &str) -> Heartbeat {
        let Some(redis) = &self.redis else {
            return Heartbeat::Unavailable;
        };
        match best_effort(RedisOp::Heartbeat, redis.heartbeat(worker).await) {
            None => Heartbeat::Unavailable,
            Some(None) => Heartbeat::Missing,
            Some(Some(json)) => match serde_json::from_str(&json) {
                Ok(document) => Heartbeat::Present(document),
                Err(error) => {
                    // A bad document does not make other workers' hints unavailable.
                    metrics::counter!("ubs_dispatcher_invalid_heartbeats_total").increment(1);
                    tracing::warn!(%error, "invalid worker heartbeat document");
                    Heartbeat::Missing
                }
            },
        }
    }
}

#[cfg(all(test, feature = "testing"))]
mod tests {
    use ubs_db::testing::TestRedis;
    use ubs_proto::execution::decode_capabilities;

    use crate::testing::hello;

    use super::*;

    #[tokio::test]
    async fn finishing_one_generation_does_not_revoke_its_successors_offers() -> anyhow::Result<()>
    {
        let test = TestRedis::start().await;
        let redis = Some(test.redis());
        let id = "diagnostic-worker";
        let ttl = Duration::from_secs(10);
        let offers = decode_capabilities(&hello(id, 1))?;
        let encoded = serde_json::to_vec(&offers)?;

        record_execution_offers(redis, id, 1, &encoded, ttl).await;
        record_execution_offers(redis, id, 2, &encoded, ttl).await;
        record_execution_offers(redis, id, 1, &[], ttl).await;

        assert!(execution_offers(redis, id, 1).await.is_none());
        assert_eq!(execution_offers(redis, id, 2).await, Some(offers));
        test.close().await;
        Ok(())
    }
}
