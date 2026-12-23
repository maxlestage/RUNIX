-- A pipeline run again in part, or on a machine chosen for it: `{"job": 2, "away_from":
-- ["a"], "automatic": true}`, the second build of a `reproducible:` job. NULL for any
-- other.
ALTER TABLE pipelines ADD COLUMN rebuild JSONB;
-- Whether the agent of a `reproducible:` job said that it built it from nothing.
ALTER TABLE jobs ADD COLUMN clean BOOLEAN NOT NULL DEFAULT FALSE;
