-- The machines that hold the cache of a job: the scheduler sends the job there first,
-- where its result may be reused. Kept as long as the cache of an agent keeps it.
CREATE TABLE job_caches (
    repository TEXT NOT NULL,
    pipeline   TEXT NOT NULL,
    job        TEXT NOT NULL,
    machine    TEXT NOT NULL,
    kept_at    BIGINT NOT NULL,
    PRIMARY KEY (repository, pipeline, job, machine)
);
