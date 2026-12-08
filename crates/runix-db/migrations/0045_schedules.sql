-- The schedules of `trigger: cron:`, by repository and branch: those of the workflow
-- the last push to the branch brought, and the minute each last started a pipeline.
CREATE TABLE schedules (
    repository TEXT NOT NULL,
    branch TEXT NOT NULL,
    body JSONB NOT NULL,
    PRIMARY KEY (repository, branch)
);
