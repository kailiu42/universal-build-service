//! Resource maintenance under the same leadership epoch as lease recovery.

use std::sync::Arc;
use std::time::Duration;

use tokio::time::{self, Interval, MissedTickBehavior};
use ubs_db::build::{
    BuildError, ReaperEpoch,
    jobs::PgBuildJobQueue,
    profiles,
    scheduling::WaitDiagnostic,
    sizing_pools, telemetry,
    workers::{PgWorkers, WorkerHello, WorkerRepository},
};
use ubs_model::types::JobId;
use ubs_sizing::{MODEL_VERSION, fit_with_params};

use crate::{Gateway, liveness::Heartbeat, matching, reservations, sizing};

const FOLD_LIMIT: u32 = 64;
const REFIT_LIMIT: u32 = 32;
const WAIT_LIMIT: u32 = 256;
const WAIT_INTERVAL_SECONDS: u64 = 15;
const RESERVATION_INTERVAL_SECONDS: u64 = 15;

fn interval(seconds: u64) -> Interval {
    let mut interval = time::interval(Duration::from_secs(seconds));
    interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
    interval
}

pub(crate) async fn run(g: &Gateway, fence: &ReaperEpoch) {
    tokio::select! {
        () = fold(g, fence) => {}
        () = refit(g, fence) => {}
        () = wait_reasons(g, fence) => {}
        () = partitions(g) => {}
        () = pool_health(g, fence) => {}
        () = dispatch_reservations(g, fence) => {}
    }
}

async fn dispatch_reservations(g: &Gateway, fence: &ReaperEpoch) {
    let mut timer = interval(RESERVATION_INTERVAL_SECONDS);
    loop {
        timer.tick().await;
        match reservations::maintain(g, fence, Duration::from_secs(RESERVATION_INTERVAL_SECONDS))
            .await
        {
            Ok(()) => {}
            Err(BuildError::Fenced) => return,
            Err(error) => tracing::warn!(%error, "dispatch reservation maintenance failed"),
        }
    }
}

async fn pool_health(g: &Gateway, fence: &ReaperEpoch) {
    let settings = &g.0.settings.sizing;
    let enforced = settings
        .pools
        .keys()
        .filter(|pool| sizing::enforcement_enabled(settings, pool))
        .cloned()
        .collect::<Vec<_>>();
    let monitored = enforced
        .iter()
        .filter(|pool| {
            let dimensions = sizing::dimensions(settings, pool);
            dimensions.memory || dimensions.jobs
        })
        .cloned()
        .collect::<Vec<_>>();
    let params = &g.0.sizing.params;
    let limits = sizing_pools::SuspensionLimits {
        window_seconds: params.suspension_window_seconds,
        min_oom_attempts: params.suspension_min_oom_attempts,
        oom_percent: params.suspension_oom_percent,
    };
    let mut timer = interval(60);
    loop {
        timer.tick().await;
        let result = async {
            let mut tx = g.0.db.pool().begin().await?;
            sizing_pools::reconcile(&mut tx, fence, &enforced).await?;
            let suspended =
                sizing_pools::suspend_unhealthy(&mut tx, fence, &monitored, limits).await?;
            tx.commit().await?;
            Ok(suspended)
        }
        .await;
        match result {
            Ok(suspended) => {
                for state in suspended {
                    tracing::error!(
                        pool = %state.pool,
                        first_attempts = ?state.first_attempts,
                        oom_attempts = ?state.oom_attempts,
                        "first-attempt OOM rate exceeded limit; sizing suspended"
                    );
                    metrics::counter!("ubs_dispatcher_sizing_pool_suspensions_total", "pool" => state.pool)
                        .increment(1);
                }
                if let Err(error) = sizing::refresh_pools(g).await {
                    tracing::warn!(%error, "could not refresh reconciled sizing pool state");
                }
            }
            Err(BuildError::Fenced) => return,
            Err(error) => tracing::warn!(%error, "sizing pool health check failed"),
        }
    }
}

async fn fold(g: &Gateway, fence: &ReaperEpoch) {
    let mut timer = interval(10);
    loop {
        timer.tick().await;
        loop {
            let result = async {
                let mut tx = g.0.db.pool().begin().await?;
                let folded = profiles::fold_pending(&mut tx, fence, FOLD_LIMIT, |samples| {
                    fit_with_params(samples, &g.0.sizing.params)
                })
                .await?;
                tx.commit().await?;
                Ok(folded)
            }
            .await;
            match result {
                Ok(rows) if rows == u64::from(FOLD_LIMIT) => tokio::task::yield_now().await,
                Ok(_) => break,
                Err(BuildError::Fenced) => return,
                Err(error) => {
                    metrics::counter!("ubs_dispatcher_profile_fold_failures_total").increment(1);
                    tracing::warn!(%error, "resource profile fold failed");
                    break;
                }
            }
        }
    }
}

async fn refit(g: &Gateway, fence: &ReaperEpoch) {
    let mut timer = interval(60);
    loop {
        timer.tick().await;
        let result = async {
            let mut tx = g.0.db.pool().begin().await?;
            profiles::refit_outdated(&mut tx, fence, MODEL_VERSION, REFIT_LIMIT, |samples| {
                fit_with_params(samples, &g.0.sizing.params)
            })
            .await?;
            tx.commit().await?;
            Ok(())
        }
        .await;
        match result {
            Ok(()) => {}
            Err(BuildError::Fenced) => return,
            Err(error) => {
                metrics::counter!("ubs_dispatcher_profile_refit_failures_total").increment(1);
                tracing::warn!(%error, "resource profile refit failed");
            }
        }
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
                                diagnose(job.id, matching::wait_reason(job, &workers, g))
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
                                    diagnose(job.id, matching::yocto_wait_reason(job, &workers, g))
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

async fn wait_workers(g: &Gateway) -> Option<Vec<Arc<matching::SessionProfile>>> {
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
                    online.push(profile);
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
                online.push(Arc::new(matching::SessionProfile {
                    fixed_package_resources: crate::authorization::fixed_package_resources(
                        g,
                        &worker.hello.worker_id,
                    ),
                    worker: worker.hello,
                    execution,
                }));
            }
        }
    }
    Some(online)
}

pub(crate) async fn online_workers(g: &Gateway) -> Result<Option<Vec<WorkerHello>>, BuildError> {
    let workers = {
        let mut conn = g.0.db.pool().acquire().await?;
        PgWorkers.list(&mut conn).await?
    };
    let mut online = Vec::new();
    for worker in workers {
        // Check the store even for disabled registrations to distinguish an
        // outage from a healthy snapshot with no eligible workers.
        match g.0.live.heartbeat(&worker.hello.worker_id).await {
            Heartbeat::Unavailable => return Ok(None),
            Heartbeat::Present(_) if worker.disabled_at.is_none() => online.push(worker.hello),
            Heartbeat::Missing | Heartbeat::Present(_) => {}
        }
    }
    Ok(Some(online))
}
