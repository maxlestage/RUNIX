-- The state of a RUNIX server: the agents that registered, the pipelines submitted,
-- their jobs and the lines of their logs.

CREATE TABLE agents (
    id            TEXT PRIMARY KEY,
    -- The order of registration: agent-1, agent-2…
    seq           BIGINT NOT NULL UNIQUE,
    name          TEXT NOT NULL,
    -- Only the SHA-256 of the secret of the agent is kept.
    secret_sha256 BYTEA NOT NULL UNIQUE CHECK (octet_length(secret_sha256) = 32),
    profile       JSONB NOT NULL,
    capacity      INTEGER NOT NULL CHECK (capacity > 0),
    registered_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE pipelines (
    id           BIGINT PRIMARY KEY,
    name         TEXT NOT NULL,
    repository   TEXT NOT NULL,
    revision     TEXT NOT NULL,
    -- The plan, as it was made when the pipeline was submitted.
    plan         JSONB NOT NULL,
    approve      JSONB NOT NULL,
    submitted_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE jobs (
    pipeline   BIGINT NOT NULL REFERENCES pipelines (id) ON DELETE CASCADE,
    -- The index of the job in the plan.
    index      INTEGER NOT NULL,
    job_id     TEXT NOT NULL,
    state      JSONB NOT NULL,
    agent_id   TEXT REFERENCES agents (id),
    agent_name TEXT,
    attempts   INTEGER NOT NULL DEFAULT 0,
    waiting    TEXT,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (pipeline, index)
);

CREATE TABLE job_lines (
    pipeline BIGINT NOT NULL,
    index    INTEGER NOT NULL,
    -- The number of the line in the log of the job, from 0.
    line     INTEGER NOT NULL,
    stream   TEXT NOT NULL,
    text     TEXT NOT NULL,
    PRIMARY KEY (pipeline, index, line),
    FOREIGN KEY (pipeline, index) REFERENCES jobs (pipeline, index) ON DELETE CASCADE
);
