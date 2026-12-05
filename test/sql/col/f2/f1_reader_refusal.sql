-- A reader of Format 1 refuses an index of Format 2 as one of another format, whatever the size of its metapage (two partitions keep their entries in block 0), and the
-- index stays in service. The SQL functions that read the file of an index whose block 0 is no metapage fail, check the rights of the caller first, and quarantine nothing.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
SET sift.on_corruption = quarantine;
\set VERBOSITY terse

-- 80000 rows built in 1 MB of maintenance_work_mem make two partitions, whose entries fill 848 bytes of block 0: more than the 704 of a Format 1 metapage
CREATE TABLE fact AS SELECT i * 773 % 1000 + 1 AS item_id, i AS v FROM generate_series(1, 80000) i;
BEGIN;
SET LOCAL maintenance_work_mem = '1MB';
CREATE INDEX fact_idx ON fact USING sift_col (item_id, v) WITH (key_order = 'item_id', preagg = 'off');
COMMIT;
SELECT count(*) AS partitions FROM sift._test_f2_partitions('fact_idx');
SELECT sift._test_segments('fact_idx');
SELECT count(*) AS quarantined FROM sift.quarantine;
SELECT count(*) AS problems FROM sift.check('fact_idx');

CREATE TABLE bad (id int, v int);
INSERT INTO bad SELECT i, i FROM generate_series(1, 100) i;
CREATE INDEX bad_idx ON bad USING sift_col (id, v);
SELECT sift._test_poke('bad_idx', 0, 24, 0, 4);
CREATE ROLE f1_reader_refusal_role;
GRANT USAGE ON SCHEMA sift TO f1_reader_refusal_role;
SET ROLE f1_reader_refusal_role;
SELECT * FROM sift.col_verify('bad_idx');
SELECT * FROM sift.col_space('bad_idx');
SELECT * FROM sift.col_index_info('bad_idx');
SELECT count(*) FROM sift.check('bad_idx');
RESET ROLE;
-- A role that reads the table but does not maintain it is refused what changes or verifies the index, before block 0 is read
GRANT SELECT ON bad TO f1_reader_refusal_role;
SET ROLE f1_reader_refusal_role;
SELECT * FROM sift.col_verify('bad_idx');
SELECT * FROM sift.col_maintain('bad_idx');
SELECT count(*) FROM sift.check('bad_idx');
RESET ROLE;
REVOKE SELECT ON bad FROM f1_reader_refusal_role;
SELECT * FROM sift.col_verify('bad_idx');
SELECT * FROM sift.col_space('bad_idx');
SELECT * FROM sift.col_segments('bad_idx');
SELECT count(*) > 0 AS problems FROM sift.check('bad_idx');
SELECT count(*) AS quarantined FROM sift.quarantine;
-- The history of the workers reads block 0 to describe the index: it fails and takes no index out of service
SELECT count(*) AS history FROM sift.worker_history('bad_idx');
SELECT count(*) AS quarantined FROM sift.quarantine;
-- A query planned on it quarantines it; EXPLAIN (sift) of the quarantined index then reads no block of it
EXPLAIN (SIFT, COSTS OFF) SELECT sum(v) FROM bad WHERE id < 50;
SELECT count(*) AS quarantined FROM sift.quarantine;
EXPLAIN (SIFT, COSTS OFF) SELECT sum(v) FROM bad WHERE id < 50;
-- EXPLAIN (sift) of the scan of an index of another access method reads nothing of the index
CREATE TABLE plain AS SELECT i AS id FROM generate_series(1, 100) i;
CREATE INDEX plain_idx ON plain (id);
EXPLAIN (SIFT, COSTS OFF) SELECT id FROM plain WHERE id = 5;

RESET ALL;
REVOKE USAGE ON SCHEMA sift FROM f1_reader_refusal_role;
DROP ROLE f1_reader_refusal_role;
DROP TABLE fact, bad, plain;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
