-- What the server looks for in the log of a job without anyone reading it (the time its
-- steps took, whether it held a credential), and of how many of its lines: the log itself
-- is read when someone asks for it, no longer when the server starts.
ALTER TABLE job_logs ADD COLUMN said JSONB;
