-- The pipelines too old go: PostgreSQL then looks for those that replay each of them.
CREATE INDEX pipelines_replay_of ON pipelines (replay_of) WHERE replay_of IS NOT NULL;
