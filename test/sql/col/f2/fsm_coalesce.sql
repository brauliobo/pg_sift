-- A reclaim batch promotes 80 adjacent single blocks and coalesces them before the allocator extends the file.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
\set VERBOSITY terse
\pset format unaligned

CREATE TABLE t (v int);
CREATE INDEX t_idx ON t USING sift_store_test (v);
SELECT sift._test_f2_init('t_idx');
SELECT count(sift._test_f2_meta_alloc('t_idx')) AS meta_pages FROM generate_series(1, 40);

-- 80 adjacent single blocks, then a guard block above them, all released without a transaction to wait for: 80 extents in the queue
CREATE TABLE blks AS SELECT (sift._test_f2_alloc('t_idx', 1)).start AS b FROM generate_series(1, 80);
SELECT max(b) - min(b) + 1 AS span, count(*) AS blocks FROM blks;
SELECT (sift._test_f2_alloc('t_idx', 1)).start > (SELECT max(b) FROM blks) AS guard_above;
SELECT count(sift._test_f2_release('t_idx', b, 1, 'none')) AS released FROM blks;
SELECT sift._test_f2_fsm('t_idx');

SELECT (sift._test_f2_alloc('t_idx', 64)).start = (SELECT min(b) FROM blks) AS reused_for_64;
SELECT sift._test_f2_fsm('t_idx');
SELECT (sift._test_f2_alloc('t_idx', 16)).start = (SELECT min(b) + 64 FROM blks) AS reused_for_16;
SELECT sift._test_f2_check('t_idx');
SELECT (sift._test_f2_alloc('t_idx', 16)).start > (SELECT max(b) FROM blks) AS grows_after_exhaustion;
SELECT sift._test_f2_check('t_idx');

DROP TABLE t, blks;
DROP EXTENSION pg_sift_test, pg_sift;
