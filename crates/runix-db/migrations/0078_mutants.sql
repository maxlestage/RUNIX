-- What the tests of a job let through (its `mutants:` steps).
ALTER TABLE jobs ADD COLUMN mutants jsonb;
