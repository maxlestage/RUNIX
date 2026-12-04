-- What the cache of a job decided: reused (from which run, shared or not), or what
-- invalidated it.
ALTER TABLE jobs ADD COLUMN cache JSONB;
