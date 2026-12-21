-- The `Idempotency-Key` of the requests that created a pipeline: the same request sent
-- again with the same key, by the same caller, gets the same pipeline back.
CREATE TABLE idempotency_keys (
    caller TEXT NOT NULL,
    key TEXT NOT NULL,
    request_sha256 BYTEA NOT NULL,
    pipeline BIGINT NOT NULL,
    jobs INTEGER NOT NULL,
    created_at BIGINT NOT NULL,
    PRIMARY KEY (caller, key)
);
