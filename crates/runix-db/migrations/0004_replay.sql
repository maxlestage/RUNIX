-- A replay points to the pipeline it replays; every job keeps the system and the tools
-- (with their versions) of the machine that ran it, to compare a replay with its
-- original.
ALTER TABLE pipelines ADD COLUMN replay_of BIGINT REFERENCES pipelines (id);
ALTER TABLE jobs ADD COLUMN tools JSONB NOT NULL DEFAULT '[]'::jsonb;
