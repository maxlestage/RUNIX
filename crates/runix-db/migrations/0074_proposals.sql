-- The open pull requests of the repositories whose Git webhook tells of them, and where
-- each was then: what was opened, updated or closed while no server ran is known from it.
CREATE TABLE proposals (
    repository TEXT NOT NULL REFERENCES hooked (repository) ON DELETE CASCADE,
    number BIGINT NOT NULL,
    -- The repository it comes from (that one, or a fork).
    source TEXT NOT NULL,
    hash TEXT NOT NULL,
    PRIMARY KEY (repository, number)
);
-- All its open pull requests are known, and its webhook tells when they change.
ALTER TABLE hooked ADD COLUMN proposals_known BOOLEAN NOT NULL DEFAULT FALSE;
