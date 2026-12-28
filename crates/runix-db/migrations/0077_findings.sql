-- What the analysis of the code found in a job (its `sarif:` steps).
ALTER TABLE jobs ADD COLUMN findings jsonb;
