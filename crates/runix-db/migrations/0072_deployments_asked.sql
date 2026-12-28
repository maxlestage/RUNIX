-- Whose request made a deployment, and its Idempotency-Key: written with it, all or nothing,
-- as for a pipeline (0071).
ALTER TABLE deployments ADD COLUMN asked_by TEXT;
ALTER TABLE deployments ADD COLUMN asked_key TEXT;
