-- Planner-visible sift_preagg costing and inline EXPLAIN on both sift_col and sift_table:
-- verifies default planner settings (no enable_seqscan=off, no sift.agg_force=on) choose
-- Sift Aggregate with Derived Index: <name>, clean scans read from stored aggregates, unsealed DML
-- reads L0 delta/slab rows with exact EXCEPT ALL parity vs PG SeqScan, and uncovered queries
-- fall back cleanly.
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.test_create_format1 = off;
SET client_min_messages = warning;
SET jit = off;

CREATE FUNCTION plan_proj(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE
	line text;
	has_agg bool := false;
	proj text := NULL;
BEGIN
	FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF line LIKE '%Custom Scan (Sift Aggregate)%' THEN
			has_agg := true;
		END IF;
		IF line ~ 'Derived Index: ' THEN
			proj := substring(line from 'Derived Index: ([^[:space:]]+)');
		END IF;
	END LOOP;
	IF proj IS NOT NULL AND NOT has_agg THEN
		RAISE EXCEPTION 'Derived Index % without Sift Aggregate in plan for: %', proj, q;
	END IF;
	RETURN proj;
END $$;

CREATE FUNCTION analyze_proj(q text)
RETURNS TABLE(proj text, stored bigint, delta_parts bigint)
LANGUAGE plpgsql AS $$
DECLARE
	line text;
BEGIN
	proj := NULL;
	stored := 0;
	delta_parts := 0;
	FOR line IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q LOOP
		IF line ~ 'Derived Index: ' THEN
			proj := substring(line from 'Derived Index: ([^[:space:]]+)');
		END IF;
		IF line ~ '[0-9]+ answered from stored aggregates' THEN
			stored := substring(line from '([0-9]+) answered from stored aggregates')::bigint;
		END IF;
		IF line ~ '[0-9]+ unmerged delta parts' THEN
			delta_parts := greatest(delta_parts, substring(line from '([0-9]+) unmerged delta parts')::bigint);
		END IF;
		IF line ~ 'Granules: [1-9][0-9]* scanned' THEN
			delta_parts := greatest(delta_parts, substring(line from 'Granules: ([0-9]+) scanned')::bigint);
		END IF;
	END LOOP;
	RETURN NEXT;
END $$;

CREATE FUNCTION parity_diff(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
	d bigint;
BEGIN
	EXECUTE 'CREATE TEMP TABLE _pa ON COMMIT DROP AS ' || q;
	SET LOCAL sift.enable_agg = off;
	SET LOCAL sift.enable_col_scan = off;
	SET LOCAL enable_indexscan = off;
	SET LOCAL enable_bitmapscan = off;
	SET LOCAL enable_indexonlyscan = off;
	EXECUTE 'CREATE TEMP TABLE _pb ON COMMIT DROP AS ' || q;
	SELECT (SELECT count(*) FROM (SELECT * FROM _pa EXCEPT ALL SELECT * FROM _pb) x)
	     + (SELECT count(*) FROM (SELECT * FROM _pb EXCEPT ALL SELECT * FROM _pa) y)
	INTO d;
	DROP TABLE _pa, _pb;
	RETURN d;
END $$;

-- 1. sift_col table (neutral schema)
CREATE TABLE facts (
	id bigint PRIMARY KEY,
	region_id int NOT NULL,
	category_id int NOT NULL,
	bucket text NOT NULL,
	metric_a bigint NOT NULL,
	metric_b int NOT NULL,
	extra_col int NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT i,
	1 + (i % 8),
	1 + ((i / 8) % 5),
	(ARRAY['alpha', 'beta', 'gamma', 'delta'])[1 + (i % 4)],
	(i * 17) % 1000,
	(i * 13) % 500,
	i % 97
FROM generate_series(1, 30000) i;

CREATE INDEX facts_idx ON facts
	USING sift_col (id, region_id, category_id, bucket, metric_a, metric_b, extra_col)
	WITH (key_order = 'id', preagg = 'off');

VACUUM (FREEZE, ANALYZE) facts;

CREATE INDEX by_reg_cat ON facts
	USING sift_preagg (region_id, category_id, bucket) INCLUDE (metric_a, metric_b)
	WITH (measures = 'count(*), sum(metric_a), sum(metric_b)', granularity = 'granule', base = 'facts_idx');
CREATE INDEX by_reg_mm ON facts
	USING sift_preagg (region_id, category_id) INCLUDE (metric_a)
	WITH (measures = 'count(*), sum(metric_a), min(metric_a), max(metric_a)', granularity = 'granule', base = 'facts_idx');

-- Clean state under DEFAULT planner settings on sift_col
SELECT
	plan_proj('SELECT region_id, category_id, count(*), sum(metric_a), avg(metric_b) FROM facts GROUP BY region_id, category_id') AS col_plan_gb,
	plan_proj('SELECT region_id, count(*), sum(metric_a), avg(metric_b) FROM facts WHERE category_id = 2 AND bucket = ''alpha'' GROUP BY region_id') AS col_plan_where,
	plan_proj('SELECT region_id, count(*), sum(metric_a), min(metric_a), max(metric_a) FROM facts WHERE category_id = 2 GROUP BY region_id') AS col_plan_mm,
	plan_proj('SELECT region_id, sum(extra_col) FROM facts GROUP BY region_id') IS NULL AS col_plan_fallback;

SELECT proj, stored > 0 AS stored_used, delta_parts = 0 AS zero_delta_parts
FROM analyze_proj('SELECT region_id, count(*), sum(metric_a), avg(metric_b) FROM facts WHERE category_id = 2 AND bucket = ''alpha'' GROUP BY region_id');

SELECT proj, stored > 0 AS stored_used, delta_parts = 0 AS zero_delta_parts
FROM analyze_proj('SELECT region_id, count(*), sum(metric_a), min(metric_a), max(metric_a) FROM facts WHERE category_id = 2 GROUP BY region_id');

SELECT
	parity_diff('SELECT region_id, category_id, count(*), sum(metric_a), avg(metric_b) FROM facts GROUP BY region_id, category_id') AS col_clean_gb_diff,
	parity_diff('SELECT region_id, count(*), sum(metric_a), avg(metric_b) FROM facts WHERE category_id = 2 AND bucket = ''alpha'' GROUP BY region_id') AS col_clean_where_diff,
	parity_diff('SELECT region_id, count(*), sum(metric_a), min(metric_a), max(metric_a) FROM facts WHERE category_id = 2 GROUP BY region_id') AS col_clean_mm_diff,
	parity_diff('SELECT region_id, sum(extra_col) FROM facts GROUP BY region_id') AS col_clean_fb_diff;

-- Unsealed INSERT + UPDATE + DELETE (L0 delta/slab rows) on sift_col
INSERT INTO facts
SELECT 40000 + i, 1 + (i % 8), 2, 'alpha', 50 + (i % 20), 12 + (i % 7), i % 50
FROM generate_series(1, 120) i;
UPDATE facts SET metric_a = metric_a + 10 WHERE id BETWEEN 1 AND 50;
DELETE FROM facts WHERE id BETWEEN 51 AND 100;

SELECT
	plan_proj('SELECT region_id, count(*), sum(metric_a), avg(metric_b) FROM facts WHERE category_id = 2 AND bucket = ''alpha'' GROUP BY region_id') AS col_dirty_plan;

SELECT proj, stored > 0 AS stored_used, delta_parts > 0 AS has_delta
FROM analyze_proj('SELECT region_id, count(*), sum(metric_a), avg(metric_b) FROM facts WHERE category_id = 2 AND bucket = ''alpha'' GROUP BY region_id');

SELECT
	parity_diff('SELECT region_id, category_id, count(*), sum(metric_a), avg(metric_b) FROM facts GROUP BY region_id, category_id') AS col_dirty_gb_diff,
	parity_diff('SELECT region_id, count(*), sum(metric_a), avg(metric_b) FROM facts WHERE category_id = 2 AND bucket = ''alpha'' GROUP BY region_id') AS col_dirty_where_diff,
	parity_diff('SELECT region_id, count(*), sum(metric_a), min(metric_a), max(metric_a) FROM facts WHERE category_id = 2 GROUP BY region_id') AS col_dirty_mm_diff,
	parity_diff('SELECT region_id, sum(extra_col) FROM facts GROUP BY region_id') AS col_dirty_fb_diff;

-- 2. sift_table (neutral schema)
CREATE TABLE facts_tbl (
	id bigint,
	region_id int NOT NULL,
	category_id int NOT NULL,
	metric_a bigint NOT NULL,
	metric_b int NOT NULL,
	extra_col int NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('facts_tbl', 'key_order', 'id');
SELECT sift.table_set_option('facts_tbl', 'preagg', 'off');

INSERT INTO facts_tbl
SELECT i,
	1 + (i % 8),
	1 + ((i / 8) % 5),
	(i * 17) % 1000,
	(i * 13) % 500,
	i % 97
FROM generate_series(1, 30000) i;

VACUUM (FREEZE, ANALYZE) facts_tbl;

CREATE INDEX tbl_reg_cat ON facts_tbl
	USING sift_preagg (region_id, category_id) INCLUDE (metric_a, metric_b)
	WITH (measures = 'count(*), sum(metric_a), sum(metric_b)', granularity = 'granule');
CREATE INDEX tbl_reg_mm ON facts_tbl
	USING sift_preagg (region_id, category_id) INCLUDE (metric_a)
	WITH (measures = 'count(*), sum(metric_a), min(metric_a), max(metric_a)', granularity = 'granule');

-- Clean state under DEFAULT planner settings on sift_table
SELECT
	plan_proj('SELECT region_id, category_id, count(*), sum(metric_a), avg(metric_b) FROM facts_tbl GROUP BY region_id, category_id') AS tbl_plan_gb,
	plan_proj('SELECT region_id, count(*), sum(metric_a), avg(metric_b) FROM facts_tbl WHERE category_id = 2 GROUP BY region_id') AS tbl_plan_where,
	plan_proj('SELECT region_id, count(*), sum(metric_a), min(metric_a), max(metric_a) FROM facts_tbl WHERE category_id = 2 GROUP BY region_id') AS tbl_plan_mm,
	plan_proj('SELECT region_id, sum(extra_col) FROM facts_tbl GROUP BY region_id') IS NULL AS tbl_plan_fallback;

SELECT proj, stored > 0 AS stored_used, delta_parts = 0 AS zero_delta_parts
FROM analyze_proj('SELECT region_id, count(*), sum(metric_a), avg(metric_b) FROM facts_tbl WHERE category_id = 2 GROUP BY region_id');

SELECT proj, stored > 0 AS stored_used, delta_parts = 0 AS zero_delta_parts
FROM analyze_proj('SELECT region_id, count(*), sum(metric_a), min(metric_a), max(metric_a) FROM facts_tbl WHERE category_id = 2 GROUP BY region_id');

SELECT
	parity_diff('SELECT region_id, category_id, count(*), sum(metric_a), avg(metric_b) FROM facts_tbl GROUP BY region_id, category_id') AS tbl_clean_gb_diff,
	parity_diff('SELECT region_id, count(*), sum(metric_a), avg(metric_b) FROM facts_tbl WHERE category_id = 2 GROUP BY region_id') AS tbl_clean_where_diff,
	parity_diff('SELECT region_id, count(*), sum(metric_a), min(metric_a), max(metric_a) FROM facts_tbl WHERE category_id = 2 GROUP BY region_id') AS tbl_clean_mm_diff,
	parity_diff('SELECT region_id, sum(extra_col) FROM facts_tbl GROUP BY region_id') AS tbl_clean_fb_diff;

-- Unsealed INSERT + DELETE + UPDATE on sift_table
INSERT INTO facts_tbl
SELECT 40000 + i, 1 + (i % 8), 2, 50 + (i % 20), 12 + (i % 7), i % 50
FROM generate_series(1, 120) i;
DELETE FROM facts_tbl WHERE id BETWEEN 51 AND 100;
UPDATE facts_tbl SET extra_col = extra_col + 1 WHERE id BETWEEN 1 AND 50;

SELECT
	plan_proj('SELECT region_id, count(*), sum(metric_a), avg(metric_b) FROM facts_tbl WHERE category_id = 2 GROUP BY region_id') AS tbl_dirty_plan;

SELECT proj, stored > 0 AS stored_used, delta_parts > 0 AS has_delta
FROM analyze_proj('SELECT region_id, count(*), sum(metric_a), avg(metric_b) FROM facts_tbl WHERE category_id = 2 GROUP BY region_id');

SELECT
	parity_diff('SELECT region_id, category_id, count(*), sum(metric_a), avg(metric_b) FROM facts_tbl GROUP BY region_id, category_id') AS tbl_dirty_gb_diff,
	parity_diff('SELECT region_id, count(*), sum(metric_a), avg(metric_b) FROM facts_tbl WHERE category_id = 2 GROUP BY region_id') AS tbl_dirty_where_diff,
	parity_diff('SELECT region_id, count(*), sum(metric_a), min(metric_a), max(metric_a) FROM facts_tbl WHERE category_id = 2 GROUP BY region_id') AS tbl_dirty_mm_diff,
	parity_diff('SELECT region_id, sum(extra_col) FROM facts_tbl GROUP BY region_id') AS tbl_dirty_fb_diff;

-- UPDATE of a projected column creates a col_delta: gracefully bypasses stale projection with exact parity
UPDATE facts_tbl SET metric_a = metric_a + 10 WHERE id BETWEEN 1 AND 50;
SELECT
	parity_diff('SELECT region_id, count(*), sum(metric_a), avg(metric_b) FROM facts_tbl WHERE category_id = 2 GROUP BY region_id') AS tbl_cd_where_diff,
	parity_diff('SELECT region_id, count(*), sum(metric_a), min(metric_a), max(metric_a) FROM facts_tbl WHERE category_id = 2 GROUP BY region_id') AS tbl_cd_mm_diff;

DROP TABLE facts, facts_tbl;

-- 3. key_order = 'dim_id, id': sift_preagg must beat Sift Streaming Aggregate
-- on both sift_col and sift_table for unordered GROUP BY, ordered GROUP BY, and
-- after DROP INDEX -> DML -> CREATE INDEX.
SET enable_seqscan = on;
SET sift.agg_force = off;
SET max_parallel_workers_per_gather = 0;

CREATE FUNCTION analyze_proj_json(q text)
RETURNS TABLE(provider text, proj text, stored bigint, delta_parts bigint)
LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
BEGIN
	EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, FORMAT JSON) ' || q INTO j;
	provider := coalesce(jsonb_path_query_first(j, '$.**."Custom Plan Provider"') #>> '{}', 'none');
	proj := coalesce(jsonb_path_query_first(j, '$.**."Derived Index"') #>> '{}', 'none');
	stored := coalesce((jsonb_path_query_first(j, '$.**."Answered From Stored Aggregates"') #>> '{}')::bigint, 0);
	delta_parts := coalesce((jsonb_path_query_first(j, '$.**."Unmerged Delta Parts"') #>> '{}')::bigint, 0);
	RETURN NEXT;
END $$;

CREATE TABLE facts (
	id bigint PRIMARY KEY,
	dim_id int NOT NULL,
	metric int NOT NULL
) WITH (autovacuum_enabled = false);

INSERT INTO facts
SELECT i, i % 4000, (i * 17) % 500
FROM generate_series(1, 12000) i;

CREATE INDEX facts_idx ON facts
	USING sift_col (id, dim_id, metric)
	WITH (key_order = 'dim_id, id', preagg = 'off');
VACUUM (FREEZE, ANALYZE) facts;

CREATE INDEX col_by_dim ON facts
	USING sift_preagg (dim_id) INCLUDE (metric)
	WITH (measures = 'count(*), sum(metric)', granularity = 'granule', base = 'facts_idx');

CREATE TABLE facts_tbl (
	id bigint PRIMARY KEY,
	dim_id int NOT NULL,
	metric int NOT NULL
) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_option('facts_tbl', 'key_order', 'dim_id, id');
SELECT sift.table_set_option('facts_tbl', 'preagg', 'off');

INSERT INTO facts_tbl SELECT id, dim_id, metric FROM facts;
SELECT sift.promote('facts_tbl');
VACUUM (FREEZE, ANALYZE) facts_tbl;
CREATE INDEX tbl_by_dim ON facts_tbl
	USING sift_preagg (dim_id) INCLUDE (metric)
	WITH (measures = 'count(*), sum(metric)', granularity = 'granule');

-- Clean parts: both GROUP BY dim_id and GROUP BY dim_id ORDER BY dim_id pick Sift Aggregate (Derived Index)
SELECT 'col_gb' AS tag, provider, proj, stored > 0 AS stored_used, delta_parts = 0 AS zero_delta
FROM analyze_proj_json('SELECT dim_id, count(*), sum(metric) FROM facts GROUP BY dim_id')
UNION ALL
SELECT 'col_ord', provider, proj, stored > 0, delta_parts = 0
FROM analyze_proj_json('SELECT dim_id, count(*), sum(metric) FROM facts GROUP BY dim_id ORDER BY dim_id')
UNION ALL
SELECT 'tbl_gb', provider, proj, stored > 0, delta_parts = 0
FROM analyze_proj_json('SELECT dim_id, count(*), sum(metric) FROM facts_tbl GROUP BY dim_id')
UNION ALL
SELECT 'tbl_ord', provider, proj, stored > 0, delta_parts = 0
FROM analyze_proj_json('SELECT dim_id, count(*), sum(metric) FROM facts_tbl GROUP BY dim_id ORDER BY dim_id');

SELECT parity_diff('SELECT dim_id, count(*), sum(metric) FROM facts GROUP BY dim_id') AS col_gb_diff;
SELECT parity_diff('SELECT dim_id, count(*), sum(metric) FROM facts GROUP BY dim_id ORDER BY dim_id') AS col_ord_diff;
SELECT parity_diff('SELECT dim_id, count(*), sum(metric) FROM facts_tbl GROUP BY dim_id') AS tbl_gb_diff;
SELECT parity_diff('SELECT dim_id, count(*), sum(metric) FROM facts_tbl GROUP BY dim_id ORDER BY dim_id') AS tbl_ord_diff;

-- Drop derived index -> DML -> recreate derived index on both tables
DROP INDEX col_by_dim;
DROP INDEX tbl_by_dim;

INSERT INTO facts SELECT 20000 + i, i % 4000, (i * 13) % 500 FROM generate_series(1, 200) i;
UPDATE facts SET metric = metric + 7 WHERE id BETWEEN 1 AND 80;
DELETE FROM facts WHERE id BETWEEN 81 AND 160;

INSERT INTO facts_tbl SELECT 20000 + i, i % 4000, (i * 13) % 500 FROM generate_series(1, 200) i;
UPDATE facts_tbl SET metric = metric + 7 WHERE id BETWEEN 1 AND 80;
DELETE FROM facts_tbl WHERE id BETWEEN 81 AND 160;

VACUUM facts;
VACUUM facts_tbl;
CREATE INDEX col_by_dim ON facts
	USING sift_preagg (dim_id) INCLUDE (metric)
	WITH (measures = 'count(*), sum(metric)', granularity = 'granule', base = 'facts_idx');
CREATE INDEX tbl_by_dim ON facts_tbl
	USING sift_preagg (dim_id) INCLUDE (metric)
	WITH (measures = 'count(*), sum(metric)', granularity = 'granule');

SELECT 'col_gb_re' AS tag, provider, proj, stored > 0 AS stored_used
FROM analyze_proj_json('SELECT dim_id, count(*), sum(metric) FROM facts GROUP BY dim_id')
UNION ALL
SELECT 'col_ord_re', provider, proj, stored > 0
FROM analyze_proj_json('SELECT dim_id, count(*), sum(metric) FROM facts GROUP BY dim_id ORDER BY dim_id')
UNION ALL
SELECT 'tbl_gb_re', provider, proj, stored > 0
FROM analyze_proj_json('SELECT dim_id, count(*), sum(metric) FROM facts_tbl GROUP BY dim_id')
UNION ALL
SELECT 'tbl_ord_re', provider, proj, stored > 0
FROM analyze_proj_json('SELECT dim_id, count(*), sum(metric) FROM facts_tbl GROUP BY dim_id ORDER BY dim_id');

SELECT parity_diff('SELECT dim_id, count(*), sum(metric) FROM facts GROUP BY dim_id') AS col_gb_re_diff;
SELECT parity_diff('SELECT dim_id, count(*), sum(metric) FROM facts GROUP BY dim_id ORDER BY dim_id') AS col_ord_re_diff;
SELECT parity_diff('SELECT dim_id, count(*), sum(metric) FROM facts_tbl GROUP BY dim_id') AS tbl_gb_re_diff;
SELECT parity_diff('SELECT dim_id, count(*), sum(metric) FROM facts_tbl GROUP BY dim_id ORDER BY dim_id') AS tbl_ord_re_diff;

DROP TABLE facts, facts_tbl;
DROP FUNCTION plan_proj(text), analyze_proj(text), analyze_proj_json(text), parity_diff(text);
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
