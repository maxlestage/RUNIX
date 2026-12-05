-- The quotas of the organisations changed while the server runs: they win over those it
-- started with (`--quota`). No number: no quota, even if the server started with one.
CREATE TABLE quotas (
    organisation TEXT PRIMARY KEY,
    jobs INTEGER,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
