-- Memory bounds across Sift Scope Summary, Sift Projection, Sift Scope Scan, and Sift Aggregate wide-value spill:
-- every operator stays within <= 2.5 * work_mem and preserves exact parity with native PostgreSQL execution.
CREATE EXTENSION pg_sift_test;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.test_create_format1 = off;
SET hash_mem_multiplier = 1;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;

CREATE TABLE sm_scope (entity_id int NOT NULL, grp_id int NOT NULL, PRIMARY KEY (entity_id, grp_id)) WITH (autovacuum_enabled = false);
-- Many scope groups (grp_id 10..4009) for Sift Scope Summary spill + overlapping keys 2..5 for scope_dedup over work_mem
INSERT INTO sm_scope SELECT 1 + ((m - 1) % 6000), 10 + ((m - 1) % 4000) FROM generate_series(1, 6000) m;
INSERT INTO sm_scope SELECT m, g FROM generate_series(1, 2000) m, generate_series(2, 5) g;
CREATE INDEX sm_scope_idx ON sm_scope USING sift_col (entity_id, grp_id) WITH (track_changes = 'ctid');

CREATE TABLE sm_facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	event_date date NOT NULL,
	cat int NOT NULL,
	val int NOT NULL,
	wide_k text NOT NULL,
	wide_v text NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO sm_facts
SELECT i,
       1 + ((i * 7919) % 6000),
       DATE '2025-01-01' + (i % 60),
       i % 20,
       i % 97,
       'wk_' || lpad((i % 200)::text, 4, '0') || '_' || repeat('k', 900),
       repeat('v_' || (i % 200)::text || '_', 80)
FROM generate_series(1, 12000) i;

CREATE INDEX sm_facts_col ON sm_facts USING sift_col (id, entity_id, event_date, cat, val, wide_k, wide_v)
	WITH (key_order = 'entity_id, event_date', preagg = 'off',
		  scope = 'grp_id: entity_id -> sm_scope(entity_id, grp_id) max_multiplicity(8)');
VACUUM (FREEZE, ANALYZE) sm_facts;
CREATE INDEX p_by_ent ON sm_facts USING sift_preagg (entity_id, cat) INCLUDE (val)
	WITH (measures = 'count(*), sum(val)', granularity = 'granule', base = 'sm_facts_col');
VACUUM (ANALYZE) sm_scope;

CREATE FUNCTION sm_check(q text, wm text, scope_name text, OUT parity bool, OUT peak int8, OUT budget int8, OUT ratio numeric)
LANGUAGE plpgsql AS $$
DECLARE a text; b text; wm_bytes int8;
BEGIN
	PERFORM sift._test_mem_highwater(true);
	PERFORM set_config('work_mem', wm, true);
	SET LOCAL sift.enable_agg = on;
	SET LOCAL sift.agg_force = on;
	EXECUTE format('SELECT md5(coalesce(string_agg(r::text, E''\n'' ORDER BY r::text), '''')) FROM (%s) r', q) INTO a;
	SELECT h.peak, h.budget INTO peak, budget FROM sift._test_mem_highwater(true) h WHERE h.scope = scope_name;
	SET LOCAL sift.enable_agg = off;
	EXECUTE format('SELECT md5(coalesce(string_agg(r::text, E''\n'' ORDER BY r::text), '''')) FROM (%s) r', q) INTO b;
	RESET sift.enable_agg;
	RESET sift.agg_force;
	wm_bytes := pg_size_bytes(wm);
	parity := a IS NOT DISTINCT FROM b;
	ratio := round(coalesce(peak, 0)::numeric / wm_bytes::numeric, 3);
END $$;

-- 1. Sift Scope Summary with many groups spilling to tuplestore at work_mem = 128kB (<= 2.5 * work_mem)
SELECT parity, peak > 0 AS tracked, peak <= 2.5 * pg_size_bytes('128kB') AS peak_bounded
FROM sm_check(
	'SELECT g.grp_id, count(*) AS c, sum(f.val) AS s FROM sm_facts f JOIN sm_scope g ON g.entity_id = f.entity_id GROUP BY 1',
	'128kB', 'agg_scope_summary');

-- 2. Sift Preagg materialization and handoff within <= 2.5 * work_mem.
SELECT parity, peak > 0 AS tracked, peak <= 2.5 * pg_size_bytes('256kB') AS peak_bounded
FROM sm_check(
	'SELECT entity_id, cat, count(*) AS c, sum(val) AS s FROM sm_facts GROUP BY 1, 2',
	'256kB', 'agg_group');
SELECT parity, peak > 0 AS tracked, peak <= 2.5 * pg_size_bytes('128kB') AS peak_bounded
FROM sm_check(
	'SELECT entity_id, cat, count(*) AS c, sum(val) AS s FROM sm_facts WHERE cat = 1 GROUP BY 1, 2',
	'128kB', 'agg_group');

-- 3. Sift Scope Scan dedup honors sift_mem_over(&mt) cleanly at work_mem = 64kB
SELECT parity, peak > 0 AS dedup_ran, peak <= 2.5 * pg_size_bytes('64kB') AS peak_bounded
FROM sm_check(
	'SELECT count(*) AS c, sum(f.val) AS s FROM sm_facts f JOIN sm_scope g ON g.entity_id = f.entity_id WHERE g.grp_id IN (2,3,4,5) AND f.val > 10',
	'64kB', 'agg_scope_dedup');

-- 4. Sift Aggregate wide-value single-batch + n%64 spill cadence + CUBE within <= 2.5 * work_mem
SELECT parity, peak > 0 AS tracked, peak <= 2.5 * pg_size_bytes('512kB') AS wide_peak_bounded
FROM sm_check(
	'SELECT wide_k, md5(min(wide_v)) AS mn, md5(max(wide_v)) AS mx FROM sm_facts GROUP BY wide_k',
	'512kB', 'agg_group');

SELECT parity, coalesce(peak, 0) <= 2.5 * pg_size_bytes('256kB') AS cube_peak_bounded
FROM sm_check(
	'SELECT cat, (id % 5) AS sub, count(*) AS c, sum(val) AS s FROM sm_facts GROUP BY CUBE(cat, (id % 5))',
	'256kB', 'agg_group_nospill');

RESET seq_page_cost;
RESET random_page_cost;
RESET hash_mem_multiplier;
DROP FUNCTION sm_check(text, text, text);
DROP TABLE sm_facts, sm_scope;
DROP EXTENSION pg_sift_test;
