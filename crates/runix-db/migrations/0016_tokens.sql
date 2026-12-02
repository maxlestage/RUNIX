-- The named tokens: their SHA-256 only, never their value, and what they are (role,
-- maker, expiry, revocation).
CREATE TABLE tokens (
    name TEXT PRIMARY KEY,
    hash BYTEA NOT NULL UNIQUE,
    body JSONB NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
