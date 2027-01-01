-- Stop old preparation writers before cutover. Their task leases cannot be
-- renewed or completed against the shared build queue.
SET LOCAL lock_timeout = '5s';

ALTER TABLE build_jobs
    DROP CONSTRAINT build_jobs_payload_check,
    ADD CONSTRAINT build_jobs_payload_check CHECK (
        (kind = 'package' AND buildinfo IS NOT NULL AND task_spec IS NULL)
        OR (kind IN ('yocto_build', 'yocto_prepare') AND buildinfo IS NULL
            AND task_spec IS NOT NULL AND jsonb_typeof(task_spec) = 'object')
    ) NOT VALID;

-- Rename in place: plan, cursor and download foreign keys continue to point
-- to the same rows, and the identity keeps allocating after their IDs.
ALTER TABLE yocto_tasks RENAME TO yocto_preparations;
ALTER SEQUENCE yocto_tasks_id_seq RENAME TO yocto_preparations_id_seq;
ALTER TABLE yocto_preparations RENAME CONSTRAINT yocto_tasks_pkey TO yocto_preparations_pkey;
ALTER TABLE yocto_preparations RENAME CONSTRAINT yocto_tasks_id_context_id_repository_id_arch_key
    TO yocto_preparations_id_context_id_repository_id_arch_key;
ALTER TABLE yocto_preparations RENAME CONSTRAINT yocto_tasks_context_id_repository_id_arch_fkey
    TO yocto_preparations_context_id_repository_id_arch_fkey;

DROP INDEX yocto_tasks_pending_idx, yocto_tasks_expiry_idx, yocto_tasks_active_plan_idx,
    yocto_tasks_active_resolve_idx;
ALTER INDEX yocto_tasks_context_idx RENAME TO yocto_preparations_context_idx;
ALTER INDEX yocto_tasks_target_kind_idx RENAME TO yocto_preparations_target_kind_idx;
ALTER INDEX yocto_tasks_ready_plan_idx RENAME TO yocto_preparations_ready_plan_idx;

-- A replacement may get the same attempt number as the invalidated claim,
-- but must never get a legacy lease token as well.
DO $$
DECLARE
    legacy_high bigint;
    queue_high bigint;
BEGIN
    SELECT GREATEST(CASE WHEN is_called THEN last_value ELSE 0 END,
                    (SELECT max(lease_id) FROM yocto_preparations WHERE state = 'running'))
      INTO legacy_high FROM yocto_task_lease_seq;
    SELECT CASE WHEN is_called THEN last_value ELSE 0 END
      INTO queue_high FROM build_job_lease_seq;
    IF legacy_high > queue_high THEN
        EXECUTE format('ALTER SEQUENCE build_job_lease_seq RESTART WITH %s', legacy_high + 1);
    END IF;
END
$$;

ALTER TABLE yocto_preparations
    ALTER COLUMN state DROP NOT NULL,
    ALTER COLUMN state DROP DEFAULT,
    DROP CONSTRAINT yocto_tasks_state_check,
    DROP COLUMN lease_id,
    DROP COLUMN lease_expires_at,
    ADD COLUMN job_id bigint UNIQUE REFERENCES build_jobs (id) ON DELETE SET NULL,
    ADD COLUMN committed_lease_id bigint CHECK (committed_lease_id > 0);

-- Keep earlier attempts charged, but refund the running attempt whose lease
-- this migration invalidates. An architecture that has not elected a
-- scheduler yet starts at epoch 1, the epoch of its first election.
WITH active AS MATERIALIZED (
    SELECT id, repository_id, arch, context_id, state, max_attempts, attempt,
           format('_yocto_prepare:%s:%s', kind, id) AS job_key
    FROM yocto_preparations
    WHERE state IN ('pending', 'running')
), enqueued AS (
    INSERT INTO build_jobs (
        repository_id, arch, package_name, repo_shard_id, job_name, srcmd5,
        versrel, bcnt, epoch, kind, task_spec, max_attempts, attempt
    )
    SELECT a.repository_id, a.arch, a.job_key, p.repo_shard_id, a.job_key, c.digest,
           '', 0, COALESCE(e.epoch, 1), 'yocto_prepare', c.inputs, a.max_attempts,
           a.attempt - CASE WHEN a.state = 'running' THEN 1 ELSE 0 END
    FROM active a
    JOIN yocto_contexts c ON c.id = a.context_id
    JOIN repository_architectures ra ON ra.repository_id = a.repository_id AND ra.arch = a.arch
    JOIN repositories r ON r.id = ra.repository_id
    JOIN projects p ON p.id = r.project_id AND p.deleted_at IS NULL
    JOIN yocto_projects yp ON yp.project_id = p.id AND yp.role = 'composition'
    LEFT JOIN leader_epochs e ON e.name = 'scheduler:' || a.arch AND e.epoch > 0
    ORDER BY a.id
    RETURNING id, package_name
)
UPDATE yocto_preparations p
SET job_id = j.id, state = CASE WHEN j.id IS NULL THEN 'cancelled' END,
    attempt = CASE WHEN j.id IS NULL THEN p.attempt ELSE 0 END
FROM active a LEFT JOIN enqueued j ON j.package_name = a.job_key
WHERE p.id = a.id;

ALTER TABLE yocto_preparations
    DROP COLUMN max_attempts,
    ADD CONSTRAINT yocto_preparations_terminal_state_check CHECK (
        state IN ('succeeded', 'failed', 'cancelled') AND (state = 'cancelled' OR attempt > 0)
    ),
    ADD CONSTRAINT yocto_preparations_attempt_check CHECK (attempt >= 0),
    ADD CONSTRAINT yocto_preparations_receipt_check CHECK (
        committed_lease_id IS NULL OR (state IS NOT NULL AND attempt > 0)
    );

DROP SEQUENCE yocto_task_lease_seq;

-- Legacy installations could have more than one active resolve. Keep their
-- order and let the shared job queue own their lifecycle.
CREATE INDEX yocto_preparations_active_resolve_idx ON yocto_preparations (repository_id, arch, id DESC)
    WHERE kind = 'resolve' AND state IS NULL;

CREATE VIEW yocto_preparation_state AS
    SELECT p.id, p.kind, p.context_id, p.repository_id, p.arch, p.state, p.attempt,
           p.generation, p.settled_at, p.output, p.created_at, p.updated_at, p.job_id
    FROM yocto_preparations p
    WHERE p.state IS NOT NULL
    UNION ALL
    SELECT p.id, p.kind, p.context_id, p.repository_id, p.arch,
           CASE j.state WHEN 'scheduled' THEN 'pending' WHEN 'dispatched' THEN 'running'
                        WHEN 'building' THEN 'running' ELSE 'cancelled' END COLLATE "C",
           COALESCE(j.attempt, p.attempt), p.generation, p.settled_at, p.output,
           p.created_at, p.updated_at, p.job_id
    FROM yocto_preparations p LEFT JOIN build_jobs j ON j.id = p.job_id
    WHERE p.state IS NULL;
