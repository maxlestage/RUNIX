-- What each action of the audit trail was (`token.revoke`…) and on what (`token ci-bot`),
-- and the time, by which it is searched, exported and expired.
ALTER TABLE audit ADD COLUMN action TEXT NOT NULL DEFAULT '';
ALTER TABLE audit ADD COLUMN object TEXT;
CREATE INDEX audit_at ON audit (at);
