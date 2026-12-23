-- What the server changed of an agent (its tags, its reservations, its group, its
-- capacity), kept apart from what its machine registered: registered again, it keeps
-- them, and one given back is what the machine says again.
ALTER TABLE agents ADD COLUMN settings JSONB NOT NULL DEFAULT '{}';
-- The runner groups: machines reserved or paused together. Which group an agent is in is
-- in its settings.
CREATE TABLE runner_groups (
    name TEXT PRIMARY KEY,
    organisations JSONB NOT NULL DEFAULT '[]',
    projects JSONB NOT NULL DEFAULT '[]',
    paused BOOLEAN NOT NULL DEFAULT FALSE,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
