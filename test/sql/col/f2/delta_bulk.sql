CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
\pset format unaligned
\pset tuples_only on

CREATE TABLE readings(id int, value int, revision int);
CREATE TABLE expected (LIKE readings);
INSERT INTO readings SELECT i, i % 17, 0 FROM generate_series(1, 1500) i;
INSERT INTO expected SELECT id, value, 1 FROM readings;
CREATE INDEX revisions ON readings(revision);
CREATE INDEX readings_idx ON readings USING sift_col(id, value) WITH (key_order='id', track_changes='ctid');
CREATE FUNCTION exact_rows() RETURNS boolean LANGUAGE sql AS $$
 SELECT NOT EXISTS ((TABLE readings EXCEPT ALL TABLE expected) UNION ALL (TABLE expected EXCEPT ALL TABLE readings))
$$;
CREATE VIEW admission AS
 SELECT live_rows, dead_rows, dirty_rows,
 (SELECT sum(bytes) FROM sift.index_size_breakdown('readings_idx') WHERE category = 'col_delta') AS payload
 FROM sift.status('readings_idx');
SET work_mem = '8MB';
UPDATE readings SET revision = revision + 1;
SELECT payload AS baseline FROM admission \gset
SELECT 'large', payload > 0, live_rows, dead_rows, dirty_rows, exact_rows() FROM admission;
TRUNCATE readings;
INSERT INTO readings SELECT id, value, 0 FROM expected;
REINDEX INDEX readings_idx;
SET work_mem = '64kB';
SET temp_file_limit = 0;
UPDATE readings SET revision = revision + 1;
RESET temp_file_limit;
RESET work_mem;
SET enable_seqscan = off;
SELECT 'small', payload = :baseline, live_rows, dead_rows, dirty_rows, exact_rows() FROM admission;
BEGIN;
SAVEPOINT undo;
UPDATE readings SET revision = 2;
SELECT count(*) FROM readings WHERE value >= 0 AND revision = 2;
ROLLBACK TO undo;
SELECT exact_rows();
COMMIT;
UPDATE readings SET id = -id WHERE id <= 10;
UPDATE expected SET id = -id WHERE id <= 10;
SELECT 'keys', dirty_rows > 0, exact_rows() FROM admission;
DROP VIEW admission;
DROP FUNCTION exact_rows();
DROP TABLE readings, expected;
DROP EXTENSION pg_sift_test, pg_sift;
