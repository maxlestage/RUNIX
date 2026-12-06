-- What the steps of a job consumed on their machine: CPU time, peak memory, the size
-- of its workspace at the end (JSON, as runix_executor::Usage).
ALTER TABLE jobs ADD COLUMN usage JSONB;
