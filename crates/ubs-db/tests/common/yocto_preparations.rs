use sqlx::PgTransaction;
use ubs_db::{
    build::jobs::{JobAttempt, JobLease},
    yocto::tasks::{self, LeasedTask},
};
use ubs_model::types::{Attempt, JobId, LeaseId};

// These tests exercise preparation receipts and planning, not worker matching.
pub(crate) async fn lease_preparation(tx: &mut PgTransaction<'_>, id: i64) -> LeasedTask {
    let (job, attempt, lease): (i64, i32, i64) = sqlx::query_as(
        "UPDATE build_jobs j
         SET state = 'dispatched', attempt = j.attempt + 1,
             lease_id = nextval('build_job_lease_seq'),
             worker_id = 'prepare-fixture', session_id = 'prepare-fixture',
             dispatched_at = clock_timestamp(),
             manifest = NULL, manifest_digest = NULL, committed_lease_id = NULL, committed_at = NULL,
             lease_expires_at = clock_timestamp() + interval '10 minutes'
         FROM yocto_preparations p
         WHERE p.id = $1 AND p.job_id = j.id
             AND j.kind = 'yocto_prepare' AND j.state = 'scheduled'
         RETURNING j.id, j.attempt, j.lease_id",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .expect("lease the scheduled preparation job");
    tasks::lock_lease(
        tx,
        JobLease {
            job: JobAttempt {
                id: JobId::new(job),
                attempt: Attempt::new(attempt.try_into().expect("positive attempt")),
            },
            lease_id: LeaseId::new(lease.try_into().expect("positive lease")),
        },
    )
    .await
    .expect("load the preparation authorized by its job lease")
}
