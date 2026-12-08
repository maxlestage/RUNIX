-- The toolchains a job was given, each with the version its workflow asked for and the
-- one installed (JSON, as a list of runix_executor::UsedToolchain): what a replay
-- installs again.
ALTER TABLE jobs ADD COLUMN toolchains JSONB;
