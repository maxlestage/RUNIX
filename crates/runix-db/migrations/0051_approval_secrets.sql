-- A secret given only to a manual job a person approved.
ALTER TABLE secrets ADD COLUMN approval BOOLEAN NOT NULL DEFAULT FALSE;
