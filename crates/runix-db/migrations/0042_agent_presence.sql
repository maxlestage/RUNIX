-- The periods an agent was online, [from, to) in milliseconds since 1970: its
-- availability over a period, and how much of its capacity its jobs used.
ALTER TABLE agents ADD COLUMN presence JSONB NOT NULL DEFAULT '[]';
