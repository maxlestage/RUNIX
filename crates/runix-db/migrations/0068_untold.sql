-- What the Git forge has not taken yet of the end of a pipeline (its status, its comment),
-- told again when the server starts or the forge is back; and what its comment says of the
-- pull request: the branch it targets and what it changes.
ALTER TABLE pipelines ADD COLUMN untold_status BOOLEAN NOT NULL DEFAULT false;
ALTER TABLE pipelines ADD COLUMN untold_comment BOOLEAN NOT NULL DEFAULT false;
ALTER TABLE pipelines ADD COLUMN proposal JSONB;
