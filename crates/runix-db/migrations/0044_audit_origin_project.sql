-- Where each action of the audit trail came through (api, cli, web, webhook, agent),
-- and the project it is about, when it is about one.
ALTER TABLE audit ADD COLUMN origin TEXT NOT NULL DEFAULT '';
ALTER TABLE audit ADD COLUMN project TEXT;
CREATE INDEX audit_project ON audit (lower(project), id);
