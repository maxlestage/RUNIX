-- Stops at the first line that fails: psql --set ON_ERROR_STOP=1.
SELECT 1 / (sum(cents) = 449)::int AS both_are_there FROM products;

DO $$ BEGIN
    INSERT INTO products VALUES ('paper', -1);
    RAISE EXCEPTION 'a price below nothing was taken';
EXCEPTION WHEN check_violation THEN NULL;
END $$;
