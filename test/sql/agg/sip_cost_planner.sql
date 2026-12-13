-- Track P1-C: SBBF SIP Layer A granule pruning + SSP_EXACT on sift_table,
-- f2/agg cost inversions, and zero-I/O planner stats & cte.c double-plan gating.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

-- 1. SBBF SIP Layer A granule pruning on sift_col & sift_table + SSP_EXACT on sift_table
CREATE TABLE dims (id int PRIMARY KEY, bucket int NOT NULL, label text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO dims SELECT i, i % 10, 'd' || (i % 5) FROM generate_series(1, 500) i;

CREATE TABLE dims_fanout (id int NOT NULL, label text NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO dims_fanout SELECT (i - 1) / 4 + 1, 'f' || (i % 5) FROM generate_series(1, 2000) i;

CREATE TABLE facts (id int PRIMARY KEY, dim_id int NOT NULL, event_date date NOT NULL, amount int NOT NULL) WITH (autovacuum_enabled = false);
-- 100K rows spans 12+ 8192-row granules so SBBF SIP pruning skips multiple granules on sift_col
INSERT INTO facts SELECT i, 1 + (i - 1) / 200, date '2025-01-01' + (i % 180), i % 100 FROM generate_series(1, 100000) i;
CREATE INDEX facts_col ON facts USING sift_col (id, dim_id, event_date, amount) WITH (key_order = 'dim_id');

CREATE TABLE facts_tbl (id int, dim_id int NOT NULL, event_date date NOT NULL, amount int NOT NULL) USING sift_table;
-- 100K rows spans 12+ 8192-row granules so SBBF SIP and SSP_EXACT prune multiple granules on sift_table
INSERT INTO facts_tbl SELECT i, 1 + (i - 1) / 200, date '2025-01-01' + ((i - 1) / 600), i % 100 FROM generate_series(1, 100000) i;
VACUUM (FREEZE, ANALYZE) dims, dims_fanout, facts, facts_tbl;

CREATE FUNCTION sip_check(q text)
RETURNS TABLE (has_sip bool, granules_pruned_gt0 bool, rows_before_lt_all bool, parity_ok bool)
LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
	node jsonb;
	diff bigint;
BEGIN
	SET LOCAL enable_seqscan = off;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_indexonlyscan = off;
	SET LOCAL enable_bitmapscan = off;
	EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
	SELECT p INTO node FROM jsonb_path_query(j, 'strict $.**') p
		WHERE jsonb_typeof(p) = 'object' AND p ->> 'Custom Plan Provider' = 'Sift Join Filter' LIMIT 1;
	has_sip := node IS NOT NULL;
	granules_pruned_gt0 := coalesce((node ->> 'Granules Pruned')::bigint, 0) > 0;
	rows_before_lt_all := coalesce((node ->> 'Rows Before Join Filter')::bigint, 100000) < 100000;
	EXECUTE 'CREATE TEMP TABLE r_on ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL enable_seqscan = on;
	EXECUTE 'CREATE TEMP TABLE r_off ON COMMIT DROP AS ' || q;
	SELECT count(*) INTO diff FROM ((TABLE r_on EXCEPT ALL TABLE r_off) UNION ALL (TABLE r_off EXCEPT ALL TABLE r_on)) d;
	DROP TABLE r_on, r_off;
	parity_ok := diff = 0;
	RETURN NEXT;
END $$;

-- Exact mode SIP (ndv <= 64) on sift_col and sift_table
SELECT 'col_exact' AS kind, * FROM sip_check('SELECT f.id, d.label FROM facts f JOIN dims d ON d.id = f.dim_id WHERE d.id <= 20');
SELECT 'tbl_exact' AS kind, * FROM sip_check('SELECT f.id, d.label FROM facts_tbl f JOIN dims d ON d.id = f.dim_id WHERE d.id <= 20');

-- Bloom mode SIP (ndv > 64: 71 keys at [1..35] U [465..500], so min=1..max=500 cannot prune middle granules; only SBBF prunes them!)
SELECT 'col_bloom' AS kind, * FROM sip_check('SELECT f.id, d.label FROM facts f JOIN dims d ON d.id = f.dim_id WHERE d.id <= 35 OR d.id >= 465');
SELECT 'tbl_bloom' AS kind, * FROM sip_check('SELECT f.id, d.label FROM facts_tbl f JOIN dims d ON d.id = f.dim_id WHERE d.id <= 35 OR d.id >= 465');

-- Combined SIP + normal zone-map predicate on sift_col & sift_table (passing SIP must not bypass zone-map pruning)
SELECT 'col_sip_plus_zone' AS kind, * FROM sip_check('SELECT f.id, d.label FROM facts f JOIN dims d ON d.id = f.dim_id WHERE d.id <= 20 AND f.amount > 1000');
SELECT 'tbl_sip_plus_zone' AS kind, * FROM sip_check('SELECT f.id, d.label FROM facts_tbl f JOIN dims d ON d.id = f.dim_id WHERE d.id <= 20 AND f.amount > 1000');

-- SSP_EXACT star-key pushdown on sift_table (granule pruning before decode + exact parity)
CREATE FUNCTION star_tbl_check(q text)
RETURNS TABLE (used_agg bool, pruned_gt0 bool, parity_ok bool)
LANGUAGE plpgsql AS $$
DECLARE
	l text;
	diff bigint;
BEGIN
	used_agg := false;
	pruned_gt0 := false;
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q LOOP
		IF l ~ 'Custom Scan \(Sift ' THEN used_agg := true; END IF;
		IF l ~ 'Granules: [0-9]+ scanned, [1-9][0-9]* pruned by zone map' THEN pruned_gt0 := true; END IF;
	END LOOP;
	EXECUTE 'CREATE TEMP TABLE r_on ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'CREATE TEMP TABLE r_off ON COMMIT DROP AS ' || q;
	SELECT count(*) INTO diff FROM ((TABLE r_on EXCEPT ALL TABLE r_off) UNION ALL (TABLE r_off EXCEPT ALL TABLE r_on)) d;
	DROP TABLE r_on, r_off;
	parity_ok := diff = 0;
	RETURN NEXT;
END $$;

SELECT 'tbl_ssp_exact' AS kind, * FROM star_tbl_check(
	'SELECT d.label, count(*) AS c, sum(f.amount) AS s FROM facts_tbl f JOIN dims d ON d.id = f.dim_id WHERE d.id IN (5, 250, 495) GROUP BY d.label');

-- 2. Cost inversions: point_cost startup <= total, full f2 scan beats SeqScan, B-tree wins 1-row lookup, multi-key spill > 0, fanout cost > 1:1
CREATE TABLE entities (id bigint PRIMARY KEY, entity_key bigint NOT NULL, dim_id int NOT NULL, amount int NOT NULL, payload text NOT NULL) WITH (autovacuum_enabled = false);
-- 100K wide rows creates enough heap pages to distinguish f2 Index Only Scan vs SeqScan and B-tree point cost
INSERT INTO entities SELECT i, (i * 7919) % 1000003, i % 50, i % 1000, repeat('p', 600) FROM generate_series(1, 100000) i;
CREATE INDEX entities_col ON entities USING sift_col (id, entity_key, dim_id, amount) WITH (key_order = 'id');
VACUUM (FREEZE, ANALYZE) entities;

CREATE FUNCTION plan_root(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
	EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
	RETURN j -> 0 -> 'Plan';
END $$;

-- 2a. point_cost: Startup Cost <= Total Cost on parameterized 1-row point lookup & standalone lookup
CREATE TABLE point_keys (k bigint NOT NULL) WITH (autovacuum_enabled = false);
INSERT INTO point_keys VALUES (7919);
ANALYZE point_keys;
SET sift.enable_agg = off;
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SELECT bool_and((p ->> 'Startup Cost')::float8 <= (p ->> 'Total Cost')::float8) AS point_startup_le_total
FROM jsonb_path_query(
	(SELECT plan_root('SELECT e.entity_key FROM point_keys pk JOIN entities e ON e.entity_key = pk.k')),
	'strict $.**') p
WHERE jsonb_typeof(p) = 'object' AND p ? 'Startup Cost' AND p ? 'Total Cost';
RESET enable_hashjoin;
RESET enable_mergejoin;
SET random_page_cost = 1.1;
SELECT (p ->> 'Startup Cost')::float8 <= (p ->> 'Total Cost')::float8 AS point_ssd_ok
FROM (SELECT plan_root('SELECT entity_key FROM entities WHERE entity_key = 7919') AS p) s;
RESET random_page_cost;
RESET enable_seqscan;
RESET enable_bitmapscan;

-- 2b. Full analytical scan: f2 Index Only Scan beats SeqScan on wide table
SELECT (p ->> 'Node Type') = 'Index Only Scan' AND (p ->> 'Index Name') = 'entities_col' AS f2_beats_seqscan
FROM (SELECT plan_root('SELECT dim_id, amount FROM entities') AS p) s;

-- 2c. 1-row point lookup: B-tree primary key still wins
SELECT (p ->> 'Index Name') = 'entities_pkey' AS btree_wins_point
FROM (SELECT plan_root('SELECT id, amount FROM entities WHERE id = 42') AS p) s;
RESET sift.enable_agg;

-- 2d. Multi-key GROUP BY spill cost > 0 under tight work_mem
SET work_mem = '512kB';
SET hash_mem_multiplier = 1;
SELECT (SELECT scan_cost FROM sift.explain_why('SELECT id, dim_id, count(*) FROM entities GROUP BY id, dim_id') LIMIT 1) AS tight_cost \gset
SET work_mem = '64MB';
SELECT (SELECT scan_cost FROM sift.explain_why('SELECT id, dim_id, count(*) FROM entities GROUP BY id, dim_id') LIMIT 1) AS wide_cost \gset
SELECT :tight_cost > :wide_cost AS multikey_spill_gt0;
RESET work_mem;
RESET hash_mem_multiplier;

-- 2e. Join fanout > 1.0 reflected in Sift Aggregate cost
SELECT (plan_root('SELECT d.label, count(*), sum(f.amount) FROM facts f JOIN dims d ON d.id = f.dim_id GROUP BY d.label') ->> 'Total Cost')::float8 AS cost_1x \gset
SELECT (plan_root('SELECT d.label, count(*), sum(f.amount) FROM facts f JOIN dims_fanout d ON d.id = f.dim_id GROUP BY d.label') ->> 'Total Cost')::float8 AS cost_4x \gset
SELECT :cost_4x > :cost_1x AS fanout_cost_higher;

-- 3. Zero-I/O planner stats: F2CardView SHM cache + jsonb_paths_exact cache + cte.c gating
-- 3a. F2CardView survives DISCARD ALL with 0 rebuilds
EXPLAIN (COSTS OFF) SELECT count(*) FROM facts WHERE dim_id > 10;
SELECT value AS built0 FROM sift.stats() WHERE name = 'leaf_stats_built' \gset
SELECT value AS shared0 FROM sift.stats() WHERE name = 'leaf_stats_shared' \gset
DISCARD ALL;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
EXPLAIN (COSTS OFF) SELECT count(*) FROM facts WHERE dim_id > 10;
SELECT
	(SELECT value FROM sift.stats() WHERE name = 'leaf_stats_built') = :built0 AS card_zero_rebuild,
	(SELECT value FROM sift.stats() WHERE name = 'leaf_stats_shared') > :shared0 AS card_shm_hit;

-- Manifest shrink after SHM card load: ensure_col() must not read past shrunk granules
CREATE TABLE shrink_tbl (id int NOT NULL, k1 int NOT NULL, k2 int NOT NULL) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO shrink_tbl SELECT g, g % 50, g % 100 FROM generate_series(1, 50000) g;
VACUUM (FREEZE, ANALYZE) shrink_tbl;
EXPLAIN (COSTS OFF) SELECT count(*) FROM shrink_tbl WHERE k1 > 10;
DISCARD ALL;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
DELETE FROM shrink_tbl WHERE id > 500;
VACUUM (FREEZE, ANALYZE) shrink_tbl;
SELECT count(*) FROM shrink_tbl WHERE k2 > 10;
DROP TABLE shrink_tbl;

-- 3b. jsonb_paths_exact & jsonb_float8_paths_bounded cache avoids repeated part opens
CREATE TABLE metrics (id int, dim_id int NOT NULL, payload jsonb) USING sift_table;
SELECT sift.table_set_paths('metrics', 'payload', 'payload->score float8');
INSERT INTO metrics SELECT i, i % 10, jsonb_build_object('score', (i % 100)::float8) FROM generate_series(1, 20000) i;
VACUUM (FREEZE, ANALYZE) metrics;
-- Warm up and verify parity + 0 shared reads on repeated EXPLAIN
SELECT dim_id, count(*), round(sum((payload->>'score')::numeric), 2) AS s, round(avg((payload->>'score')::float8)::numeric, 4) AS a
FROM metrics GROUP BY dim_id ORDER BY dim_id LIMIT 3;
CREATE FUNCTION plan_buffers(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE j jsonb;
BEGIN
	EXECUTE 'EXPLAIN (BUFFERS, FORMAT JSON) ' || q INTO j;
	RETURN coalesce((j -> 0 -> 'Planning' ->> 'Shared Hit Blocks')::bigint, 0) +
		coalesce((j -> 0 -> 'Planning' ->> 'Shared Read Blocks')::bigint, 0);
END $$;
-- Repeated EXPLAIN after warm-up touches only Block 0 metadata in shared_buffers (0 disk part opens)
SELECT plan_buffers('SELECT dim_id, sum((payload->>''score'')::numeric), avg((payload->>''score'')::float8) FROM metrics GROUP BY dim_id') AS pb_warm1 \gset
SELECT plan_buffers('SELECT dim_id, sum((payload->>''score'')::numeric), avg((payload->>''score'')::float8) FROM metrics GROUP BY dim_id') AS pb_warm2 \gset
SELECT :pb_warm2 <= 4 AS jsonb_zero_plan_buffers;
-- Invalidation: inserting a non-numeric payload must not use stale exactness cache
INSERT INTO metrics VALUES (20001, 0, '{"score":"oops"}'::jsonb);
SELECT dim_id, count(*) FROM metrics WHERE dim_id = 0 AND (payload->>'score') = 'oops' GROUP BY dim_id;

-- 3c. cte.c does not double-plan ineligible queries (FOR UPDATE, RLS)
CREATE FUNCTION plan_tick(i int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RAISE NOTICE 'planned'; RETURN i; END $$;
CREATE ROLE rls_reader;
GRANT SELECT ON facts TO rls_reader;
ALTER TABLE facts ENABLE ROW LEVEL SECURITY;
CREATE POLICY p_facts ON facts FOR SELECT TO rls_reader USING (dim_id > 0);
SET client_min_messages = notice;
DO $$
BEGIN
	RAISE NOTICE 'case_for_update';
	EXECUTE $q$EXPLAIN (COSTS OFF)
		WITH d AS MATERIALIZED (SELECT id FROM facts WHERE dim_id < 5)
		SELECT f.id FROM facts f JOIN d ON d.id = f.id WHERE f.amount > plan_tick(0) FOR UPDATE OF f$q$;
END $$;
SET ROLE rls_reader;
DO $$
BEGIN
	RAISE NOTICE 'case_rls';
	EXECUTE $q$EXPLAIN (COSTS OFF)
		WITH d AS MATERIALIZED (SELECT id FROM facts WHERE dim_id < 5)
		SELECT count(*) FROM facts f JOIN d ON d.id = f.id WHERE f.amount > plan_tick(0)$q$;
END $$;
RESET ROLE;
SET client_min_messages = warning;
ALTER TABLE facts DISABLE ROW LEVEL SECURITY;
DROP POLICY p_facts ON facts;
REVOKE SELECT ON facts FROM rls_reader;
DROP ROLE rls_reader;

DROP FUNCTION plan_tick(int), plan_buffers(text), plan_root(text), star_tbl_check(text), sip_check(text);
DROP TABLE point_keys, metrics, entities, facts_tbl, facts, dims_fanout, dims;
