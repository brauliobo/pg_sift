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
SELECT count(*) FROM sift.worker_history('bad_idx');
SELECT count(*) FROM sift.index_choices('bad_idx');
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
-- The history of the workers and the choices read block 0 to describe the index: they fail and take no index out of service
SELECT count(*) AS history FROM sift.worker_history('bad_idx');
SELECT count(*) AS choices FROM sift.index_choices('bad_idx');
SELECT count(*) AS quarantined FROM sift.quarantine;
-- A role that reads the table of a BM25 index is refused its verification before the index is locked
CREATE TABLE docs (body text);
INSERT INTO docs SELECT 'word ' || i FROM generate_series(1, 50) i;
CREATE INDEX docs_idx ON docs USING sift (body);
GRANT SELECT ON docs TO f1_reader_refusal_role;
SET ROLE f1_reader_refusal_role;
SELECT count(*) FROM sift.check('docs_idx');
SELECT sift.verify('docs_idx');
RESET ROLE;
-- The rights on a partitioned index are those of its partitioned table: refused without them, told it holds no data with them
CREATE TABLE pt (id int, v int) PARTITION BY RANGE (id);
CREATE TABLE pt1 PARTITION OF pt FOR VALUES FROM (0) TO (100);
CREATE INDEX pt_idx ON pt USING sift_col (id, v);
SET ROLE f1_reader_refusal_role;
SELECT * FROM sift.col_space('pt_idx');
SELECT count(*) FROM sift.worker_history('pt_idx');
RESET ROLE;
GRANT SELECT ON pt TO f1_reader_refusal_role;
SET ROLE f1_reader_refusal_role;
SELECT * FROM sift.col_space('pt_idx');
RESET ROLE;
-- A relation that does not exist, or was dropped, is a missing relation
SELECT * FROM sift.col_verify(0::regclass);
SELECT sift.verify(0::regclass);
SELECT sift_internal.check_raise(0::regclass, false);
CREATE TABLE gone (id int, v int);
CREATE INDEX gone_idx ON gone USING sift_col (id, v);
SELECT 'gone_idx'::regclass::oid AS gone \gset
DROP TABLE gone;
\set VERBOSITY sqlstate
SELECT * FROM sift.col_verify(:gone);
SELECT sift.verify(:gone);
\set VERBOSITY terse
-- A query planned on it quarantines it; EXPLAIN (sift) of the quarantined index then reads no block of it. PostgreSQL 17 has no EXPLAIN (SIFT): it plans the same statement
-- with EXPLAIN, and the lines EXPLAIN (SIFT) adds are left out
CREATE FUNCTION pg_temp.explain_sift(q text) RETURNS SETOF text LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE CASE WHEN current_setting('server_version_num')::int >= 180000 THEN 'EXPLAIN (SIFT, COSTS OFF) ' ELSE 'EXPLAIN (COSTS OFF) ' END || q LOOP
		CONTINUE WHEN l ~ '^Sift ';
		RETURN NEXT l;
	END LOOP;
END $$;
SELECT pg_temp.explain_sift('SELECT sum(v) FROM bad WHERE id < 50');
SELECT count(*) AS quarantined FROM sift.quarantine;
SELECT pg_temp.explain_sift('SELECT sum(v) FROM bad WHERE id < 50');
-- EXPLAIN (sift) of the scan of an index of another access method reads nothing of the index
CREATE TABLE plain AS SELECT i AS id FROM generate_series(1, 100) i;
CREATE INDEX plain_idx ON plain (id);
VACUUM (ANALYZE) plain;
SET enable_seqscan = off;
SELECT pg_temp.explain_sift('SELECT id FROM plain WHERE id = 5');

RESET ALL;
DROP TABLE fact, bad, plain, docs, pt;
REVOKE USAGE ON SCHEMA sift FROM f1_reader_refusal_role;
DROP ROLE f1_reader_refusal_role;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
