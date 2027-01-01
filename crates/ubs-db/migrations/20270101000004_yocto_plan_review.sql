SET LOCAL lock_timeout = '5s';

ALTER TABLE yocto_preparations
    DROP CONSTRAINT yocto_tasks_check2,
    DROP CONSTRAINT yocto_tasks_generation_check,
    ADD CONSTRAINT yocto_preparations_watermark_check CHECK (
        (generation IS NULL) = (settled_at IS NULL)
        AND CASE kind
            WHEN 'plan' THEN generation IS NOT NULL AND generation > 0
            WHEN 'fetch' THEN generation IS NULL
            ELSE generation IS NULL OR generation >= 0
        END
    ),
    ADD COLUMN review_only boolean NOT NULL DEFAULT false CHECK (NOT review_only OR kind = 'plan'),
    ADD COLUMN resolved_context_id bigint CHECK (resolved_context_id IS NULL OR kind = 'resolve'),
    ADD FOREIGN KEY (resolved_context_id, repository_id, arch)
        REFERENCES yocto_contexts (id, repository_id, arch);

ALTER TABLE yocto_plans
    ADD COLUMN review_only boolean NOT NULL DEFAULT false,
    ADD COLUMN review_required boolean NOT NULL DEFAULT false,
    ADD CHECK (NOT review_only OR (NOT dispatched AND NOT review_required)),
    DROP CONSTRAINT yocto_plans_repository_id_arch_generation_key;

CREATE UNIQUE INDEX yocto_plans_dispatch_generation_idx
    ON yocto_plans (repository_id, arch, generation) WHERE NOT review_only;

CREATE UNIQUE INDEX yocto_plans_review_watermark_idx
    ON yocto_plans (repository_id, arch, generation, settled_at) WHERE review_only;

CREATE OR REPLACE VIEW yocto_preparation_state AS
    SELECT p.id, p.kind, p.context_id, p.repository_id, p.arch, p.state, p.attempt,
           p.generation, p.settled_at, p.output, p.created_at, p.updated_at, p.job_id, p.review_only
    FROM yocto_preparations p
    WHERE p.state IS NOT NULL
    UNION ALL
    SELECT p.id, p.kind, p.context_id, p.repository_id, p.arch,
           CASE j.state WHEN 'scheduled' THEN 'pending' WHEN 'dispatched' THEN 'running'
                        WHEN 'building' THEN 'running' ELSE 'cancelled' END COLLATE "C",
           COALESCE(j.attempt, p.attempt), p.generation, p.settled_at, p.output,
           p.created_at, p.updated_at, p.job_id, p.review_only
    FROM yocto_preparations p LEFT JOIN build_jobs j ON j.id = p.job_id
    WHERE p.state IS NULL;
