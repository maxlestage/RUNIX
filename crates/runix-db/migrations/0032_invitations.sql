-- The invitations: their SHA-256 only, never their code, and what they give (role,
-- projects, expiry), who made them, and who took them.
CREATE TABLE invitations (
    id TEXT PRIMARY KEY,
    hash BYTEA NOT NULL UNIQUE,
    body JSONB NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
