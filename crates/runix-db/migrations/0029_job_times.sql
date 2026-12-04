-- When each job was queued, taken by a machine and done (milliseconds since 1970): what
-- the time consumed, the queues and the capacity lost are measured from.
ALTER TABLE jobs
    ADD COLUMN queued_at BIGINT,
    ADD COLUMN started_at BIGINT,
    ADD COLUMN ended_at BIGINT;
