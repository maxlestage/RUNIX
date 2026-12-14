-- A pipeline of a pull request from a fork that waits for an approval (--approve-forks):
-- none of its jobs run until someone with the approve permission approves it.
ALTER TABLE pipelines ADD COLUMN held BOOLEAN NOT NULL DEFAULT false;
