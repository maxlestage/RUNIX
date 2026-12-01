-- The releases: their version, their state (draft, published, unpublished), their
-- notes, assets (with their SHA-256) and provenance, as one document each.
CREATE TABLE releases (
    version    TEXT PRIMARY KEY,
    body       JSONB NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
