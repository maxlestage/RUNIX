-- An `Idempotency-Key` now holds for every request of the API that changes something,
-- not only for a new pipeline: the answer of the request is kept (its status, its type,
-- its body), and given again to the same request sent again.
CREATE TABLE idempotent_answers (
    caller TEXT NOT NULL,
    key TEXT NOT NULL,
    request_sha256 BYTEA NOT NULL,
    status INTEGER NOT NULL,
    content_type TEXT NOT NULL,
    body BYTEA NOT NULL,
    created_at BIGINT NOT NULL,
    PRIMARY KEY (caller, key)
);

-- The keys kept so far were of new pipelines. Their requests were hashed another way:
-- sent again, such a request is refused as another one (422) rather than run again.
INSERT INTO idempotent_answers (caller, key, request_sha256, status, content_type, body, created_at)
SELECT caller, key, request_sha256, 200, 'application/json',
       convert_to(json_build_object('pipeline', pipeline, 'jobs', jobs)::text, 'UTF8'),
       created_at
FROM idempotency_keys;

DROP TABLE idempotency_keys;
