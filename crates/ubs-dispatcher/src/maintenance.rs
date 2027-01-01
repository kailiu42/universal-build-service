//! Resource maintenance under the same leadership epoch as lease recovery.

use std::sync::Arc;
use std::time::Duration;

use tokio::time::{self, Interval, MissedTickBehavior};
use ubs_db::build::{
    BuildError, ReaperEpoch,
    jobs::PgBuildJobQueue,
    scheduling::WaitDiagnostic,
    telemetry,
    workers::{PgWorkers, WorkerRepository},
};
use ubs_model::types::JobId;

use crate::{Gateway, liveness::Heartbeat, matching};

const WAIT_LIMIT: u32 = 256;
const WAIT_INTERVAL_SECONDS: u64 = 15;

fn interval(seconds: u64) -> Interval {
    let mut interval = time::interval(Duration::from_secs(seconds));
    interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
    interval
}

pub(crate) async fn run(g: &Gateway, fence: &ReaperEpoch) {
    tokio::select! {
        () = wait_reasons(g, fence) => {}
        () = partitions(g) => {}
    }
}

async fn partitions(g: &Gateway) {
    let mut timer = interval(3_600);
    loop {
        timer.tick().await;
        let retention = g.0.settings.sizing.telemetry_retention_days;
        if let Err(error) = telemetry::maintain_partitions(g.0.db.pool(), Some(retention)).await {
            tracing::warn!(%error, "resource telemetry partition maintenance failed");
        }
    }
}

async fn wait_reasons(g: &Gateway, fence: &ReaperEpoch) {
    let queue = PgBuildJobQueue::new(&g.0.db);
    let snapshot_lifetime = Duration::from_secs(WAIT_INTERVAL_SECONDS);
    let mut timer = interval(WAIT_INTERVAL_SECONDS);
    'ticks: loop {
        timer.tick().await;
        let mut sampled_at = time::Instant::now();
        let Some(mut workers) = wait_workers(g).await else {
            continue;
        };
        for lane in matching::JobLane::ALL {
            let mut after = None;
            loop {
                if sampled_at.elapsed() >= snapshot_lifetime {
                    sampled_at = time::Instant::now();
                    let Some(fresh) = wait_workers(g).await else {
                        continue 'ticks;
                    };
                    workers = fresh;
                }
                let result = match lane {
                    matching::JobLane::Package => {
                        queue
                            .refresh_wait_reasons(fence, after, WAIT_LIMIT, |job| {
                                diagnose(job.candidate.id, matching::wait_reason(job, &workers, g))
                            })
                            .await
                    }
                    matching::JobLane::Yocto => {
                        queue
                            .refresh_yocto_wait_reasons(
                                fence,
                                after,
                                WAIT_LIMIT,
                                &g.0.yocto_caps,
                                |job| {
                                    diagnose(
                                        job.candidate.id,
                                        matching::yocto_wait_reason(job, &workers, g),
                                    )
                                },
                            )
                            .await
                    }
                };
                match result {
                    Ok(Some(next)) => {
                        after = Some(next);
                        tokio::task::yield_now().await;
                    }
                    Ok(None) => break,
                    Err(BuildError::Fenced) => return,
                    Err(error) => {
                        tracing::warn!(%error, ?lane, "scheduled job wait reason refresh failed");
                        break;
                    }
                }
            }
        }
    }
}

fn diagnose(job: JobId, reason: Option<WaitDiagnostic>) -> Option<WaitDiagnostic> {
    if matches!(reason, Some(WaitDiagnostic::UnfrozenInputs)) {
        tracing::debug!(?job, "scheduled job is missing frozen execution inputs");
    }
    reason
}

async fn wait_workers(g: &Gateway) -> Option<Vec<matching::WorkerSnapshot>> {
    let workers = async {
        let mut conn = g.0.db.pool().acquire().await?;
        PgWorkers.list(&mut conn).await
    };
    let workers = match workers.await {
        Ok(workers) => workers,
        Err(error) => {
            tracing::warn!(%error, "scheduled job wait reason snapshot failed");
            return None;
        }
    };
    let mut live = g.0.claims.live_profiles();
    let mut online = Vec::new();
    for worker in workers
        .into_iter()
        .filter(|worker| worker.disabled_at.is_none())
    {
        match g.0.live.heartbeat(&worker.hello.worker_id).await {
            Heartbeat::Unavailable => return None,
            Heartbeat::Missing => {}
            Heartbeat::Present(heartbeat) => {
                let generation = heartbeat.generation()?;
                if let Some((_, profile)) = live
                    .remove(&worker.hello.worker_id)
                    .filter(|(registered, _)| *registered == generation)
                {
                    online.push(matching::WorkerSnapshot {
                        free: profile.free(),
                        profile,
                    });
                    continue;
                }
                // A remote replica's offer mirror is valid only for the
                // live heartbeat generation and only for diagnostics.
                let execution = crate::liveness::execution_offers(
                    g.0.redis.as_ref(),
                    &worker.hello.worker_id,
                    generation,
                )
                .await?;
                if Some(execution.execution_class()) != worker.hello.execution_class
                    || execution.host_arch() != &worker.hello.host_arch
                    || execution.build_arches().len() != worker.hello.build_arches.len()
                    || !worker
                        .hello
                        .build_arches
                        .iter()
                        .all(|arch| execution.build_arches().contains(arch))
                {
                    return None;
                }
                let free = crate::liveness::ready_capacity(
                    g.0.redis.as_ref(),
                    &worker.hello.worker_id,
                    generation,
                )
                .await;
                let profile = Arc::new(matching::SessionProfile::new(
                    worker.hello,
                    execution,
                    &g.0.settings.sizing,
                ));
                online.push(matching::WorkerSnapshot { profile, free });
            }
        }
    }
    Some(online)
}
