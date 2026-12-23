-- The lines of a job that runs, as they come: those written at once are one row, JSON lines
-- compressed with gzip (`raw` bytes before), numbered from `first`. A row for each line,
-- in job_lines, took fifty times as long, and every request waited for it; the lines
-- written there before are still read. Once the job ended, all of them join job_logs.
CREATE TABLE job_chunks (
    pipeline BIGINT NOT NULL,
    index    INTEGER NOT NULL,
    first    INTEGER NOT NULL,
    lines    INTEGER NOT NULL,
    raw      BIGINT NOT NULL,
    data     BYTEA NOT NULL,
    PRIMARY KEY (pipeline, index, first),
    FOREIGN KEY (pipeline, index) REFERENCES jobs (pipeline, index) ON DELETE CASCADE
);
