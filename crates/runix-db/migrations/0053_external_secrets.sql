-- Where a secret is kept outside RUNIX (`vault:PATH#FIELD`); empty for one set here.
ALTER TABLE secrets ADD COLUMN external TEXT NOT NULL DEFAULT '';
