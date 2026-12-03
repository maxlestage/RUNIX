-- The container registry: the manifests pushed to each repository (their digest, media
-- type, size and tags, who pushed them and when). The manifests and the blobs themselves
-- are files in the folder of the server (registry/oci), named by their digest.
CREATE TABLE images (
    repository TEXT NOT NULL,
    digest     TEXT NOT NULL,
    body       JSONB NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (repository, digest)
);
