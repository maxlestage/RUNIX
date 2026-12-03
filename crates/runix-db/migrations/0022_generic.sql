-- The generic packages: one row per file, under a package and a version, never
-- replaced. The files are in the folder of the server (registry/generic).
CREATE TABLE generic_files (
    package    TEXT NOT NULL,
    version    TEXT NOT NULL,
    file       TEXT NOT NULL,
    body       JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (package, version, file)
);
