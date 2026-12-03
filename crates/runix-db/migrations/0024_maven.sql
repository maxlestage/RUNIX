-- The Maven repository: one row per file (of an artifact, or a maven-metadata.xml,
-- which every deploy replaces). The files are in the folder of the server
-- (registry/maven); their checksums are served from these rows.
CREATE TABLE maven_files (
    path       TEXT PRIMARY KEY,
    body       JSONB NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
