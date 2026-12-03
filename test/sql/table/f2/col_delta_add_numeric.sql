-- A numeric column added without a rewrite is missing from the parts written before it: the column deltas of an UPDATE hold its scaled integers at the scale of the column, read back
-- as they were written, and a later ALTER COLUMN TYPE folds the chains into the parts before the kind of the column changes (a record keeps the kind it was written in).
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;

CREATE TABLE an (k int PRIMARY KEY, a int NOT NULL) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO an SELECT g, g FROM generate_series(1, 2000) g;
VACUUM (FREEZE) an;
ALTER TABLE an ADD COLUMN y numeric(10, 2);
UPDATE an SET y = 12.34 WHERE k <= 3;
UPDATE an SET y = -0.05 WHERE k = 1999;
SELECT k, y FROM an WHERE k <= 4 OR k = 1999 ORDER BY k;
SELECT sum(y), count(y) FROM an;

-- the transaction that wrote the records cannot change the kind they were written in
BEGIN;
UPDATE an SET y = 1.5 WHERE k = 4;
ALTER TABLE an ALTER COLUMN y TYPE numeric;
ROLLBACK;

ALTER TABLE an ALTER COLUMN y TYPE numeric;
SELECT k, y FROM an WHERE k <= 4 OR k = 1999 ORDER BY k;
SELECT sum(y), count(y) FROM an;
UPDATE an SET y = y * 2 WHERE k = 2;
SELECT k, y FROM an WHERE k <= 3 ORDER BY k;
VACUUM an;
SELECT sum(y), count(y) FROM an;
SELECT count(*) AS problems FROM sift.check('an'::regclass, true);
DROP TABLE an;
