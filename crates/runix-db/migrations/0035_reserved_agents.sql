-- The organisations an agent is reserved to: it takes their jobs only. None: it is shared.
ALTER TABLE agents ADD COLUMN organisations JSONB NOT NULL DEFAULT '[]';
