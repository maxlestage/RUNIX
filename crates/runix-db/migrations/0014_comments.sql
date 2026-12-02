-- Where the comment of a pull request's pipeline goes, at the Git forge.
ALTER TABLE pipelines ADD COLUMN comments_url TEXT;
