-- Where a pipeline comes from, as far as the server saw by itself (its commit, whether its
-- workflow is that of the commit, the branch or the tag confirmed), and the provenance
-- signed when it passed. A pipeline made before has neither, and never gets one.
ALTER TABLE pipelines ADD COLUMN proven JSONB;
ALTER TABLE pipelines ADD COLUMN attested JSONB;
