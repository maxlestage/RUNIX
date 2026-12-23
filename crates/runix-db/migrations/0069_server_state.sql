-- What the server remembers beside its pipelines, by name: the notifications on their way,
-- the last events noticed, when each digest went.
CREATE TABLE server_state (
    name       TEXT PRIMARY KEY,
    value      JSONB NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
