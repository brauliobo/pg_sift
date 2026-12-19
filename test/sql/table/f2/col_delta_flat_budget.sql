-- A flat column-delta chain (<= 4 pages) packed with batch-encoded rows can exceed the
-- chain_cache budget (backend_cache_kb / 4). sift_col_delta_log_fits() must check the
-- row count of flat pages instead of unconditionally admitting them and thrashing memory.
CREATE EXTENSION IF NOT EXISTS pg_sift_test CASCADE;
CREATE EXTENSION pg_sift_helpers;
CREATE EXTENSION IF NOT EXISTS pageinspect;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;

CREATE SCHEMA cd_flat_budget;
SET search_path = cd_flat_budget, public;

CREATE FUNCTION pages_of(rel regclass, ptype int) RETURNS int LANGUAGE sql AS $$
	SELECT count(*)::int FROM generate_series(0, pg_relation_size(rel) / 8192 - 1) n
	WHERE get_byte(get_raw_page(rel::text, n::int), 8176) + 256 * get_byte(get_raw_page(rel::text, n::int), 8177) = ptype $$;

CREATE TABLE t (id int PRIMARY KEY, amount numeric(10,2) NOT NULL) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO t SELECT g, 0.00 FROM generate_series(1, 8192) g;

-- 64 updates of 64 rows each (4,096 delta rows) fit in <= 4 flat col_delta pages,
-- but decoding all 4,096 headers exceeds the 256 kB chain_cache budget at 1 MB cache.
DO $$
BEGIN
	FOR i IN 0..63 LOOP
		EXECUTE format('UPDATE t SET amount = amount + 1 WHERE id BETWEEN %s AND %s', 1 + i * 128, 64 + i * 128);
	END LOOP;
END $$;

SELECT sift_helpers.assert_eq('flat col_delta chain has at most 4 pages', pages_of('t', 42) BETWEEN 1 AND 4, true);

\c -
SET search_path = cd_flat_budget, public;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.async_maintenance = off;
SET sift.backend_cache_kb = '1MB';
SET sift.enable_shared_cache = off;

SELECT sift._test_chain_cache_pages() AS p0 \gset
UPDATE t SET amount = amount + 1 WHERE id BETWEEN 1 AND 64;
SELECT sift_helpers.assert_eq('oversized flat chain reads pages once via foreign log', (sift._test_chain_cache_pages() - :p0) <= 4, true);
SELECT sift_helpers.assert_eq('no oversized chain log context allocated',
	coalesce((SELECT sum(total_bytes) FROM pg_backend_memory_contexts WHERE name = 'sift cache f2 chain log'), 0) = 0, true);
SELECT sift_helpers.assert_eq('updated sum exact', (SELECT sum(amount)::int FROM t), 4160);
SELECT sift_helpers.assert_eq('check clean', (SELECT count(*)::int FROM sift.check('t'::regclass, true)), 0);

DROP SCHEMA cd_flat_budget CASCADE;
DROP EXTENSION pageinspect;
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
