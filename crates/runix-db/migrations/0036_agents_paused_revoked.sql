-- An agent paused takes no new job (it finishes those it runs); an agent revoked is
-- refused from then on, its secret kept so that it is told so.
ALTER TABLE agents ADD COLUMN paused BOOLEAN NOT NULL DEFAULT false;
ALTER TABLE agents ADD COLUMN revoked_at BIGINT;
