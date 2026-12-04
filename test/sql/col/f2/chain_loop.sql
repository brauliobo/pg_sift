-- Format major 2: a chain of pages whose last link names its first page again (core/f2/walk.h) is damage. The walk has more pages than the index has blocks after one turn too many,
-- and stops there with ERRCODE_INDEX_CORRUPTED instead of spinning with the pages of the chain held: here the pending deletes of a partition.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
\set VERBOSITY terse

CREATE TABLE d (v int);
CREATE INDEX d_idx ON d USING sift_store_test (v);
SELECT sift._test_f2_init('d_idx');
SELECT sift._test_f2_add_part('d_idx', 1, NULL, 20000, 0, 1) > 0 AS added;
SELECT sift._test_f2_delete('d_idx', 1, NULL, 1, 5, 40, 3);
SELECT sift._test_f2_pending('d_idx', 1, NULL) IS NOT NULL AS pending_read;
SELECT sift._test_f2_pend_loop('d_idx', 1, NULL) AS pages;
DO $$
BEGIN
	PERFORM sift._test_f2_pending('d_idx', 1, NULL);
EXCEPTION WHEN index_corrupted THEN
	RAISE WARNING 'damage: %', SQLERRM;
END $$;

DROP TABLE d;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
