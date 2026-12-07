-- The projects made on the server (`runix project create`), before or beside their
-- pipelines: by the path of their repository (`acme/app`).
CREATE TABLE projects (
    name TEXT PRIMARY KEY,
    body JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
