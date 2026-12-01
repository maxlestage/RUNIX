-- The secrets, sealed (AES-256-GCM): never their value in clear.
CREATE TABLE secrets (
    repository TEXT NOT NULL,
    name       TEXT NOT NULL,
    branches   JSONB NOT NULL DEFAULT '[]'::jsonb,
    nonce      BYTEA NOT NULL CHECK (octet_length(nonce) = 12),
    ciphertext BYTEA NOT NULL,
    updated_at BIGINT NOT NULL,
    PRIMARY KEY (repository, name)
);

-- The branch a pipeline runs for: the secrets scoped to branches depend on it.
ALTER TABLE pipelines ADD COLUMN branch TEXT;
