-- Stop preparation writers before cutover: legacy fetches do not record
-- which plan their existing queue entry (or live worker) selected.
SET LOCAL lock_timeout = '5s';

ALTER TABLE yocto_preparations
    ADD COLUMN baseline_plan_id bigint CHECK (baseline_plan_id > 0),
    ADD COLUMN baseline_context_id bigint,
    ADD COLUMN baseline_blob_sha256 text COLLATE "C" CHECK (baseline_blob_sha256 ~ '^[0-9a-f]{64}$'),
    ADD COLUMN baseline_sigdata_sha256 text COLLATE "C" CHECK (baseline_sigdata_sha256 ~ '^[0-9a-f]{64}$'),
    ADD FOREIGN KEY (baseline_context_id, repository_id, arch)
        REFERENCES yocto_contexts (id, repository_id, arch),
    ADD CONSTRAINT yocto_preparations_baseline_check CHECK (
        (baseline_plan_id IS NULL) = (baseline_context_id IS NULL)
        AND (baseline_plan_id IS NULL) = (baseline_blob_sha256 IS NULL)
        AND (baseline_sigdata_sha256 IS NULL OR baseline_plan_id IS NOT NULL)
        AND (baseline_plan_id IS NULL OR kind IN ('plan', 'fetch'))
        AND (baseline_context_id IS NULL OR (kind = 'plan' AND NOT review_only)
             OR baseline_context_id = context_id)
    );

-- A review already identifies its unique primary generation and exact context.
-- Bind it only if that original primary is still current. Do not infer a prior
-- attribution plan for legacy non-review planning; it can run without one.
UPDATE yocto_preparations q
SET baseline_plan_id = p.id, baseline_context_id = p.context_id,
    baseline_blob_sha256 = p.blob_sha256,
    baseline_sigdata_sha256 = CASE
        WHEN receipt.state = 'succeeded' AND receipt.output ->> 'blob_sha256' = p.blob_sha256
             AND receipt.output #> '{stats,context_id}' = to_jsonb(p.context_id)
             AND jsonb_typeof(receipt.output #> '{stats,attribution,sigdata_sha256}') = 'string'
             AND receipt.output #>> '{stats,attribution,sigdata_sha256}' ~ '^[0-9a-f]{64}$'
        THEN receipt.output #>> '{stats,attribution,sigdata_sha256}'
    END
FROM yocto_targets t
JOIN yocto_plans p ON p.id = t.current_plan_id
JOIN yocto_preparations receipt ON receipt.id = p.task_id
WHERE (q.repository_id, q.arch) = (t.repository_id, t.arch)
  AND q.review_only AND q.state IS NULL
  AND q.generation = p.generation AND q.context_id = p.context_id
  AND q.generation = t.requested_generation AND q.settled_at = t.settle_seq
  AND p.blob_sha256 IS NOT NULL AND NOT p.review_only
  AND p.created_at <= q.created_at AND p.review_required
  AND EXISTS (SELECT 1 FROM build_jobs j WHERE j.id = q.job_id
              AND j.state IN ('scheduled', 'dispatched', 'building'));

-- Invalidate unbound fetch/review leases rather than making an ambiguous
-- queue entry appear to belong to a possibly newer, same-context plan.
-- The scheduler can enqueue a fresh preparation; terminal receipts stay intact.
WITH obsolete AS (
    UPDATE build_jobs j
    SET state = 'cancelled', lease_id = NULL, lease_expires_at = NULL,
        session_id = NULL, worker_id = NULL, host_arch = NULL,
        cancel_requested_at = NULL, cancel_mode = NULL,
        finished_at = clock_timestamp(), updated_at = clock_timestamp()
    FROM yocto_preparations q
    WHERE q.job_id = j.id AND q.state IS NULL AND q.baseline_plan_id IS NULL
      AND j.kind = 'yocto_prepare' AND j.state IN ('scheduled', 'dispatched', 'building')
      AND (q.kind = 'fetch' OR q.review_only)
    RETURNING q.id, q.repository_id, q.arch, j.attempt
), cancelled AS (
    UPDATE yocto_preparations q
    SET state = 'cancelled', attempt = o.attempt, output = '{"code":"baseline_unbound"}',
        updated_at = clock_timestamp()
    FROM obsolete o
    WHERE q.id = o.id
    RETURNING o.repository_id, o.arch
)
SELECT pg_notify('ubs_dispatch', format('yocto:%s:%s', arch, repository_id))
FROM (SELECT DISTINCT arch, repository_id FROM cancelled) targets;

-- The ID is deliberately not a foreign key to plans: completed receipts keep
-- their identity after pruning. Pruning pins the referenced plan while live.
CREATE INDEX yocto_preparations_baseline_idx ON yocto_preparations (baseline_plan_id)
    WHERE baseline_plan_id IS NOT NULL;

CREATE FUNCTION reject_yocto_baseline_update() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE check_violation USING MESSAGE = 'Yocto preparation baseline is immutable';
END;
$$;

CREATE TRIGGER yocto_preparations_baseline_immutable
    BEFORE UPDATE OF baseline_plan_id, baseline_context_id, baseline_blob_sha256,
        baseline_sigdata_sha256 ON yocto_preparations
    FOR EACH ROW EXECUTE FUNCTION reject_yocto_baseline_update();
