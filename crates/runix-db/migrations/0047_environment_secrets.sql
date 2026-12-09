-- The environment a secret belongs to ('' for none): given only to the deployments to
-- it. The same name can be a secret of the repository and of each environment.
ALTER TABLE secrets ADD COLUMN environment TEXT NOT NULL DEFAULT '';
ALTER TABLE secrets DROP CONSTRAINT secrets_pkey;
ALTER TABLE secrets ADD PRIMARY KEY (repository, name, environment);
