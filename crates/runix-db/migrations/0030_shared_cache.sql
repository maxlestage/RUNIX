-- The shared cache: the last result of each job that keeps a cache, by repository,
-- system and architecture, as the agent that ran it recorded it. Any agent of that
-- system and architecture may reuse it when the steps and the input files are the same.
CREATE TABLE shared_cache (
    repository   TEXT NOT NULL,
    job          TEXT NOT NULL,
    platform     TEXT NOT NULL,
    architecture TEXT NOT NULL,
    entry        JSONB NOT NULL,
    recorded_at  BIGINT NOT NULL,
    PRIMARY KEY (repository, job, platform, architecture)
);
