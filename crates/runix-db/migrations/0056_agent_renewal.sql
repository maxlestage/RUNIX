-- An agent renews its secret: the one it used until then (previous_sha256) is still
-- accepted until it uses the new one, so a renewal lost on the way locks nobody out.
ALTER TABLE agents ADD COLUMN previous_sha256 BYTEA;
ALTER TABLE agents ADD COLUMN renewed_at BIGINT;
