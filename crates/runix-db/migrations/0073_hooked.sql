-- The repositories whose pushes the Git webhook tells, and where their branches and tags
-- were then: what moved while no server ran is known from it.
CREATE TABLE hooked (
    repository TEXT PRIMARY KEY,
    -- What the forge says with a push and Git does not (where the statuses go, the default
    -- branch).
    about JSONB NOT NULL,
    -- Where all its branches and tags were is known, and its webhook tells when they move.
    known BOOLEAN NOT NULL DEFAULT FALSE
);
CREATE TABLE heads (
    repository TEXT NOT NULL REFERENCES hooked (repository) ON DELETE CASCADE,
    reference TEXT NOT NULL,
    hash TEXT NOT NULL,
    PRIMARY KEY (repository, reference)
);
