-- The Cargo registry: every version of every crate published, as the line of its index
-- (dependencies, features, checksum, yanked or not), with who published it and when.
-- The .crate files themselves are in the folder of the server (registry/cargo).
CREATE TABLE crates (
    name       TEXT NOT NULL,
    version    TEXT NOT NULL,
    body       JSONB NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (name, version)
);
