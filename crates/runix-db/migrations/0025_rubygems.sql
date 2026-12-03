-- The RubyGems repository: one row per pushed gem (a version, for a platform), never
-- replaced. The .gem files are in the folder of the server (registry/rubygems).
CREATE TABLE rubygems (
    file       TEXT PRIMARY KEY,
    name       TEXT NOT NULL,
    body       JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX rubygems_name ON rubygems (name);
