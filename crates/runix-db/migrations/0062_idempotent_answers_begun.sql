-- A request sent with an `Idempotency-Key` is written before it is done, without an
-- answer (`status` is null), and its answer once it is: a server stopped in between
-- knows, started again, that the request was begun.
ALTER TABLE idempotent_answers ALTER COLUMN status DROP NOT NULL;

-- What the request was on, as the audit trail said it (`pipeline 12`).
ALTER TABLE idempotent_answers ADD COLUMN object TEXT;

-- The oldest are forgotten by their date.
CREATE INDEX idempotent_answers_created_at ON idempotent_answers (created_at);
