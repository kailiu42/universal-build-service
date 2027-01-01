SELECT domain_id AS "domain_id!", blob_sha256 AS "blob_sha256!"
FROM (
    SELECT y.domain_id, p.blob_sha256
    FROM yocto_plans p
    JOIN repositories r ON r.id = p.repository_id
    JOIN yocto_projects y ON y.project_id = r.project_id
    WHERE y.domain_id = ANY($1::bigint[]) AND p.blob_sha256 IS NOT NULL
    UNION
    SELECT d.id, q.baseline_blob_sha256
    FROM yocto_preparations q
    JOIN build_jobs j ON j.id = q.job_id
    JOIN yocto_contexts c ON c.id = q.baseline_context_id
    JOIN unnest($1::bigint[]) d(id) ON c.inputs -> 'domain_id' = to_jsonb(d.id)
    WHERE q.baseline_blob_sha256 IS NOT NULL AND q.state IS NULL
      AND j.state IN ('scheduled', 'dispatched', 'building')
) retained
WHERE $2::bigint IS NULL OR (domain_id, blob_sha256) > ($2, $3::text)
ORDER BY 1, 2
LIMIT $4
