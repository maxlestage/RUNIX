-- The artifacts each job kept: their names and their files (path, SHA-256, size). The
-- bytes are in the artifact store, by their SHA-256.
ALTER TABLE jobs ADD COLUMN artifacts JSONB NOT NULL DEFAULT '[]'::jsonb;
