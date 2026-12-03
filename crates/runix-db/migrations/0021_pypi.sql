-- The Python package index: one row per file (a wheel or a source distribution),
-- never replaced. The files are in the folder of the server (registry/pypi).
CREATE TABLE pypi_files (
    filename   TEXT PRIMARY KEY,
    project    TEXT NOT NULL,
    body       JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX pypi_files_project ON pypi_files (project);
