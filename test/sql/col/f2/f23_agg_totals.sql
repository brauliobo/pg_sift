-- Format 2.3 Track A2: SEC_AGG_TOTALS (0x0216) persistent granule/part aggregate totals.
-- Proves zero decoded payload granules on clean SUM/AVG/COUNT/MIN/MAX ranges in
-- Sift Aggregate and Sift Two-Level Aggregate, and exact parity vs sift.enable_agg = off
-- across NULLs, scaled numerics, 64-bit SUM overflow into 128-bit, numeric NaN exceptions,
-- deletion vectors (DV), column deltas (col_delta), and residual predicates.

CREATE EXTENSION pg_sift_test CASCADE;

SET sift.test_create_format1 = off;
SET sift.async_maintenance = off;
SET sift.test_limits = 'f2_granule_rows=256';
SET max_parallel_workers_per_gather = 0;
SET enable_seqscan = off;

CREATE SCHEMA f23_agg_totals_s;
SET search_path = f23_agg_totals_s, public;

-- Helper: sum "Granules.Scanned" and "Granules.Answered From Stored Aggregates" across all plan nodes
CREATE FUNCTION agg_granule_counts(q text, OUT scanned bigint, OUT stored bigint, OUT has_sift_node boolean)
LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON) ' || q INTO j;
	WITH RECURSIVE nodes(n) AS (
		SELECT j->0->'Plan'
		UNION ALL
		SELECT child
		FROM nodes, LATERAL jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) AS child
	)
	SELECT
		COALESCE(SUM((n->'Sift'->'Granules'->>'Scanned')::bigint), 0),
		COALESCE(SUM((n->'Sift'->'Granules'->>'Answered From Stored Aggregates')::bigint), 0),
		BOOL_OR(n->>'Custom Plan Provider' IN ('Sift Aggregate', 'Sift Two-Level Aggregate', 'Sift Batch Aggregate'))
	INTO scanned, stored, has_sift_node
	FROM nodes;
END;
$$;

-- Helper: assert exact query result parity between sift.enable_agg = on and off
CREATE FUNCTION assert_agg_parity(label text, q text) RETURNS text
LANGUAGE plpgsql AS $$
DECLARE
	r_on  text;
	r_off text;
BEGIN
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'SELECT COALESCE(string_agg(t::text, E''\n''), ''<empty>'') FROM (' || q || ') t' INTO r_on;
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT COALESCE(string_agg(t::text, E''\n''), ''<empty>'') FROM (' || q || ') t' INTO r_off;
	IF r_on IS DISTINCT FROM r_off THEN
		RAISE EXCEPTION 'parity mismatch on %: on=[%] off=[%]', label, r_on, r_off;
	END IF;
	RETURN label || ': ok';
END;
$$;

-- 1. Heap table + sift_col index (2048 rows -> 8 granules of 256 rows)
CREATE TABLE facts (
	k      int4 NOT NULL,
	v_i2   int2,
	v_i4   int4,
	v_i8   int8,
	v_big  int8,
	v_num  numeric(14, 2),
	v_dt   date
);

INSERT INTO facts (k, v_i2, v_i4, v_i8, v_big, v_num, v_dt)
SELECT
	g,
	CASE WHEN g % 7 = 0 THEN NULL ELSE ((g % 200) - 100)::int2 END,
	CASE WHEN g % 5 = 0 THEN NULL ELSE (g * 3 - 2500)::int4 END,
	CASE WHEN g % 11 = 0 THEN NULL ELSE (g::int8 * 100000 - 50000000) END,
	CASE WHEN g % 13 = 0 THEN NULL ELSE 4000000000000000000::int8 END,
	CASE WHEN g % 9 = 0 THEN NULL ELSE ((g * 17 - 15000)::numeric / 100)::numeric(14, 2) END,
	CASE WHEN g % 17 = 0 THEN NULL ELSE DATE '2024-01-01' + (g % 365) END
FROM generate_series(1, 2048) AS g;

CREATE INDEX facts_col_idx ON facts USING sift_col (k, v_i2, v_i4, v_i8, v_big, v_num, v_dt)
	WITH (key_columns = 'k');
VACUUM ANALYZE facts;

-- Structural and CRC verification of SEC_AGG_TOTALS via sift.check
SELECT count(*) = 0 AS col_check_ok FROM sift.check('facts_col_idx', false, 100);

-- 1a. Whole-part SUM/AVG/COUNT/MIN/MAX across int2, int4, int8, 128-bit overflow int8, scaled numeric, date (with NULLs)
SELECT assert_agg_parity(
	'col_whole_part',
	'SELECT count(*), count(v_i2), sum(v_i2), avg(v_i2), min(v_i2), max(v_i2), '
	'count(v_i4), sum(v_i4), avg(v_i4), min(v_i4), max(v_i4), '
	'count(v_i8), sum(v_i8), avg(v_i8), min(v_i8), max(v_i8), '
	'sum(v_big), avg(v_big), '
	'count(v_num), sum(v_num), avg(v_num), min(v_num), max(v_num), '
	'count(v_dt), min(v_dt), max(v_dt) FROM facts'
);

SELECT scanned = 0 AS zero_decoded, stored > 0 AS used_stored, has_sift_node
FROM agg_granule_counts(
	'SELECT count(*), count(v_i2), sum(v_i2), avg(v_i2), min(v_i2), max(v_i2), '
	'count(v_i4), sum(v_i4), avg(v_i4), min(v_i4), max(v_i4), '
	'count(v_i8), sum(v_i8), avg(v_i8), min(v_i8), max(v_i8), '
	'sum(v_big), avg(v_big), '
	'count(v_num), sum(v_num), avg(v_num), min(v_num), max(v_num), '
	'count(v_dt), min(v_dt), max(v_dt) FROM facts'
);

-- 1b. Clean whole-granule range predicate (granules 2..5: k in [257, 1280], exact granule boundaries)
SELECT assert_agg_parity(
	'col_clean_range',
	'SELECT count(*), count(v_i4), sum(v_i4), avg(v_i4), min(v_i4), max(v_i4), '
	'sum(v_big), count(v_num), sum(v_num), avg(v_num), min(v_num), max(v_num) '
	'FROM facts WHERE k >= 257 AND k <= 1280'
);

SELECT scanned = 0 AS zero_decoded, stored = 4 AS four_stored_grans, has_sift_node
FROM agg_granule_counts(
	'SELECT count(*), count(v_i4), sum(v_i4), avg(v_i4), min(v_i4), max(v_i4), '
	'sum(v_big), count(v_num), sum(v_num), avg(v_num), min(v_num), max(v_num) '
	'FROM facts WHERE k >= 257 AND k <= 1280'
);

-- 1c. Two-level / batch aggregate over clean whole-granule ranges (UNION ALL of two ungrouped arms)
SELECT assert_agg_parity(
	'col_two_level_clean_ranges',
	'SELECT sum(s_i4), min(mn_i4), max(mx_i4), count(*) FROM ('
	'  SELECT sum(v_i4) AS s_i4, min(v_i4) AS mn_i4, max(v_i4) AS mx_i4 '
	'  FROM facts WHERE k >= 1 AND k <= 512 '
	'  UNION ALL '
	'  SELECT sum(v_i4) AS s_i4, min(v_i4) AS mn_i4, max(v_i4) AS mx_i4 '
	'  FROM facts WHERE k >= 1025 AND k <= 1536'
	') sub'
);

SELECT scanned = 0 AS zero_decoded, stored = 4 AS four_stored_grans, has_sift_node
FROM agg_granule_counts(
	'SELECT sum(s_i4), min(mn_i4), max(mx_i4), count(*) FROM ('
	'  SELECT sum(v_i4) AS s_i4, min(v_i4) AS mn_i4, max(v_i4) AS mx_i4 '
	'  FROM facts WHERE k >= 1 AND k <= 512 '
	'  UNION ALL '
	'  SELECT sum(v_i4) AS s_i4, min(v_i4) AS mn_i4, max(v_i4) AS mx_i4 '
	'  FROM facts WHERE k >= 1025 AND k <= 1536'
	') sub'
);

-- 1d. Partial-granule / residual predicate fallback: boundary granules decode, interior granules use SEC_AGG_TOTALS
SELECT assert_agg_parity(
	'col_partial_range',
	'SELECT count(*), sum(v_i4), avg(v_i4), sum(v_num), min(v_num), max(v_num) '
	'FROM facts WHERE k >= 100 AND k <= 1100'
);

SELECT scanned = 2 AS two_boundary_decoded, stored = 3 AS three_interior_stored, has_sift_node
FROM agg_granule_counts(
	'SELECT count(*), sum(v_i4), avg(v_i4), sum(v_num), min(v_num), max(v_num) '
	'FROM facts WHERE k >= 100 AND k <= 1100'
);

SELECT assert_agg_parity(
	'col_residual_pred',
	'SELECT count(*), sum(v_i4), avg(v_num), min(v_i8), max(v_i8) '
	'FROM facts WHERE k >= 257 AND k <= 1024 AND v_i4 > 0'
);

-- 1e. Deletion vector (DV) fallback: delete rows in granule 2 (k in 257..512), flush & verify parity
DELETE FROM facts WHERE k IN (300, 350, 400);
VACUUM facts;

SELECT assert_agg_parity(
	'col_after_dv_delete',
	'SELECT count(*), count(v_i4), sum(v_i4), avg(v_i4), min(v_i4), max(v_i4), '
	'sum(v_big), count(v_num), sum(v_num), avg(v_num), min(v_num), max(v_num) '
	'FROM facts WHERE k >= 257 AND k <= 1280'
);

SELECT scanned >= 1 AS dirty_gran_decoded, stored >= 3 AS clean_grans_stored, has_sift_node
FROM agg_granule_counts(
	'SELECT count(*), count(v_i4), sum(v_i4), avg(v_i4), min(v_i4), max(v_i4), '
	'sum(v_big), count(v_num), sum(v_num), avg(v_num), min(v_num), max(v_num) '
	'FROM facts WHERE k >= 257 AND k <= 1280'
);

-- 2. sift_table: col_delta (UPDATE), DV (DELETE), and numeric NaN exception fallback
CREATE TABLE facts_tbl (
	k      int4 NOT NULL,
	v_i4   int4,
	v_big  int8,
	v_num  numeric(14, 2)
) USING sift_table WITH (autovacuum_enabled = false);

INSERT INTO facts_tbl (k, v_i4, v_big, v_num)
SELECT
	g,
	CASE WHEN g % 6 = 0 THEN NULL ELSE (g * 5 - 3000)::int4 END,
	CASE WHEN g % 8 = 0 THEN NULL ELSE 3000000000000000000::int8 END,
	CASE WHEN g % 10 = 0 THEN NULL ELSE ((g * 13 - 8000)::numeric / 100)::numeric(14, 2) END
FROM generate_series(1, 1024) AS g;
VACUUM ANALYZE facts_tbl;

SELECT assert_agg_parity(
	'tbl_clean_whole',
	'SELECT count(*), count(v_i4), sum(v_i4), avg(v_i4), min(v_i4), max(v_i4), '
	'sum(v_big), count(v_num), sum(v_num), avg(v_num), min(v_num), max(v_num) '
	'FROM facts_tbl'
);

SELECT scanned = 0 AS zero_decoded, stored = 4 AS four_stored_grans, has_sift_node
FROM agg_granule_counts(
	'SELECT count(*), count(v_i4), sum(v_i4), avg(v_i4), min(v_i4), max(v_i4), '
	'sum(v_big), count(v_num), sum(v_num), avg(v_num), min(v_num), max(v_num) '
	'FROM facts_tbl'
);

-- Update a few rows in granule 2 (col_delta) -> granule 2 falls back to decode, other 3 granules stay stored
UPDATE facts_tbl SET v_i4 = v_i4 + 1000, v_num = v_num + 12.34 WHERE k IN (300, 301, 302);

SELECT assert_agg_parity(
	'tbl_after_col_delta',
	'SELECT count(*), count(v_i4), sum(v_i4), avg(v_i4), min(v_i4), max(v_i4), '
	'sum(v_big), count(v_num), sum(v_num), avg(v_num), min(v_num), max(v_num) '
	'FROM facts_tbl'
);

SELECT scanned >= 1 AS delta_gran_decoded, stored >= 3 AS clean_grans_stored, has_sift_node
FROM agg_granule_counts(
	'SELECT count(*), count(v_i4), sum(v_i4), avg(v_i4), min(v_i4), max(v_i4), '
	'sum(v_big), count(v_num), sum(v_num), avg(v_num), min(v_num), max(v_num) '
	'FROM facts_tbl'
);

-- Delete a row in granule 3 (DV) -> exact parity
DELETE FROM facts_tbl WHERE k = 600;

SELECT assert_agg_parity(
	'tbl_after_col_delta_and_dv',
	'SELECT count(*), count(v_i4), sum(v_i4), avg(v_i4), min(v_i4), max(v_i4), '
	'sum(v_big), count(v_num), sum(v_num), avg(v_num), min(v_num), max(v_num) '
	'FROM facts_tbl'
);

-- 3. Numeric NaN exception in a granule -> falls back cleanly, exact parity
CREATE TABLE facts_nan (
	k      int4 NOT NULL,
	v_num  numeric(14, 2)
);

INSERT INTO facts_nan (k, v_num)
SELECT g, CASE WHEN g = 100 THEN 'NaN'::numeric ELSE (g::numeric / 10)::numeric(14, 2) END
FROM generate_series(1, 512) AS g;

CREATE INDEX facts_nan_idx ON facts_nan USING sift_col (k, v_num) WITH (key_columns = 'k');
VACUUM ANALYZE facts_nan;

SELECT assert_agg_parity(
	'col_numeric_nan_exception',
	'SELECT count(*), count(v_num), sum(v_num), avg(v_num), min(v_num), max(v_num) FROM facts_nan'
);

-- Clean granule 2 (k in 257..512, no NaN) still decodes zero payload granules
SELECT assert_agg_parity(
	'col_numeric_clean_granule',
	'SELECT count(*), count(v_num), sum(v_num), avg(v_num), min(v_num), max(v_num) FROM facts_nan WHERE k >= 257 AND k <= 512'
);

SELECT scanned = 0 AS zero_decoded, stored = 1 AS one_stored_gran, has_sift_node
FROM agg_granule_counts(
	'SELECT count(*), count(v_num), sum(v_num), avg(v_num), min(v_num), max(v_num) FROM facts_nan WHERE k >= 257 AND k <= 512'
);

SELECT count(*) = 14 AS totals_phases_bound,
	bool_and(backend_visits > 0) FILTER (WHERE resource_id <> 'part_join.visits') AS totals_phases_visited
FROM sift._test_phases()
WHERE phase_id = 'col.agg.totals' AND unit = 'count' AND resource_id IN (
	'try_granule.visits', 'bind_part.visits', 'totals_begin.visits', 'spec_eligible.visits',
	'builder_grow.visits', 'gran_has_exc.visits', 'gran_sum_i64.visits', 'totals_check.visits',
	'totals_find.visits', 'totals_validate.visits', 'add_granule.visits', 'part_begin.visits',
	'part_finish.visits', 'part_join.visits'
);

DROP SCHEMA f23_agg_totals_s CASCADE;
RESET search_path;
RESET enable_seqscan;
RESET max_parallel_workers_per_gather;
RESET sift.test_limits;
RESET sift.async_maintenance;
RESET sift.test_create_format1;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
