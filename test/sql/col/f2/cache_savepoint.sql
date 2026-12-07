-- Savepoint rollback cleanup for gbuf/pin allocations moved into TopTransactionContext when over sift.backend_cache_kb.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE sp_tbl (id int, v int) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO sp_tbl SELECT i, i % 100 FROM generate_series(1, 20000) i;
VACUUM sp_tbl;

SELECT current_setting('server_version_num')::int >= 180000 AS pg18 \gset
\if :pg18
CREATE FUNCTION sp_gbuf_contexts() RETURNS bigint LANGUAGE sql AS $$
	SELECT count(*) FROM pg_backend_memory_contexts c
	WHERE c.name IN ('sift f2 granule', 'sift cache f2 granule', 'sift cache f2 part pin')
	  AND c.path @> (SELECT path FROM pg_backend_memory_contexts WHERE name = 'TopTransactionContext')
$$;
\else
CREATE FUNCTION sp_gbuf_contexts() RETURNS bigint LANGUAGE sql AS $$
	SELECT count(*) FROM pg_backend_memory_contexts
	WHERE name IN ('sift f2 granule', 'sift cache f2 granule', 'sift cache f2 part pin')
	  AND parent = 'TopTransactionContext'
$$;
\endif

BEGIN;
SAVEPOINT s1;
SET LOCAL sift.backend_cache_kb = 32;
SELECT count(*), sum(v) FROM sp_tbl WHERE id < 5000;
ROLLBACK TO SAVEPOINT s1;
SELECT sp_gbuf_contexts() = 0 AS rolled_back_cleanly;

SAVEPOINT s2;
SET LOCAL sift.backend_cache_kb = 32;
SELECT count(*), sum(v) FROM sp_tbl WHERE id < 5000;
RELEASE SAVEPOINT s2;
COMMIT;

SET sift.backend_cache_kb = 0;
SELECT count(*) = 0 AS no_dangling_gbuf_or_pin FROM pg_backend_memory_contexts
WHERE name IN ('sift f2 granule', 'sift cache f2 granule', 'sift cache f2 part pin');
RESET sift.backend_cache_kb;

DROP TABLE sp_tbl;
DROP FUNCTION sp_gbuf_contexts();
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
