-- Lane F + Lane G gate: per-part map inference reduction.
-- Accumulates exact per-dict-code counts within each part before emitting to the leader tuplesort,
-- bounding tuplesort entries by distinct (part, dict_code) rather than per-granule cell count,
-- while preserving exact top-K / tie-breaking semantics and EXCEPT ALL query parity.
CREATE EXTENSION pg_sift_test CASCADE;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET TimeZone = 'UTC';

CREATE TABLE dim_pairs (
	entity_id int NOT NULL,
	group_id int NOT NULL,
	PRIMARY KEY (entity_id, group_id)
) WITH (autovacuum_enabled = false);

INSERT INTO dim_pairs
SELECT e, 1 + (e * 17 + j * 7) % 12
FROM generate_series(1, 600) e, generate_series(0, 1) j
ON CONFLICT DO NOTHING;

CREATE TABLE facts (
	id int PRIMARY KEY,
	entity_id int NOT NULL,
	ts date NOT NULL,
	metric int NOT NULL,
	attrs jsonb NOT NULL
) WITH (autovacuum_enabled = false);

-- 131072 rows = 16 full 8192-row granules across multiple parts.
-- 40 distinct map keys with deterministic frequencies and exact ties:
--   hot keys k00..k09 appear on every row (count = 131072)
--   mid keys k10..k29 appear on half of rows (count = 65536, exact tie across 20 keys -> lexical order)
--   cold keys k30..k39 appear on 1/8 of rows (count = 16384)
-- With base measure `metric` (slot 0), SIFT_SCOPE_MEAS_CAP = 128 leaves 127 map slots:
-- all 40 keys fit in frequency then lexical order (k00..k09, k10..k29, k30..k39).
INSERT INTO facts
SELECT
	i,
	1 + (i * 131) % 600,
	DATE '2025-01-01' + (i % 180),
	i % 100,
	jsonb_build_object(
		'k00', (i % 11) + 0.5, 'k01', (i % 13) + 0.5, 'k02', (i % 17) + 0.5,
		'k03', (i % 19) + 0.5, 'k04', (i % 23) + 0.5, 'k05', (i % 29) + 0.5,
		'k06', (i % 31) + 0.5, 'k07', (i % 37) + 0.5, 'k08', (i % 41) + 0.5,
		'k09', (i % 43) + 0.5
	)
	|| CASE WHEN (i % 2) = 0 THEN jsonb_build_object(
		'k10', (i % 7) + 1.0, 'k11', (i % 7) + 2.0, 'k12', (i % 7) + 3.0,
		'k13', (i % 7) + 4.0, 'k14', (i % 7) + 5.0, 'k15', (i % 7) + 6.0,
		'k16', (i % 7) + 7.0, 'k17', (i % 7) + 8.0, 'k18', (i % 7) + 9.0,
		'k19', (i % 7) + 10.0, 'k20', (i % 7) + 11.0, 'k21', (i % 7) + 12.0,
		'k22', (i % 7) + 13.0, 'k23', (i % 7) + 14.0, 'k24', (i % 7) + 15.0,
		'k25', (i % 7) + 16.0, 'k26', (i % 7) + 17.0, 'k27', (i % 7) + 18.0,
		'k28', (i % 7) + 19.0, 'k29', (i % 7) + 20.0
	) ELSE '{}'::jsonb END
	|| CASE WHEN (i % 8) = 0 THEN jsonb_build_object(
		'k30', 1.5, 'k31', 2.5, 'k32', 3.5, 'k33', 4.5, 'k34', 5.5,
		'k35', 6.5, 'k36', 7.5, 'k37', 8.5, 'k38', 9.5, 'k39', 10.5
	) ELSE '{}'::jsonb END
-- 131072 rows span multiple parts/granules so per-part map-key inference merges across parts rather than single-part fastpath
FROM generate_series(1, 131072) i;

VACUUM ANALYZE facts, dim_pairs;

CREATE FUNCTION scope_info_num(idx regclass, what text) RETURNS bigint LANGUAGE sql AS
$$ SELECT (regexp_match(sift._test_f2_scope_info(idx, 0), what || '=([0-9]+)'))[1]::bigint $$;

SET maintenance_work_mem = '8MB';
SET max_parallel_maintenance_workers = 0;

CREATE INDEX facts_map_scope ON facts USING sift_col (id, entity_id, ts, metric, attrs)
WITH (
	key_order = 'entity_id, id',
	paths = 'attrs.* float8',
	scope = 'group_id: entity_id -> dim_pairs(entity_id, group_id)'
);

-- Initial build infers map keys from phase 1; record exact inferred keys and digest.
SELECT
	scope_info_num('facts_map_scope', 'granules') >= 16 AS enough_granules,
	sift._test_f2_scope_map_keys('facts_map_scope', 0) = ARRAY[
		'k00','k01','k02','k03','k04','k05','k06','k07','k08','k09',
		'k10','k11','k12','k13','k14','k15','k16','k17','k18','k19',
		'k20','k21','k22','k23','k24','k25','k26','k27','k28','k29',
		'k30','k31','k32','k33','k34','k35','k36','k37','k38','k39'
	] AS exact_p1_keys,
	(SELECT count(*) FROM sift.check('facts_map_scope')) AS check_bad;

-- Serial scope rebuild exercises sift_f2s_maps_infer -> sift_f2s_maps_count -> sift_f2s_maps_sort_put.
-- With per-part reduction, tuplesort emissions are bounded by parts * 40 (at most 1 entry per (part, dict_code)),
-- far below granules * 40 (unreduced per-granule preagg cell emission) and row count.
SELECT sift._test_f2_scope_map_infer_puts(true) >= 0 AS counter_reset;
SELECT sift._test_f2_scope_rebuild('facts_map_scope') IS NOT NULL AS serial_rebuilt;

WITH stats AS (
	SELECT
		sift._test_f2_scope_map_infer_puts(true) AS puts,
		scope_info_num('facts_map_scope', 'parts') AS nparts,
		scope_info_num('facts_map_scope', 'granules') AS ngranules
)
SELECT
	puts > 0 AS emitted_some,
	puts <= nparts * 40 AS bounded_by_part_dict,
	puts < ngranules * 40 AS strictly_below_granule_cells,
	sift._test_f2_scope_map_keys('facts_map_scope', 0) = ARRAY[
		'k00','k01','k02','k03','k04','k05','k06','k07','k08','k09',
		'k10','k11','k12','k13','k14','k15','k16','k17','k18','k19',
		'k20','k21','k22','k23','k24','k25','k26','k27','k28','k29',
		'k30','k31','k32','k33','k34','k35','k36','k37','k38','k39'
	] AS exact_serial_keys
FROM stats;

SELECT sift._test_f2_scope_digest('facts_map_scope', 0) AS serial_digest \gset

-- Parallel scope rebuild exercises build_par.c -> sift_f2s_maps_count -> collect_maps -> sift_f2s_maps_sort_put.
SET max_parallel_maintenance_workers = 2;
SET maintenance_work_mem = '64MB';
SELECT sift._test_f2_scope_rebuild('facts_map_scope') >= 0 AS parallel_rebuilt;

WITH stats AS (
	SELECT
		sift._test_f2_scope_map_infer_puts(true) AS puts,
		scope_info_num('facts_map_scope', 'parts') AS nparts,
		scope_info_num('facts_map_scope', 'granules') AS ngranules
)
SELECT
	puts > 0 AS par_emitted_some,
	puts <= nparts * 40 AS par_bounded_by_part_dict,
	puts < ngranules * 40 AS par_strictly_below_granule_cells,
	sift._test_f2_scope_map_keys('facts_map_scope', 0) = ARRAY[
		'k00','k01','k02','k03','k04','k05','k06','k07','k08','k09',
		'k10','k11','k12','k13','k14','k15','k16','k17','k18','k19',
		'k20','k21','k22','k23','k24','k25','k26','k27','k28','k29',
		'k30','k31','k32','k33','k34','k35','k36','k37','k38','k39'
	] AS exact_par_keys,
	sift._test_f2_scope_digest('facts_map_scope', 0) = :'serial_digest' AS par_matches_serial,
	(SELECT count(*) FROM sift.check('facts_map_scope')) AS check_bad
FROM stats;

-- Exact EXCEPT ALL parity against native PostgreSQL (materialized CTE bypasses sift_col).
SET sift.agg_force = on;
WITH sift_ans AS (
	SELECT
		d.group_id,
		count(*) AS n,
		sum(f.metric) AS sum_metric,
		round(sum((f.attrs->>'k00')::float8)::numeric, 2) AS sum_k00,
		round(sum((f.attrs->>'k15')::float8)::numeric, 2) AS sum_k15,
		round(sum((f.attrs->>'k30')::float8)::numeric, 2) AS sum_k30,
		count((f.attrs->>'k30')::float8) AS cnt_k30
	FROM facts f
	JOIN dim_pairs d ON d.entity_id = f.entity_id
	WHERE d.group_id IN (1, 5, 9, 12)
	GROUP BY d.group_id
),
pg_ans AS (
	WITH f AS MATERIALIZED (SELECT * FROM facts)
	SELECT
		d.group_id,
		count(*) AS n,
		sum(f.metric) AS sum_metric,
		round(sum((f.attrs->>'k00')::float8)::numeric, 2) AS sum_k00,
		round(sum((f.attrs->>'k15')::float8)::numeric, 2) AS sum_k15,
		round(sum((f.attrs->>'k30')::float8)::numeric, 2) AS sum_k30,
		count((f.attrs->>'k30')::float8) AS cnt_k30
	FROM f
	JOIN dim_pairs d ON d.entity_id = f.entity_id
	WHERE d.group_id IN (1, 5, 9, 12)
	GROUP BY d.group_id
)
SELECT
	(SELECT count(*) FROM (SELECT * FROM sift_ans EXCEPT ALL SELECT * FROM pg_ans) a) AS extra_in_sift,
	(SELECT count(*) FROM (SELECT * FROM pg_ans EXCEPT ALL SELECT * FROM sift_ans) b) AS missing_in_sift;
RESET sift.agg_force;

DROP INDEX facts_map_scope;
DROP FUNCTION scope_info_num(regclass, text);
DROP TABLE facts, dim_pairs;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
