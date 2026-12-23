-- The images the container and the services of a job were started from, each with its
-- digest: `[{"name": "rust:1", "digest": "sha256:…", "locked": true}]`. NULL for the jobs
-- without a container, and for those run before this column.
ALTER TABLE jobs ADD COLUMN images JSONB;
