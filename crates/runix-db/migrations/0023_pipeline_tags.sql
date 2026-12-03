-- The Git tag a pipeline runs for, if any: its releases carry it.
ALTER TABLE pipelines ADD COLUMN tag TEXT;
