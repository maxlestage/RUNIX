-- The code coverage of a job, as its reports gave it.
ALTER TABLE jobs ADD COLUMN coverage JSONB;
