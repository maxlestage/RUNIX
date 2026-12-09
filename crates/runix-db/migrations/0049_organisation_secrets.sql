-- The organisation a secret belongs to ('' for none; its repository is then ''): given
-- to the pipelines of all its repositories.
ALTER TABLE secrets ADD COLUMN organisation TEXT NOT NULL DEFAULT '';
ALTER TABLE secrets DROP CONSTRAINT secrets_pkey;
ALTER TABLE secrets ADD PRIMARY KEY (repository, organisation, name, environment);
