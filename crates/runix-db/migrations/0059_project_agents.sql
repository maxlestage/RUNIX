-- The projects an agent is reserved to (`acme/api`): it takes their jobs only, as it
-- does those of the organisations it is reserved to. None, with no organisation: shared.
ALTER TABLE agents ADD COLUMN projects JSONB NOT NULL DEFAULT '[]';
