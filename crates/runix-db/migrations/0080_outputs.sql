-- What a job gave to the jobs that depend on it (its `outputs:`).
ALTER TABLE jobs ADD COLUMN outputs jsonb;
