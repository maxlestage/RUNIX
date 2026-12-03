-- How long the jobs took when they passed, machine by machine: the scheduler sends a
-- job to the free machine where it passed the fastest. Only the last runs of a job on
-- a machine are read.
CREATE TABLE job_durations (
    id         BIGSERIAL PRIMARY KEY,
    repository TEXT NOT NULL,
    pipeline   TEXT NOT NULL,
    job        TEXT NOT NULL,
    machine    TEXT NOT NULL,
    millis     BIGINT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX job_durations_job ON job_durations (repository, pipeline, job, machine, id);
