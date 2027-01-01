-- The head page of a part list that does not name the partition of the directory: the reader of the list reports the index, with the hint, and takes it out of service
CREATE EXTENSION pg_sift_test CASCADE;
-- Format 1 keeps no part list in pages of its own
SET sift.test_create_format1 = off;
CREATE FUNCTION diag(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	h text;
BEGIN
	EXECUTE q;
	RETURN 'ok';
EXCEPTION WHEN OTHERS THEN
	GET STACKED DIAGNOSTICS h = PG_EXCEPTION_HINT;
	RETURN SQLSTATE || ' | ' || SQLERRM || ' | ' || h;
END $$;

SET client_min_messages = warning;
SET sift.on_corruption = quarantine;
SET sift.backend_cache_kb = 0;
SET sift.enable_shared_cache = off;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE t (id int, k int) WITH (autovacuum_enabled = false);
INSERT INTO t SELECT i, i % 10 FROM generate_series(1, 20000) i;
CREATE INDEX t_col ON t USING sift_col (id, k);
VACUUM (FREEZE, ANALYZE) t;

-- the number of parts in the header of each part list page, which the checksum does not cover: only the reader of the list can refuse it
SELECT count(*) > 0 AS poked
FROM (SELECT sift._test_poke('t_col', b, 28, 60000, 2) FROM generate_series(1, pg_relation_size('t_col')::int / 8192 - 1) b WHERE (sift._test_page('t_col', b)).type = 33) p;
SELECT diag($$ SELECT count(*) FROM t WHERE k = 3 $$) AS detecting_statement;
SELECT index FROM sift.quarantine;

REINDEX INDEX t_col;
SELECT count(*) AS listed_after_reindex FROM sift.quarantine;
SELECT count(*) FROM t WHERE k = 3;

DROP TABLE t;
DROP FUNCTION diag(text);
DROP EXTENSION pg_sift_test, pg_sift;
