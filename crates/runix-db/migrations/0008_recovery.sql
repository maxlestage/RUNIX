-- How many lines of its log a job received from the agent of its current attempt: a
-- batch the agent sends again (its answer lost, the server restarted) is kept once.
ALTER TABLE jobs ADD COLUMN received BIGINT NOT NULL DEFAULT 0;
