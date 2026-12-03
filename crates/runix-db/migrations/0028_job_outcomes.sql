-- The last results of each job, on any machine: the jobs that failed the most are
-- handed out first. Only the last runs of a job are kept.
CREATE TABLE job_outcomes (
    id         BIGSERIAL PRIMARY KEY,
    repository TEXT NOT NULL,
    pipeline   TEXT NOT NULL,
    job        TEXT NOT NULL,
    passed     BOOLEAN NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX job_outcomes_job ON job_outcomes (repository, pipeline, job, id);
