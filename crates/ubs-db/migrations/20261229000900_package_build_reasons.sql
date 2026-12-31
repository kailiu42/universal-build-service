SET LOCAL lock_timeout = '2s';

-- Keep existing producers unmarked. Only an enqueue in the publishing
-- transaction (including its savepoints) may supply a new current reason.
ALTER TABLE build_job_producers ADD COLUMN enqueue_txid xid8;
ALTER TABLE build_job_producers ALTER COLUMN enqueue_txid SET DEFAULT pg_current_xact_id();

CREATE TABLE package_build_reasons (
    repository_id bigint NOT NULL,
    arch text COLLATE "C" NOT NULL,
    package_id bigint NOT NULL REFERENCES packages (id) ON DELETE CASCADE,
    package_name text COLLATE "C" NOT NULL,
    decision_generation bigint NOT NULL CHECK (decision_generation > 0),
    explain text NOT NULL,
    time bigint NOT NULL,
    oldsource text,
    packagechange jsonb NOT NULL CHECK (jsonb_typeof(packagechange) = 'array'),
    PRIMARY KEY (repository_id, arch, package_id, package_name),
    FOREIGN KEY (repository_id, arch) REFERENCES repository_architectures ON DELETE CASCADE
);

CREATE INDEX package_build_reasons_package_idx ON package_build_reasons (package_id);
