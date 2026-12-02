-- Where the code of a pipeline comes from: the pull request it tests, and whether that
-- pull request comes from a fork (then no secret is given to it).
ALTER TABLE pipelines ADD COLUMN pull_request BIGINT;
ALTER TABLE pipelines ADD COLUMN fork BOOLEAN NOT NULL DEFAULT false;
