-- An ephemeral agent leaves by itself once it ran its job: refused from then on, as a
-- revoked one, and told why.
ALTER TABLE agents ADD COLUMN left_by_itself BOOLEAN NOT NULL DEFAULT false;
