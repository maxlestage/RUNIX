-- The npm registry: one document per package (its versions as published, its
-- dist-tags, when and by whom each version was published). The tarballs are files in
-- the folder of the server (registry/npm).
CREATE TABLE npm_packages (
    name       TEXT PRIMARY KEY,
    body       JSONB NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
