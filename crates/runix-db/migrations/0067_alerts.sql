-- The alerts raised: what was wrong, since when, until when, who was on it.
CREATE TABLE alerts (
    id         BIGINT PRIMARY KEY,
    body       JSONB NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
