-- no-transaction
-- After a failed build, DROP INDEX CONCURRENTLY build_jobs_yocto_dispatch_active_idx before retrying.
CREATE INDEX CONCURRENTLY build_jobs_yocto_dispatch_active_idx ON build_jobs (id)
    WHERE kind IN ('yocto_build', 'yocto_prepare') AND state IN ('dispatched', 'building');
