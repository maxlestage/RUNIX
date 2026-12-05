-- The SHA-256 of the text of the workflow a pipeline was made of (submitted, or read
-- from its commit): a change of the workflow of a repository goes into the audit trail.
ALTER TABLE pipelines ADD COLUMN workflow TEXT;
