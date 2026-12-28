-- The sessions of the web interface: a server that starts again, or another node of the
-- cluster, signs nobody out.
CREATE TABLE web_sessions (
    -- The SHA-256 of its cookie.
    secret BYTEA PRIMARY KEY,
    -- Who opened it.
    who JSONB NOT NULL,
    -- The SHA-256 of what it was opened with: a token, or the settings of the identity
    -- provider. It ends with it.
    opened_with BYTEA NOT NULL,
    provider BOOLEAN NOT NULL,
    until TIMESTAMPTZ NOT NULL
);
