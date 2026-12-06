-- The log of a job that ended, kept compressed: its first `lines` lines, as JSON lines
-- compressed with gzip (`raw` bytes before). Their rows in job_lines are then deleted;
-- the lines of a later attempt are added to job_lines, and packed in turn.
CREATE TABLE job_logs (
    pipeline BIGINT NOT NULL,
    index    INTEGER NOT NULL,
    lines    INTEGER NOT NULL,
    raw      BIGINT NOT NULL,
    data     BYTEA NOT NULL,
    PRIMARY KEY (pipeline, index),
    FOREIGN KEY (pipeline, index) REFERENCES jobs (pipeline, index) ON DELETE CASCADE
);
