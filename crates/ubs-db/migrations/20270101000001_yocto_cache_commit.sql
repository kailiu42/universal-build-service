SET LOCAL lock_timeout = '5s';

CREATE TABLE yocto_build_cache_commits (
    job_id bigint NOT NULL REFERENCES build_jobs (id) ON DELETE CASCADE,
    attempt integer NOT NULL CHECK (attempt > 0),
    lease_id bigint NOT NULL CHECK (lease_id > 0),
    digest bytea NOT NULL CHECK (octet_length(digest) = 32),
    PRIMARY KEY (job_id, attempt, lease_id)
);

-- Holds the feed's place while no database transaction is open. The owner
-- must still have the matching active build lease; stale rows can be reclaimed.
CREATE TABLE yocto_feed_cache_owners (
    domain_id bigint PRIMARY KEY REFERENCES yocto_domains (id) ON DELETE CASCADE,
    job_id bigint NOT NULL REFERENCES build_jobs (id) ON DELETE CASCADE,
    attempt integer NOT NULL CHECK (attempt > 0),
    lease_id bigint NOT NULL CHECK (lease_id > 0)
);

CREATE INDEX yocto_feed_cache_owners_job_idx ON yocto_feed_cache_owners (job_id);
