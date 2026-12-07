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

-- Uncompacted L0 slab UPDATE inside SAVEPOINT + ROLLBACK TO SAVEPOINT + COMMIT (default GUCs)
CREATE TABLE sp_upd (id int, v int) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO sp_upd SELECT i, i FROM generate_series(1, 10) i;
BEGIN;
SAVEPOINT s1;
UPDATE sp_upd SET v = v + 1 WHERE id = 1;
ROLLBACK TO SAVEPOINT s1;
COMMIT;

SELECT v FROM sp_upd WHERE id = 1;
UPDATE sp_upd SET v = v + 10 WHERE id = 1;
DELETE FROM sp_upd WHERE id = 2;
SELECT count(*), sum(v) FROM sp_upd;

-- Nested savepoints with L0 slab UPDATE/DELETE, rollback, follow-up DML, and top-level ABORT
BEGIN;
SAVEPOINT s_outer;
UPDATE sp_upd SET v = v + 100 WHERE id = 3;
SAVEPOINT s_inner;
UPDATE sp_upd SET v = v + 200 WHERE id = 4;
DELETE FROM sp_upd WHERE id = 5;
ROLLBACK TO SAVEPOINT s_inner;
SELECT sp_gbuf_contexts() = 0 AS inner_rolled_back_cleanly;
UPDATE sp_upd SET v = v + 50 WHERE id = 4;
RELEASE SAVEPOINT s_outer;
COMMIT;

SELECT id, v FROM sp_upd WHERE id IN (3, 4, 5) ORDER BY id;

BEGIN;
SAVEPOINT s_abort;
UPDATE sp_upd SET v = v + 999 WHERE id = 6;
ROLLBACK;
SELECT sp_gbuf_contexts() = 0 AS top_abort_clean;

-- Published part UPDATE inside SAVEPOINT under sift.backend_cache_kb = 0 and default cache
BEGIN;
SET LOCAL sift.backend_cache_kb = 0;
SAVEPOINT s_zero;
UPDATE sp_tbl SET v = v + 1 WHERE id = 42;
ROLLBACK TO SAVEPOINT s_zero;
SELECT sp_gbuf_contexts() = 0 AS zero_cache_rolled_back_cleanly;
UPDATE sp_tbl SET v = v + 2 WHERE id = 42;
COMMIT;

BEGIN;
SAVEPOINT s_cached;
UPDATE sp_tbl SET v = v + 3 WHERE id = 43;
ROLLBACK TO SAVEPOINT s_cached;
SELECT sp_gbuf_contexts() = 0 AS cached_rolled_back_cleanly;
COMMIT;

SELECT id, v FROM sp_tbl WHERE id IN (42, 43) ORDER BY id;

DROP TABLE sp_upd;
DROP TABLE sp_tbl;
DROP FUNCTION sp_gbuf_contexts();
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
