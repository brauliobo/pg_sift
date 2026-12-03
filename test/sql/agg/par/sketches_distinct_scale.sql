-- Parallel COUNT(DISTINCT), percentile_cont / percentile_disc, and vectorized HLL
-- (sift.approx_count_distinct) scaling & parity vs heap across Format 2.0 and Format 2.1.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE facts_20 (
	entity_id int NOT NULL,
	dim_id int NOT NULL,
	tag text,
	metric_i int,
	metric_f float8
) WITH (autovacuum_enabled = false);

INSERT INTO facts_20
SELECT
	(i * 37) % 12000 AS entity_id,
	i % 16 AS dim_id,
	CASE WHEN i % 13 = 0 THEN NULL ELSE 't_' || ((i * 19) % 4000)::text END AS tag,
	CASE WHEN i % 9 = 0 THEN NULL ELSE (i * 7) % 500 END AS metric_i,
	CASE WHEN i % 11 = 0 THEN NULL ELSE ((i * 13) % 1000) * 0.125 END AS metric_f
FROM generate_series(1, 32000) AS i;

CREATE INDEX facts_20_col ON facts_20 USING sift_col (entity_id, dim_id, tag, metric_i, metric_f);
VACUUM (FREEZE, ANALYZE) facts_20;

-- Format 2.1 table with identical data
CREATE TABLE facts_21 (LIKE facts_20) USING sift_table WITH (autovacuum_enabled = false);
INSERT INTO facts_21 SELECT * FROM facts_20;
VACUUM (FREEZE, ANALYZE) facts_21;

CREATE FUNCTION cmp_exact(q text)
RETURNS TABLE (rows bigint, differ bigint)
LANGUAGE plpgsql AS $$
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	EXECUTE 'CREATE TEMP TABLE _s AS ' || q;
	SELECT count(*) INTO rows FROM _s;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'CREATE TEMP TABLE _h AS ' || q;
	PERFORM set_config('sift.enable_agg', 'on', true);
	SELECT count(*) INTO differ FROM (
		(SELECT * FROM _s EXCEPT ALL SELECT * FROM _h)
		UNION ALL
		(SELECT * FROM _h EXCEPT ALL SELECT * FROM _s)
	) d;
	DROP TABLE _s, _h;
	RETURN NEXT;
END $$;

SET work_mem = '256kB';
SET hash_mem_multiplier = 1;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
SET parallel_leader_participation = off;
SET max_parallel_workers_per_gather = 2;

-- Parallel exact COUNT(DISTINCT) with spill on int and text (Format 2.0 + 2.1)
SELECT 'f20_dist' AS label, * FROM cmp_exact(
	'SELECT dim_id, count(DISTINCT entity_id) AS de, count(DISTINCT tag) AS dt FROM facts_20 GROUP BY dim_id'
)
UNION ALL
SELECT 'f21_dist', * FROM cmp_exact(
	'SELECT dim_id, count(DISTINCT entity_id) AS de, count(DISTINCT tag) AS dt FROM facts_21 GROUP BY dim_id'
)
UNION ALL
-- Single-pass raw columnar percentile_cont (ASC & DESC) and percentile_disc (float8, int4, text)
SELECT 'f20_pct', * FROM cmp_exact(
	'SELECT dim_id,
		percentile_cont(0.5) WITHIN GROUP (ORDER BY metric_f) AS p50,
		percentile_cont(0.9) WITHIN GROUP (ORDER BY metric_f DESC) AS p90d,
		percentile_disc(0.5) WITHIN GROUP (ORDER BY metric_f) AS d50f,
		percentile_disc(0.75) WITHIN GROUP (ORDER BY metric_i) AS d75i,
		percentile_disc(0.5) WITHIN GROUP (ORDER BY tag) AS d50t
	 FROM facts_20 GROUP BY dim_id'
)
UNION ALL
SELECT 'f21_pct', * FROM cmp_exact(
	'SELECT dim_id,
		percentile_cont(0.5) WITHIN GROUP (ORDER BY metric_f) AS p50,
		percentile_cont(0.9) WITHIN GROUP (ORDER BY metric_f DESC) AS p90d,
		percentile_disc(0.5) WITHIN GROUP (ORDER BY metric_f) AS d50f,
		percentile_disc(0.75) WITHIN GROUP (ORDER BY metric_i) AS d75i,
		percentile_disc(0.5) WITHIN GROUP (ORDER BY tag) AS d50t
	 FROM facts_21 GROUP BY dim_id'
)
UNION ALL
-- Vectorized HLL sift.approx_count_distinct: exact deterministic parity between Sift and PG heap
SELECT 'f20_hll_plain', * FROM cmp_exact(
	'SELECT sift.approx_count_distinct(entity_id) AS ae, sift.approx_count_distinct(tag) AS at FROM facts_20'
)
UNION ALL
SELECT 'f20_hll_grp', * FROM cmp_exact(
	'SELECT dim_id, sift.approx_count_distinct(entity_id) AS ae, sift.approx_count_distinct(tag) AS at FROM facts_20 GROUP BY dim_id'
)
UNION ALL
SELECT 'f21_hll_grp', * FROM cmp_exact(
	'SELECT dim_id, sift.approx_count_distinct(entity_id) AS ae, sift.approx_count_distinct(tag) AS at FROM facts_21 GROUP BY dim_id'
);

-- Verify HLL relative accuracy (< 3% error vs exact COUNT(DISTINCT))
SELECT
	abs(sift.approx_count_distinct(entity_id) - count(DISTINCT entity_id))::float8 / count(DISTINCT entity_id) < 0.03 AS entity_hll_accurate,
	abs(sift.approx_count_distinct(tag) - count(DISTINCT tag))::float8 / count(DISTINCT tag) < 0.03 AS tag_hll_accurate
FROM facts_20;

-- Verify zero leftover temp files
SELECT count(*) = 0 AS no_temp_files FROM pg_ls_tmpdir();

DROP FUNCTION cmp_exact(text);
DROP TABLE facts_20, facts_21;
