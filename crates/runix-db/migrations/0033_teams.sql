-- The teams: a role and its projects, which the tokens of their members take.
CREATE TABLE teams (
    name TEXT PRIMARY KEY,
    body JSONB NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
