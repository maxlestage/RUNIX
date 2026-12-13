-- The incidents of the deployments: a deployment that failed, and what followed.
CREATE TABLE incidents (
    id         BIGINT PRIMARY KEY,
    body       JSONB NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
