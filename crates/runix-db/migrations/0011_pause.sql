-- A pipeline paused: none of its jobs is handed out until it is resumed.
ALTER TABLE pipelines ADD COLUMN paused BOOLEAN NOT NULL DEFAULT false;
