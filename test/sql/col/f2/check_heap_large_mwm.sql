-- sift.check(index, true) and sift.check(index, false) with maintenance_work_mem >= 1 GB and > 2 GB: window allocation is clamped and window_bit does not wrap.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE TABLE items (id int, v int);
INSERT INTO items SELECT i, i * 3 FROM generate_series(1, 10) i;
CREATE INDEX items_idx ON items USING sift_col (id, v);

BEGIN;
SET LOCAL maintenance_work_mem = '1500MB';
SELECT count(*) AS problems FROM sift.check('items_idx', true);
COMMIT;

BEGIN;
SET LOCAL maintenance_work_mem = '2100MB';
SELECT count(*) AS problems FROM sift.check('items_idx', true);
SELECT count(*) AS block_problems FROM sift.check('items_idx', false);
COMMIT;

DROP TABLE items;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
