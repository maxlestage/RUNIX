-- The security policies changed while the server runs, by name: they win over those it
-- started with (`--require-sbom`, `--block-vulnerabilities`…).
CREATE TABLE policies (
    name TEXT PRIMARY KEY,
    value JSONB NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
