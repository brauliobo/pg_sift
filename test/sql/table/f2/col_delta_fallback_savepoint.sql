-- A flush that replays the column deltas of a transaction as delete and reinsert (the chain is full: col_delta_max_pages=0) keeps the delete a later savepoint made of the row: it moves to the
-- new version, so that ROLLBACK TO SAVEPOINT brings the earlier UPDATE back, and a released or committed delete still deletes the row.
CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
CREATE TABLE cdfs (id int PRIMARY KEY, v int, pad text) USING sift_table;
INSERT INTO cdfs SELECT g, 0, 'x' FROM generate_series(1, 20) g;
SELECT ctid AS c5 FROM cdfs WHERE id = 5 \gset
SET sift.test_limits = 'col_delta_max_pages=0';
SET enable_seqscan = off;
SET enable_bitmapscan = off;
BEGIN;
UPDATE cdfs SET v = 1 WHERE id = 5;
UPDATE cdfs SET v = 1 WHERE id = 6;
SAVEPOINT a;
DELETE FROM cdfs WHERE id = 5;
SAVEPOINT b;
DELETE FROM cdfs WHERE id = 6;
RELEASE b;
SET LOCAL enable_seqscan = on;
SELECT count(*) AS visible_after_deletes FROM cdfs;
ROLLBACK TO a;
SELECT id, v, ctid <> :'c5' AS moved FROM cdfs WHERE id IN (5, 6) ORDER BY id;
SAVEPOINT c;
DELETE FROM cdfs WHERE id = 6;
UPDATE cdfs SET v = 2 WHERE id = 7;
SAVEPOINT d;
DELETE FROM cdfs WHERE id = 7;
RELEASE d;
SELECT count(*) AS visible_before_commit FROM cdfs;
COMMIT;
RESET sift.test_limits;
RESET enable_seqscan;
RESET enable_bitmapscan;
SELECT id, v FROM cdfs WHERE id BETWEEN 4 AND 8 ORDER BY id;
SELECT count(*) AS total, sum(v) AS v_sum FROM cdfs;
SELECT count(*) AS damaged FROM sift.check('cdfs'::regclass);
DROP TABLE cdfs;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
