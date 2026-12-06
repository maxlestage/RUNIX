-- When each line of a log was written (milliseconds since 1970): by the machine that
-- ran the job for its own lines, by the server for those it adds.
ALTER TABLE job_lines ADD COLUMN at BIGINT;
