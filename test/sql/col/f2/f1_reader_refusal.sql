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
RESET ROLE;
SELECT * FROM sift.col_verify('bad_idx');
SELECT * FROM sift.col_space('bad_idx');
SELECT * FROM sift.col_segments('bad_idx');
SELECT count(*) > 0 AS problems FROM sift.check('bad_idx');
SELECT count(*) AS quarantined FROM sift.quarantine;

RESET ALL;
REVOKE USAGE ON SCHEMA sift FROM f1_reader_refusal_role;
DROP ROLE f1_reader_refusal_role;
DROP TABLE fact, bad;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
