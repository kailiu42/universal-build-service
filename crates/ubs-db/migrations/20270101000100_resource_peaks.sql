SET LOCAL lock_timeout = '2s';

DROP TABLE sizing_pool_states;
DROP TABLE dispatch_reservations;

-- Clear the scheduler's former 10-bit critical-path bucket without changing
-- its priority, load, source-change, or wait fields. Active jobs may requeue.
UPDATE build_jobs
SET dispatch_score = (dispatch_score::bigint & ~134086656::bigint)::double precision
WHERE kind = 'package' AND state IN ('scheduled', 'dispatched', 'building')
  AND CASE WHEN dispatch_score BETWEEN 0 AND 4503599627370495
                AND dispatch_score = trunc(dispatch_score)
           THEN (dispatch_score::bigint & 134086656::bigint) <> 0 END;

UPDATE build_jobs
SET resource_grant = resource_grant - ARRAY['mode', 'shadow', 'decision']
WHERE resource_grant ?| ARRAY['mode', 'shadow', 'decision'];

ALTER TABLE build_jobs
    DROP COLUMN weak_retry_used,
    DROP COLUMN race_retry_used,
    DROP COLUMN retry_jobs_cap,
    DROP COLUMN tail_seconds;

CREATE INDEX build_jobs_package_dispatch_status_idx
    ON build_jobs (repository_id, arch, package_name,
        (state IN ('scheduled', 'dispatched', 'building')) DESC, id DESC)
    WHERE kind = 'package';

ALTER TABLE build_resource_telemetry
    ADD COLUMN kind text NOT NULL DEFAULT 'package' CHECK (kind IN ('package', 'yocto_build')),
    ADD COLUMN resolution_reason text;

-- A retained job is authoritative. If it was purged, use the reserved
-- synthetic name that older Yocto submissions stored in the shared table.
UPDATE build_resource_telemetry t
SET kind = 'yocto_build'
WHERE starts_with(package_name, '_yocto_build:')
  AND NOT EXISTS (SELECT FROM build_jobs j WHERE j.id = t.job_id AND j.kind = 'package');

UPDATE build_resource_telemetry
SET failure_class = 'other'
WHERE failure_class NOT IN ('memory_strong', 'disk_strong', 'other')
   OR (execution_class = 'kvm' AND failure_class IN ('memory_strong', 'disk_strong'));

-- Historical KVM counters described QEMU/the host, not the build in its guest.
UPDATE build_resource_telemetry
SET working_set_peak = NULL, memory_peak = NULL, disk_peak = NULL, oom_kills = NULL,
    metadata = metadata - ARRAY['log_features', 'memory_psi_some_us', 'memory_psi_full_us',
                                'io_psi_some_us', 'io_psi_full_us']
WHERE execution_class = 'kvm';

UPDATE build_resource_telemetry
SET metadata = metadata - 'log_features'
WHERE metadata ? 'log_features';

ALTER TABLE package_resource_profiles
    ADD COLUMN kind text NOT NULL DEFAULT 'package' CHECK (kind IN ('package', 'yocto_build')),
    ADD COLUMN memory_peak bigint CHECK (memory_peak >= 0),
    ADD COLUMN disk_peak bigint CHECK (disk_peak >= 0),
    DROP CONSTRAINT package_resource_profiles_pkey,
    DROP CONSTRAINT package_resource_profiles_repository_id_fkey,
    ADD PRIMARY KEY (repository_id, arch, package_name, kind);

-- Job-first commits must not obtain a repository row lock after owning a job:
-- repository deletion cascades to the job rows before clearing this history.
CREATE OR REPLACE FUNCTION delete_repository_resource_telemetry() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM build_resource_telemetry WHERE repository_id = OLD.id;
    DELETE FROM package_resource_profiles WHERE repository_id = OLD.id;
    RETURN OLD;
END;
$$;

-- The saved raw samples respect profile resets; fold in only pending history
-- because a reset could have marked older telemetry as consumed.
WITH known AS (
    SELECT p.repository_id, p.arch, p.package_name,
           coalesce(j.kind, CASE WHEN starts_with(p.package_name, '_yocto_build:')
                                THEN 'yocto_build' ELSE 'package' END) AS kind,
           (s.sample ->> 'memory_peak')::bigint AS memory_peak,
           (s.sample ->> 'disk_peak')::bigint AS disk_peak
    FROM package_resource_profiles p
    CROSS JOIN LATERAL jsonb_array_elements(
        CASE WHEN jsonb_typeof(p.samples) = 'array' THEN p.samples ELSE '[]' END
    ) s(sample)
    LEFT JOIN build_jobs j ON j.id = (s.sample ->> 'job_id')::bigint
    WHERE s.sample ->> 'outcome' = 'succeeded'
      AND s.sample ->> 'execution_class' IN ('container', 'kata')
      AND jsonb_typeof(s.sample -> 'grant') = 'object'
    UNION ALL
    SELECT t.repository_id, t.arch, t.package_name, t.kind, t.memory_peak, t.disk_peak
    FROM build_resource_telemetry t JOIN repositories r ON r.id = t.repository_id
    WHERE NOT t.folded AND t.outcome = 'succeeded' AND t.execution_class IN ('container', 'kata')
      AND jsonb_typeof(t.resource_grant) = 'object'
)
INSERT INTO package_resource_profiles
    (repository_id, arch, package_name, kind, model_version, samples, memory_peak, disk_peak)
SELECT repository_id, arch, package_name, kind, 0, '[]', max(memory_peak), max(disk_peak)
FROM known
WHERE memory_peak IS NOT NULL OR disk_peak IS NOT NULL
GROUP BY repository_id, arch, package_name, kind
ON CONFLICT (repository_id, arch, package_name, kind) DO UPDATE SET
    memory_peak = EXCLUDED.memory_peak, disk_peak = EXCLUDED.disk_peak;

DELETE FROM package_resource_profiles WHERE memory_peak IS NULL AND disk_peak IS NULL;

ALTER TABLE package_resource_profiles
    ADD CHECK (memory_peak IS NOT NULL OR disk_peak IS NOT NULL),
    DROP COLUMN model_version,
    DROP COLUMN samples,
    DROP COLUMN serial_ms,
    DROP COLUMN parallel_ms,
    DROP COLUMN mem_base,
    DROP COLUMN mem_per_job,
    DROP COLUMN disk_bound,
    DROP COLUMN mem_floor,
    DROP COLUMN race_cap,
    DROP COLUMN confidence,
    DROP COLUMN updated_at;

ALTER TABLE build_resource_telemetry
    DROP COLUMN shadow_grant,
    DROP COLUMN decision,
    DROP COLUMN evidence,
    DROP COLUMN quality,
    DROP COLUMN folded,
    DROP COLUMN worker_pool,
    DROP COLUMN sizing_mode;
