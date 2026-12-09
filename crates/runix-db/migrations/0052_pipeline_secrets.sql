-- The pipelines a secret is given to (globs on their name, JSON): every pipeline of its
-- repository when empty.
ALTER TABLE secrets ADD COLUMN pipelines JSONB NOT NULL DEFAULT '[]'::jsonb;
