SET LOCAL lock_timeout = '5s';

-- Drain legacy producers during rollout. Serialize with queue writers and
-- settlement before reading either table, then fence any late Precise writes.
LOCK TABLE build_jobs, yocto_job_settlements IN SHARE ROW EXCLUSIVE MODE;

CREATE FUNCTION is_precise_yocto_job(spec jsonb, slot text) RETURNS boolean
LANGUAGE sql IMMUTABLE STRICT AS $$
    SELECT CASE WHEN spec ? 'mode' THEN spec ->> 'mode' = 'precise'
                ELSE slot ~ '^_yocto_build:[1-9][0-9]*$' END
$$;

WITH candidates AS MATERIALIZED (
    SELECT j.id, j.attempt, j.repository_id, j.arch, j.task_spec,
           p.id AS plan_id, p.context_id,
           CASE j.state
               WHEN 'scheduled' THEN j.attempt < j.max_attempts
               WHEN 'dispatched' THEN j.cancel_mode IS NULL OR j.attempt < j.max_attempts
               WHEN 'building' THEN j.cancel_mode IS NULL OR j.attempt < j.max_attempts
               ELSE j.state IN ('signing', 'finished')
           END AND COALESCE(j.cancel_mode NOT IN ('kill', 'discard'), true) AS carry_work
    FROM build_jobs j
    LEFT JOIN yocto_plans p ON (p.repository_id, p.arch) = (j.repository_id, j.arch)
        AND to_jsonb(p.id) = j.task_spec -> 'plan_id'
    WHERE j.kind = 'yocto_build' AND is_precise_yocto_job(j.task_spec, j.package_name)
      AND NOT EXISTS (SELECT FROM yocto_job_settlements s WHERE s.job_id = j.id)
      AND NOT EXISTS (SELECT FROM yocto_import_commits i WHERE i.job_id = j.id)
), receipts AS (
    -- A retirement receipt is not an import grant or a failed unit result.
    INSERT INTO yocto_job_settlements (job_id, attempt)
    SELECT id, attempt FROM candidates
    RETURNING job_id
), retired AS MATERIALIZED (
    SELECT c.* FROM candidates c JOIN receipts s ON s.job_id = c.id
), cancelled AS (
    -- Terminal states cannot be transitioned again. Keep committed staging
    -- identity so recovery can discard an aborted journal after checking its
    -- exact attempt; only an import commit marker may authorize publication.
    UPDATE build_jobs j
    SET state = 'cancelled', lease_id = NULL, lease_expires_at = NULL,
        session_id = NULL, worker_id = NULL, host_arch = NULL,
        cancel_requested_at = NULL, cancel_mode = NULL,
        result = NULL,
        failure_reason = 'yocto_precise_retired',
        finished_at = COALESCE(j.finished_at, clock_timestamp()), updated_at = clock_timestamp()
    FROM retired c
    WHERE j.id = c.id AND j.state IN ('scheduled', 'dispatched', 'building', 'signing', 'finished')
), released_reservations AS (
    DELETE FROM dispatch_reservations r USING retired c WHERE r.job_id = c.id
), released_cache_owners AS (
    DELETE FROM yocto_feed_cache_owners o USING retired c WHERE o.job_id = c.id
), wave_counts AS (
    SELECT plan_id, count(*) AS jobs FROM retired WHERE plan_id IS NOT NULL GROUP BY plan_id
), updated_waves AS (
    UPDATE yocto_plans p
    SET wave_settled_job_count = LEAST(p.dispatched_job_count, p.wave_settled_job_count + w.jobs),
        wave_completed_at = CASE WHEN p.wave_settled_job_count + w.jobs >= p.dispatched_job_count
                                 THEN clock_timestamp() END
    FROM wave_counts w
    WHERE p.id = w.plan_id AND p.wave_mode = 'precise' AND p.wave_completed_at IS NULL
), affected AS (
    SELECT repository_id, arch, count(*) AS jobs FROM retired GROUP BY repository_id, arch
), live_targets AS (
    SELECT a.repository_id, a.arch, installed.id AS current_plan_id,
           installed.context_id, installed.generation
    FROM affected a
    JOIN yocto_targets t USING (repository_id, arch)
    JOIN repository_architectures ra USING (repository_id, arch)
    JOIN repositories r ON r.id = a.repository_id
    JOIN projects p ON p.id = r.project_id AND p.deleted_at IS NULL
    JOIN yocto_projects yp ON yp.project_id = p.id AND yp.role = 'composition'
    LEFT JOIN yocto_plans installed ON installed.id = t.current_plan_id
    LEFT JOIN yocto_planning_cursors pc
        ON (pc.repository_id, pc.arch) = (a.repository_id, a.arch)
    WHERE pc.effective_context_id IS NULL OR installed.id IS NULL
       OR pc.effective_context_id = installed.context_id
), carried AS MATERIALIZED (
    SELECT c.id, c.repository_id, c.arch, c.plan_id, c.task_spec, l.current_plan_id, l.generation
    FROM retired c JOIN live_targets l USING (repository_id, arch)
    -- Intentional cancellation or an already exhausted attempt is not new work.
    WHERE c.carry_work AND (l.current_plan_id IS NULL OR c.context_id = l.context_id)
), pending AS (
    -- One generation per target, not one per cancelled singleton. Reuse a
    -- newer pending generation; the settlement watermark invalidates old plans.
    SELECT repository_id, arch, COALESCE(generation, 0) + 1 AS generation
    FROM carried GROUP BY repository_id, arch, generation
), advanced AS (
    UPDATE yocto_targets t
    SET settle_seq = t.settle_seq + a.jobs,
        requested_generation = GREATEST(t.requested_generation, pending.generation)
    FROM affected a LEFT JOIN pending USING (repository_id, arch)
    WHERE (t.repository_id, t.arch) = (a.repository_id, a.arch)
    RETURNING t.repository_id, t.arch, t.requested_generation
), restored AS (
    -- Precise enqueue consumed per-unit rebuilds. Recover only a pinned member
    -- explicitly forced by PN, never matching an arbitrary PN in another plan.
    -- A surviving request already expresses the intent (and may be newer).
    INSERT INTO yocto_rebuild_requests (repository_id, arch, unit, generation)
    SELECT DISTINCT c.repository_id, c.arch, m.unit, a.requested_generation
    FROM carried c JOIN advanced a USING (repository_id, arch)
    JOIN yocto_job_units m ON m.job_id = c.id AND m.plan_id = c.plan_id
    JOIN yocto_plan_units original ON (original.plan_id, original.unit) = (m.plan_id, m.unit)
    JOIN yocto_plan_units installed ON installed.plan_id = c.current_plan_id
        AND (installed.unit, installed.pn) = (original.unit, original.pn)
    WHERE (c.task_spec -> 'ignore_sstate') @> jsonb_build_array(original.pn)
    ON CONFLICT (repository_id, arch, unit) DO NOTHING
)
SELECT pg_notify('ubs_dispatch', format('yocto:%s:%s', arch, repository_id)) FROM advanced;

-- Terminal records remain readable/writable by retention and historical
-- tooling, but no producer may create or reactivate executable Precise work.
CREATE FUNCTION reject_live_precise_yocto_job() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.kind = 'yocto_build' AND NEW.state NOT IN ('done', 'cancelled', 'failed')
       AND is_precise_yocto_job(NEW.task_spec, NEW.package_name) THEN
        RAISE check_violation USING CONSTRAINT = 'build_jobs_yocto_precise_retired',
            MESSAGE = 'live Precise Yocto jobs have been retired';
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER build_jobs_yocto_precise_retired BEFORE INSERT OR UPDATE ON build_jobs
    FOR EACH ROW EXECUTE FUNCTION reject_live_precise_yocto_job();
