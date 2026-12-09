-- The jobs a secret is given to (globs on their id, JSON): every job that names it when
-- empty.
ALTER TABLE secrets ADD COLUMN jobs JSONB NOT NULL DEFAULT '[]'::jsonb;
