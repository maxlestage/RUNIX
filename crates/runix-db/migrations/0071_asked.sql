-- Whose request made a pipeline, and its Idempotency-Key: written with it, all or nothing. A
-- server killed before it answered knows, started again, whether that request was done.
ALTER TABLE pipelines ADD COLUMN asked_by TEXT;
ALTER TABLE pipelines ADD COLUMN asked_key TEXT;
