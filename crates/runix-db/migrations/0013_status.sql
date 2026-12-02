-- Where the status of a pipeline is reported on its commit, at the Git forge.
ALTER TABLE pipelines ADD COLUMN status_url TEXT;
