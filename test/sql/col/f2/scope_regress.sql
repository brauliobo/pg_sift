-- Regression suite for Format 2 scope cache lifecycle, relcache rebind/invalidation,
-- DUAL_EXCL DV replay and monthmap coverage, mixed flattened/unflattened cube merge,
-- and non-monotonic part_gen max_part_gen calculation.
\set ON_ERROR_STOP on
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET sift.enable_shared_cache = off;
SET sift.test_limits = 'f2_granule_rows=64';
SET TimeZone = 'UTC';

CREATE FUNCTION pg_temp.same(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE actual jsonb; expected jsonb;
BEGIN
	SET LOCAL sift.agg_force = on;
	EXECUTE 'SELECT coalesce(jsonb_agg(r), ''[]''::jsonb) FROM (' || q || ') r' INTO actual;
	SET LOCAL sift.agg_force = off;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT coalesce(jsonb_agg(r), ''[]''::jsonb) FROM (' || q || ') r' INTO expected;
	SET LOCAL sift.enable_agg = on;
	IF actual IS DISTINCT FROM expected THEN
		RAISE NOTICE 'MISMATCH for %: actual=% expected=%', q, actual, expected;
	END IF;
	RETURN actual IS NOT DISTINCT FROM expected;
END $$;

CREATE FUNCTION pg_temp.hot_ctx_count() RETURNS bigint LANGUAGE sql AS $$
	SELECT count(*) FROM pg_backend_memory_contexts WHERE name = 'sift cache scope hot stream'
$$;

CREATE FUNCTION pg_temp.boom_limit() RETURNS int LANGUAGE plpgsql VOLATILE AS $$
BEGIN
	RAISE EXCEPTION 'simulated scope abort';
END $$;

-- ============================================================================
-- T-P0-6 + T-P1-10: route_meta_cache UAF/rebind, hot_cache pin leaks (> 64 aborts),
-- and relcache invalidation on REINDEX / TRUNCATE / DROP.
-- ============================================================================
CREATE TABLE f2s_grp (item_id int NOT NULL, grp_id int NOT NULL, PRIMARY KEY (item_id, grp_id))
	WITH (autovacuum_enabled = false);
INSERT INTO f2s_grp SELECT i, 1 + (i - 1) % 8 FROM generate_series(1, 400) i;

CREATE TABLE f2s_fact (id int PRIMARY KEY, item_id int NOT NULL, ts timestamp NOT NULL, val int NOT NULL)
	WITH (autovacuum_enabled = false);
INSERT INTO f2s_fact
SELECT i, 1 + (i - 1) % 400,
	TIMESTAMP '2025-01-01' + ((i - 1) % 120) * interval '1 day',
	i % 100
FROM generate_series(1, 8000) i;
VACUUM ANALYZE f2s_grp, f2s_fact;

CREATE INDEX f2s_idx ON f2s_fact USING sift_col (id, item_id, ts, val)
	WITH (key_order = 'item_id, id',
		  scope = 'grp_id: item_id -> f2s_grp(item_id, grp_id)');

-- Warm route_meta_cache via member router and scope router, then exercise relcache reload + cache hit
SET enable_seqscan = off;
SELECT count(*) > 0 AS router_warm_ok FROM f2s_fact WHERE item_id IN (1, 9) AND val = 1;
SET sift.test_col_rel_inval = on;
SELECT count(*) > 0 AS router_rebind_ok FROM f2s_fact WHERE item_id IN (2, 10) AND val = 2;
SELECT count(*) > 0 AS router_rebind_ok2 FROM f2s_fact WHERE item_id IN (3, 11) AND val = 3;
RESET sift.test_col_rel_inval;
RESET enable_seqscan;

-- Evict backend cache: route_slot_drop MUST unpin hot_cache (0 leaked hot stream contexts)
SET sift.backend_cache_kb = 0;
SELECT pg_temp.hot_ctx_count() = 0 AS hot_evicted_after_route;
RESET sift.backend_cache_kb;

-- 70 (> HOT_CACHE_SLOTS = 64) aborted scoped Top-N queries + route evictions
SET enable_indexscan = off;
SET enable_indexonlyscan = off;
DO $$
DECLARE
	i int;
	dummy timestamp;
BEGIN
	FOR i IN 1..70 LOOP
		BEGIN
			SELECT f.ts INTO dummy
			FROM f2s_fact f JOIN f2s_grp g ON g.item_id = f.item_id
			WHERE g.grp_id = 1 + (i % 8)
			ORDER BY f.ts DESC
			LIMIT pg_temp.boom_limit();
		EXCEPTION WHEN raise_exception THEN
			NULL;
		END;
	END LOOP;
END $$;
RESET enable_indexscan;
RESET enable_indexonlyscan;

-- After 70 aborted scoped queries, cache eviction must drop ALL hot_cache contexts to 0
SET sift.backend_cache_kb = 0;
SELECT pg_temp.hot_ctx_count() = 0 AS zero_leaked_pins_after_70_aborts;
RESET sift.backend_cache_kb;

-- Subsequent scoped query must still succeed and re-warm hot_cache
SELECT pg_temp.same('SELECT g.grp_id, count(*), sum(f.val) FROM f2s_fact f JOIN f2s_grp g ON g.item_id = f.item_id WHERE g.grp_id = 1 GROUP BY 1') AS post_abort_query_ok;
SELECT pg_temp.hot_ctx_count() > 0 AS hot_rewarmed_ok;

-- T-P1-10: REINDEX, TRUNCATE, DROP must invalidate hot_cache immediately (even when route_meta_cache held a pin)
SET enable_seqscan = off;
SELECT count(*) > 0 AS router_pin_before_reindex FROM f2s_fact WHERE item_id IN (1, 9) AND val = 1;
RESET enable_seqscan;
REINDEX INDEX f2s_idx;
SELECT pg_temp.hot_ctx_count() = 0 AS hot_cleared_on_reindex;

SELECT pg_temp.same('SELECT count(*) FROM f2s_fact f JOIN f2s_grp g ON g.item_id = f.item_id WHERE g.grp_id = 1') AS rewarm_before_truncate;
SELECT pg_temp.hot_ctx_count() > 0 AS hot_warm_before_truncate;
TRUNCATE f2s_fact;
SELECT pg_temp.hot_ctx_count() = 0 AS hot_cleared_on_truncate;

INSERT INTO f2s_fact
SELECT i, 1 + (i - 1) % 400,
	TIMESTAMP '2025-01-01' + ((i - 1) % 30) * interval '1 day',
	i % 50
FROM generate_series(1, 2000) i;
VACUUM ANALYZE f2s_fact;
REINDEX INDEX f2s_idx;
SELECT pg_temp.same('SELECT count(*) FROM f2s_fact f JOIN f2s_grp g ON g.item_id = f.item_id WHERE g.grp_id = 1') AS rewarm_before_drop;
SELECT pg_temp.hot_ctx_count() > 0 AS hot_warm_before_drop;
DROP INDEX f2s_idx;
SELECT pg_temp.hot_ctx_count() = 0 AS hot_cleared_on_drop;

DROP TABLE f2s_fact, f2s_grp;

-- ============================================================================
-- T-P0-7: DUAL_EXCL DV replay on pure all-excluded granules + l1_excl_months in mmap
-- ============================================================================
CREATE TABLE de_grp (item_id int NOT NULL, grp_id int NOT NULL, PRIMARY KEY (item_id, grp_id))
	WITH (autovacuum_enabled = false);
INSERT INTO de_grp SELECT i, 1 FROM generate_series(1, 20) i;
INSERT INTO de_grp VALUES (21, 2), (22, 2);

CREATE TABLE de_fact (
	id int PRIMARY KEY,
	item_id int NOT NULL,
	ts timestamp NOT NULL,
	val int NOT NULL,
	deleted_at timestamp
) WITH (autovacuum_enabled = false);

-- item_id = 1: 128 rows ALL excluded (deleted_at IS NOT NULL) across 2025-01 and 2025-02 -> 2 pure all-excluded granules!
-- item_id = 2..19: 3600 rows ALL live (deleted_at IS NULL) in 2025-03..2025-05 (so excluded share ~3.4% < 10% -> DUAL_EXCL auto-enabled!)
-- item_id = 20: mixed granule with live rows in 2025-03 and excluded rows in 2025-06 (an excluded-only month!)
INSERT INTO de_fact
SELECT i, 1,
	CASE WHEN i <= 64 THEN TIMESTAMP '2025-01-10' + (i * interval '1 hour')
	     ELSE TIMESTAMP '2025-02-10' + ((i - 64) * interval '1 hour') END,
	100 + i,
	TIMESTAMP '2025-01-01'
FROM generate_series(1, 128) i;

INSERT INTO de_fact
SELECT 1000 + i, 2 + ((i - 1) / 200),
	TIMESTAMP '2025-03-01' + ((i - 1) % 90) * interval '1 day',
	i % 50,
	NULL
FROM generate_series(1, 3600) i;

INSERT INTO de_fact
SELECT 5000 + i, 20,
	CASE WHEN i <= 32 THEN TIMESTAMP '2025-03-15' + (i * interval '1 hour')
	     ELSE TIMESTAMP '2025-06-15' + ((i - 32) * interval '1 hour') END,
	200 + i,
	CASE WHEN i <= 32 THEN NULL ELSE TIMESTAMP '2025-06-01' END
FROM generate_series(1, 64) i;

INSERT INTO de_fact
SELECT 6000 + i, 21 + (i % 2),
	TIMESTAMP '2025-03-01' + (i * interval '1 hour'),
	i,
	NULL
FROM generate_series(1, 128) i;

VACUUM ANALYZE de_grp, de_fact;
CREATE INDEX de_idx ON de_fact USING sift_col (id, item_id, ts, val, deleted_at)
	WITH (key_order = 'item_id, id', track_changes = 'ctid',
		  scope = 'grp_id: item_id -> de_grp(item_id, grp_id)');

-- Confirm DUAL_EXCL flag (0x4000) is active on the scope summary
SELECT ( ('x' || lpad((regexp_match(sift._test_f2_scope_info('de_idx', 0), 'flags=([0-9a-f]+)'))[1], 8, '0'))::bit(32)::int & 16384 ) <> 0 AS dual_excl_active;

-- Delete > 5% of rows inside pure all-excluded granule 0 (2025-01 -> replace_granule),
-- leave pure all-excluded granule 1 (2025-02) with ndead = 0 (triggers granule_contribution on L1 rebuild!),
-- update rows in granule 0, and delete unique live MAX(val) (id = 5032) so gone_taken_out falls back to DV replay + L1 rebuild.
DELETE FROM de_fact WHERE item_id = 1 AND id BETWEEN 1 AND 20;
UPDATE de_fact SET val = val + 500 WHERE item_id = 1 AND id BETWEEN 21 AND 30;
DELETE FROM de_fact WHERE item_id = 20 AND (id = 5032 OR id BETWEEN 5033 AND 5045);
DELETE FROM de_fact WHERE item_id = 2 AND (id BETWEEN 1001 AND 1040 OR val IN (0, 49));
-- Vacuum to materialize deletion vectors (DVs) on the parts so DV replay & L1 rebuild paths run
VACUUM de_fact;

-- Check parity for filtered (deleted_at IS NULL) and unfiltered queries, both all-time and month-filtered
-- Including MIN/MAX to force L1 node rebuild path (granule_contribution) as well as replace_granule!
SELECT pg_temp.same('SELECT count(*), sum(f.val), min(f.val), max(f.val) FROM de_fact f JOIN de_grp g ON g.item_id = f.item_id WHERE g.grp_id = 1 AND f.deleted_at IS NULL') AS dual_excl_filt_all;
SELECT pg_temp.same('SELECT count(*), sum(f.val), min(f.val), max(f.val) FROM de_fact f JOIN de_grp g ON g.item_id = f.item_id WHERE g.grp_id = 1') AS dual_excl_unfilt_all;
SELECT pg_temp.same('SELECT count(*), sum(f.val), min(f.val), max(f.val) FROM de_fact f JOIN de_grp g ON g.item_id = f.item_id WHERE g.grp_id = 1 AND f.ts >= TIMESTAMP ''2025-01-01'' AND f.ts < TIMESTAMP ''2025-02-01''') AS dual_excl_unfilt_m1;
SELECT pg_temp.same('SELECT count(*), sum(f.val), min(f.val), max(f.val) FROM de_fact f JOIN de_grp g ON g.item_id = f.item_id WHERE g.grp_id = 1 AND f.ts >= TIMESTAMP ''2025-02-01'' AND f.ts < TIMESTAMP ''2025-03-01''') AS dual_excl_unfilt_m2;
SELECT pg_temp.same('SELECT count(*), sum(f.val), min(f.val), max(f.val) FROM de_fact f JOIN de_grp g ON g.item_id = f.item_id WHERE g.grp_id = 1 AND f.ts >= TIMESTAMP ''2025-06-01'' AND f.ts < TIMESTAMP ''2025-07-01''') AS dual_excl_unfilt_m6;
SELECT pg_temp.same('SELECT count(*), sum(f.val), min(f.val), max(f.val) FROM de_fact f JOIN de_grp g ON g.item_id = f.item_id WHERE g.grp_id = 1 AND f.deleted_at IS NULL AND f.ts >= TIMESTAMP ''2025-01-01'' AND f.ts < TIMESTAMP ''2025-02-01''') AS dual_excl_filt_m1;
SELECT pg_temp.same('SELECT count(*), sum(f.val), min(f.val), max(f.val) FROM de_fact f JOIN de_grp g ON g.item_id = f.item_id WHERE g.grp_id = 1 AND f.deleted_at IS NULL AND f.ts >= TIMESTAMP ''2025-03-01'' AND f.ts < TIMESTAMP ''2025-04-01''') AS dual_excl_filt_m3;

DROP TABLE de_fact, de_grp;

-- ============================================================================
-- T-P0-8: read_merged mixing flattened DayBlocks key + unflattened window_month_cube fallback
-- ============================================================================
CREATE TABLE rm_grp (item_id int NOT NULL, grp_id int NOT NULL, PRIMARY KEY (item_id, grp_id))
	WITH (autovacuum_enabled = false);
INSERT INTO rm_grp VALUES (1, 1), (2, 1), (3, 2), (4, 2);

-- Include a boolean column so scope cube shape has ndims = 1 (unflattened != flattened)
CREATE TABLE rm_fact (
	id int PRIMARY KEY,
	item_id int NOT NULL,
	ts timestamp NOT NULL,
	val int NOT NULL,
	flag boolean NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO rm_fact
SELECT i, 1 + (i % 2),
	TIMESTAMP '2025-01-01' + ((i - 1) % 60) * interval '1 day',
	i % 100,
	(i % 2) = 0
FROM generate_series(1, 600) i;

INSERT INTO rm_fact
SELECT 1000 + i, 3 + (i % 2),
	TIMESTAMP '2025-01-01' + ((i - 1) % 60) * interval '1 day',
	CASE WHEN i = 20 THEN 999999 ELSE i % 100 END,
	(i % 2) = 0
FROM generate_series(1, 600) i;

VACUUM ANALYZE rm_grp, rm_fact;
CREATE INDEX rm_idx ON rm_fact USING sift_col (id, item_id, ts, val, flag)
	WITH (key_order = 'item_id, id', track_changes = 'ctid',
		  scope = 'grp_id: item_id -> rm_grp(item_id, grp_id)');

-- Delete the MAX(val) row of grp_id = 2 inside the date range:
-- grp_id = 1 is clean -> served by DayBlocks (flattened, ndims = 0)
-- grp_id = 2 hits SIFT_SUB_BOUNDS on MAX(val) -> falls back to window_month_cube (unflattened, ndims = 1)
DELETE FROM rm_fact WHERE id = 1020;

SELECT pg_temp.same('SELECT count(*), sum(f.val), max(f.val), min(f.val) FROM rm_fact f JOIN rm_grp g ON g.item_id = f.item_id WHERE g.grp_id IN (1, 2) AND f.ts >= TIMESTAMP ''2025-01-05'' AND f.ts < TIMESTAMP ''2025-02-20''') AS read_merged_mixed_shapes;
SELECT pg_temp.same('SELECT count(*), sum(f.val), max(f.val), min(f.val) FROM rm_fact f JOIN rm_grp g ON g.item_id = f.item_id WHERE f.ts >= TIMESTAMP ''2025-01-05'' AND f.ts < TIMESTAMP ''2025-02-20''') AS read_merged_all_keys_mixed;

DROP TABLE rm_fact, rm_grp;

-- ============================================================================
-- T-P0-9: cube/merge.c + build_end.c max_part_gen when parts[0].part_gen > parts[last].part_gen
-- ============================================================================
SELECT sift._test_scope_summary('merge', 42) LIKE '%failures=0' AS merge_max_part_gen_ok;

-- Also verify SQL-level multi-partition compaction + parallel scope pack (P1-11) + incremental refresh
CREATE TABLE mp_grp (item_id int NOT NULL, grp_id int NOT NULL, PRIMARY KEY (item_id, grp_id))
	WITH (autovacuum_enabled = false);
INSERT INTO mp_grp SELECT i, 1 + (i % 6) FROM generate_series(1, 300) i;

CREATE TABLE mp_fact (id int PRIMARY KEY, item_id int NOT NULL, ts timestamp NOT NULL, val int NOT NULL)
	WITH (autovacuum_enabled = false);
INSERT INTO mp_fact
SELECT i, 1 + (i % 300), TIMESTAMP '2025-01-01' + ((i - 1) % 90) * interval '1 day', i % 70
FROM generate_series(1, 6000) i;
VACUUM ANALYZE mp_grp, mp_fact;

SET maintenance_work_mem = '1MB';
SET max_parallel_maintenance_workers = 2;
CREATE INDEX mp_idx ON mp_fact USING sift_col (id, item_id, ts, val)
	WITH (key_order = 'item_id, id', track_changes = 'ctid',
		  scope = 'grp_id: item_id -> mp_grp(item_id, grp_id)');

-- Insert more rows into low item_id range and compact partition 0 to give parts[0] a higher part_gen
INSERT INTO mp_fact
SELECT 10000 + i, 1 + (i % 10), TIMESTAMP '2025-04-01' + (i * interval '1 hour'), i % 50
FROM generate_series(1, 200) i;
SELECT bool_and(c.done) AS compacted
FROM (SELECT part_id, array_agg(part_gen ORDER BY part_gen) AS gens FROM sift.parts('mp_idx') WHERE part_gen > 0 GROUP BY part_id ORDER BY part_id LIMIT 1) p
CROSS JOIN LATERAL sift._test_f2_compact('mp_idx', p.part_id, NULL, p.gens) c;
SELECT sift._test_f2_scope_rebuild('mp_idx') >= 0 AS rebuilt_after_compact;
INSERT INTO mp_fact
SELECT 20000 + i, 1 + (i % 20), TIMESTAMP '2025-04-10' + (i * interval '1 hour'), i % 50
FROM generate_series(1, 100) i;
SELECT sift._test_f2_scope_refresh('mp_idx') >= 0 AS refreshed_after_rebuild;
SELECT pg_temp.same('SELECT g.grp_id, count(*), sum(f.val) FROM mp_fact f JOIN mp_grp g ON g.item_id = f.item_id GROUP BY 1 ORDER BY 1') AS mp_parity_ok;
SELECT (SELECT count(*) FROM sift.check('mp_idx')) = 0 AS mp_check_ok;

DROP TABLE mp_fact, mp_grp;

-- ============================================================================
-- T-P0-10: SCOPE_GRAIN_YEAR + ndims > 0 + uncompacted L0 row + MIN/MAX (sift_col + sift_table)
-- ============================================================================
CREATE TABLE yr_grp (item_id int NOT NULL, grp_id int NOT NULL, PRIMARY KEY (item_id, grp_id))
	WITH (autovacuum_enabled = false);
INSERT INTO yr_grp SELECT i, 1 FROM generate_series(1, 20) i;

CREATE TABLE yr_src (item_id int);
CREATE INDEX yr_j ON yr_src USING sift_col (item_id)
	WITH (scope = 'grp_id: item_id -> yr_grp(item_id, grp_id)', track_changes = 'ctid');

-- (a) sift_col with ndims > 0 (flag boolean) and ndims == 0
CREATE TABLE yr_fact (
	id int PRIMARY KEY,
	item_id int NOT NULL,
	ts timestamptz NOT NULL,
	val int NOT NULL,
	flag boolean NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO yr_fact
SELECT i, 1 + (i % 20), timestamptz '2024-01-15 12:00:00+00' + ((i % 300) || ' days')::interval, i, (i % 2) = 0
FROM generate_series(1, 5000) i;
VACUUM (FREEZE, ANALYZE) yr_grp, yr_fact;
CREATE INDEX yr_idx ON yr_fact USING sift_col (id, item_id, ts, val, flag)
	WITH (key_order = 'item_id, ts', track_changes = 'ctid',
		  scope = 'grp_id: item_id -> yr_grp(item_id, grp_id)');

CREATE TABLE yr_flat (
	id int PRIMARY KEY,
	item_id int NOT NULL,
	ts timestamptz NOT NULL,
	val int NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO yr_flat SELECT id, item_id, ts, val FROM yr_fact;
VACUUM (FREEZE, ANALYZE) yr_flat;
CREATE INDEX yr_flat_idx ON yr_flat USING sift_col (id, item_id, ts, val)
	WITH (key_order = 'item_id, ts', track_changes = 'ctid',
		  scope = 'grp_id: item_id -> yr_grp(item_id, grp_id)');

-- Uncompacted L0 rows in settled year (2024) and new year (2025)
INSERT INTO yr_fact VALUES (99999, 1, timestamptz '2024-06-01 00:00:00+00', 100000, true);
INSERT INTO yr_fact VALUES (99998, 2, timestamptz '2025-02-01 00:00:00+00', -50, false);
INSERT INTO yr_flat VALUES (99999, 1, timestamptz '2024-06-01 00:00:00+00', 100000);
INSERT INTO yr_flat VALUES (99998, 2, timestamptz '2025-02-01 00:00:00+00', -50);

EXPLAIN (COSTS OFF)
SELECT date_trunc('year', f.ts), count(*), min(f.val), max(f.val), sum(f.val)
FROM yr_fact f JOIN yr_grp g ON g.item_id = f.item_id WHERE g.grp_id = 1 GROUP BY 1 ORDER BY 1;

SELECT pg_temp.same('SELECT date_trunc(''year'', f.ts), count(*), min(f.val), max(f.val), sum(f.val) FROM yr_fact f JOIN yr_grp g ON g.item_id = f.item_id WHERE g.grp_id = 1 GROUP BY 1 ORDER BY 1') AS yr_col_l0_ndims;
SELECT pg_temp.same('SELECT date_trunc(''year'', f.ts), count(*), min(f.val), max(f.val), sum(f.val) FROM yr_flat f JOIN yr_grp g ON g.item_id = f.item_id WHERE g.grp_id = 1 GROUP BY 1 ORDER BY 1') AS yr_col_l0_flat;

UPDATE yr_fact SET val = 200000 WHERE id = 5000;
DELETE FROM yr_fact WHERE id = 1;
SELECT pg_temp.same('SELECT date_trunc(''year'', f.ts), count(*), min(f.val), max(f.val), sum(f.val) FROM yr_fact f JOIN yr_grp g ON g.item_id = f.item_id WHERE g.grp_id = 1 GROUP BY 1 ORDER BY 1') AS yr_col_l0_upd_del;

-- (b) sift_table with ndims > 0 + uncompacted L0 + UPDATE/DELETE
CREATE TABLE yr_tbl (
	id int PRIMARY KEY,
	item_id int NOT NULL,
	ts timestamptz NOT NULL,
	val int NOT NULL,
	flag boolean NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('yr_tbl', 'scope', 'grp_id: item_id -> yr_grp(item_id, grp_id)');
INSERT INTO yr_tbl
SELECT i, 1 + (i % 20), timestamptz '2024-01-15 12:00:00+00' + ((i % 300) || ' days')::interval, i, (i % 2) = 0
FROM generate_series(1, 5000) i;
VACUUM (FREEZE, ANALYZE) yr_tbl;

INSERT INTO yr_tbl VALUES (99999, 1, timestamptz '2024-06-01 00:00:00+00', 100000, true);
INSERT INTO yr_tbl VALUES (99998, 2, timestamptz '2025-02-01 00:00:00+00', -50, false);

EXPLAIN (COSTS OFF)
SELECT date_trunc('year', f.ts), count(*), min(f.val), max(f.val), sum(f.val)
FROM yr_tbl f JOIN yr_grp g ON g.item_id = f.item_id WHERE g.grp_id = 1 GROUP BY 1 ORDER BY 1;

SELECT pg_temp.same('SELECT date_trunc(''year'', f.ts), count(*), min(f.val), max(f.val), sum(f.val) FROM yr_tbl f JOIN yr_grp g ON g.item_id = f.item_id WHERE g.grp_id = 1 GROUP BY 1 ORDER BY 1') AS yr_tbl_l0_ndims;

UPDATE yr_tbl SET val = 200000 WHERE id = 5000;
DELETE FROM yr_tbl WHERE id = 1;
SELECT pg_temp.same('SELECT date_trunc(''year'', f.ts), count(*), min(f.val), max(f.val), sum(f.val) FROM yr_tbl f JOIN yr_grp g ON g.item_id = f.item_id WHERE g.grp_id = 1 GROUP BY 1 ORDER BY 1') AS yr_tbl_l0_upd_del;

DROP TABLE yr_tbl, yr_flat, yr_fact, yr_src, yr_grp;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
