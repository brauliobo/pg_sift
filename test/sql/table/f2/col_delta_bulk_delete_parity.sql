-- Interleaved col_delta updates, bulk deletes, and pending-delete folds on a Format 2.0 sift_table keep exact parity with stock PostgreSQL before and after VACUUM.
-- requires: build col
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;

CREATE TABLE cdbd (id bigint, a bigint, pad text) USING sift_table WITH (autovacuum_enabled = false);
CREATE TABLE cdbd_ref (LIKE cdbd);

INSERT INTO cdbd SELECT g, g * 2, repeat('p', 48) FROM generate_series(1, 2000) g;
INSERT INTO cdbd_ref SELECT * FROM cdbd;
VACUUM cdbd;

UPDATE cdbd SET a = a + 5 WHERE id BETWEEN 1 AND 500;
UPDATE cdbd_ref SET a = a + 5 WHERE id BETWEEN 1 AND 500;

DELETE FROM cdbd WHERE id BETWEEN 1001 AND 1250;
DELETE FROM cdbd_ref WHERE id BETWEEN 1001 AND 1250;

DELETE FROM cdbd WHERE id IN (1251, 1252, 1253);
DELETE FROM cdbd_ref WHERE id IN (1251, 1252, 1253);

UPDATE cdbd SET a = a + 11 WHERE id BETWEEN 200 AND 700;
UPDATE cdbd_ref SET a = a + 11 WHERE id BETWEEN 200 AND 700;

DELETE FROM cdbd WHERE id BETWEEN 1300 AND 1600;
DELETE FROM cdbd_ref WHERE id BETWEEN 1300 AND 1600;

UPDATE cdbd SET a = a + 3 WHERE id BETWEEN 1 AND 100;
UPDATE cdbd_ref SET a = a + 3 WHERE id BETWEEN 1 AND 100;

SELECT (SELECT count(*) FROM ((SELECT * FROM cdbd) EXCEPT ALL (SELECT * FROM cdbd_ref)) d1) AS extra_in_sift,
       (SELECT count(*) FROM ((SELECT * FROM cdbd_ref) EXCEPT ALL (SELECT * FROM cdbd)) d2) AS missing_in_sift;

SET sift.enable_agg = on;
SELECT (SELECT (count(*), sum(id), sum(a)) FROM cdbd) = (SELECT (count(*), sum(id), sum(a)) FROM cdbd_ref) AS agg_matches;
SELECT count(*) AS check_before_vacuum FROM sift.check('cdbd'::regclass);

VACUUM cdbd;
SELECT (SELECT count(*) FROM ((SELECT * FROM cdbd) EXCEPT ALL (SELECT * FROM cdbd_ref)) d1) AS extra_after_vacuum,
       (SELECT count(*) FROM ((SELECT * FROM cdbd_ref) EXCEPT ALL (SELECT * FROM cdbd)) d2) AS missing_after_vacuum;
SELECT count(*) AS check_after_vacuum FROM sift.check('cdbd'::regclass);

DROP TABLE cdbd, cdbd_ref;
