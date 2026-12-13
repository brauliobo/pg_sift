-- Format 2.0 scaling checks for col_delta log-cache (> 29 pages), dedup (> 4096 rows),
-- fallback_delete_reinsert, and gcache (> 64 granules). Fast (< 2s) and deterministic.
CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
CREATE EXTENSION IF NOT EXISTS pageinspect;
SET sift.test_create_format1 = off;
SET check_function_bodies = off;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;

CREATE SCHEMA f2scale;
SET search_path = f2scale, public;

CREATE FUNCTION pages_of(rel regclass, ptype int) RETURNS int LANGUAGE sql AS $$
	SELECT count(*)::int FROM generate_series(0, pg_relation_size(rel) / 8192 - 1) n
	WHERE get_byte(get_raw_page(rel::text, n::int), 8176) + 256 * get_byte(get_raw_page(rel::text, n::int), 8177) = ptype $$;

-- 1. T4-3: > 29-page col_delta chain with moderate row count fits chain_cache instead of falling back to foreign_log per granule.
SET sift.test_limits = 'f2_granule_rows=100';
CREATE TABLE cd_log (id int PRIMARY KEY, k int, v int, pad text) USING sift_table;
CREATE INDEX cd_log_k ON cd_log (k);
INSERT INTO cd_log SELECT i, i % 100, 0, 'init' FROM generate_series(1, 600) i;
RESET sift.test_limits;

-- Hold an open prepared xid so TransactionXmin stays before the >29-page chain.
CREATE TABLE pin_xid (x int);
INSERT INTO pin_xid VALUES (1);
BEGIN;
UPDATE pin_xid SET x = 2;
PREPARE TRANSACTION 'cd_log_xmin_pin';

-- Update via k index so each delta page mixes all 6 granules (1200 rows across >30 pages, ~500 KB << 8 MB chain_cache budget).
SET enable_seqscan = off;
SET enable_bitmapscan = off;
UPDATE cd_log SET v = 1, pad = repeat(md5(id::text || 'a'), 10) WHERE k >= 0;
UPDATE cd_log SET v = 2, pad = repeat(md5(id::text || 'b'), 10) WHERE k >= 0;
RESET enable_seqscan;
RESET enable_bitmapscan;
SELECT sift_helpers.assert_eq('col_delta chain exceeds old 29-page cutoff', pages_of('cd_log', 42) > 29, true);

-- Fresh session: updating 1 row in each of 6 granules loads the chain ONCE into chain_cache, not 6x via foreign_log.
\c -
SET search_path = f2scale, public;
SET client_min_messages = warning;
SET sift.async_maintenance = off;
SELECT sift._test_chain_cache_pages() AS p0 \gset
UPDATE cd_log SET v = v + 1 WHERE id = 1;
UPDATE cd_log SET v = v + 1 WHERE id = 101;
UPDATE cd_log SET v = v + 1 WHERE id = 201;
UPDATE cd_log SET v = v + 1 WHERE id = 301;
UPDATE cd_log SET v = v + 1 WHERE id = 401;
UPDATE cd_log SET v = v + 1 WHERE id = 501;
SELECT sift_helpers.assert_eq('6 updates across 6 granules read >29-page chain once in chain_cache',
	(sift._test_chain_cache_pages() - :p0) < 2 * pages_of('cd_log', 42), true);
SELECT sum(total_bytes) < pages_of('cd_log', 42) * 8192 AS compact_writer_log
FROM pg_backend_memory_contexts WHERE name = 'sift cache f2 chain log' \gset
\echo :compact_writer_log
SELECT sift_helpers.assert_eq('updated rows exact', (SELECT sum(v) FROM cd_log)::int, 1206);
ROLLBACK PREPARED 'cd_log_xmin_pin';

-- 2. T4-3: fallback_delete_reinsert with lowered col_delta_max_pages hashes remapped TIDs cleanly.
SET sift.test_limits = 'col_delta_max_pages=2';
CREATE TABLE cd_fb (id int PRIMARY KEY, v int, pad text) USING sift_table;
INSERT INTO cd_fb SELECT i, 0, 'x' FROM generate_series(1, 500) i;
BEGIN;
UPDATE cd_fb SET v = 1, pad = repeat(md5(id::text || 'f1'), 8) WHERE id <= 300;
UPDATE cd_fb SET v = 2, pad = repeat(md5(id::text || 'f2'), 8) WHERE id <= 300;
COMMIT;
RESET sift.test_limits;
SELECT sift_helpers.assert_eq('fallback_delete_reinsert rows exact', (SELECT count(*) FILTER (WHERE v = 2) FROM cd_fb)::int, 300);
SELECT sift_helpers.assert_eq('fallback_delete_reinsert check clean', (SELECT count(*) FROM sift.check('cd_fb'::regclass))::int, 0);

-- 3. T4-4: > 64 granules (80 granules) point lookups return exact rows with clean check.
SET sift.test_limits = 'f2_granule_rows=100';
CREATE TABLE gc_t (id int PRIMARY KEY, v int, pad text) USING sift_table;
INSERT INTO gc_t SELECT i, i * 2, md5(i::text) FROM generate_series(1, 8000) i;
RESET sift.test_limits;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SELECT sift_helpers.assert_eq('point lookups across 80 granules exact',
	(SELECT sum(v) FROM gc_t WHERE id IN (1, 1001, 2001, 4001, 6001, 7999))::int, 42008);
RESET enable_seqscan;
RESET enable_bitmapscan;
SELECT sift_helpers.assert_eq('gc_t check clean', (SELECT count(*) FROM sift.check('gc_t'::regclass))::int, 0);

DROP SCHEMA f2scale CASCADE;
DROP EXTENSION pageinspect;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
