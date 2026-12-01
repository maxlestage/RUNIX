-- The tests of every job, as its reports gave them: the memory of the test engine.
ALTER TABLE jobs ADD COLUMN tests JSONB NOT NULL DEFAULT '[]'::jsonb;
