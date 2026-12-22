-- Parallel Sift Aggregate for ROLLUP, CUBE, and GROUPING SETS containing ()
-- alongside COUNT(DISTINCT ...) / SUM(DISTINCT ...), including NULL keys,
-- NULL/all-NULL distinct arguments, fused FILTER arms, duplicate () sets,
-- empty input tables, and GROUPING() bitmasks.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET sift.test_agg_par_min_rows = 0;
SET sift.agg_force = on;
SET max_parallel_workers = 8;
SET max_parallel_workers_per_gather = 4;

CREATE TABLE rd_facts (
	a int,
	b int,
	c int,
	d int,
	t text,
	all_null int,
	v bigint
) WITH (autovacuum_enabled = false);

INSERT INTO rd_facts
SELECT
	CASE WHEN g % 13 = 0 THEN NULL ELSE g % 5 END,
	CASE WHEN g % 17 = 0 THEN NULL ELSE g % 7 END,
	CASE WHEN g % 11 = 0 THEN NULL ELSE g % 401 END,
	CASE WHEN g % 19 = 0 THEN NULL ELSE g % 211 END,
	CASE WHEN g % 23 = 0 THEN NULL ELSE 'val_' || (g % 97) END,
	NULL::int,
	g % 100
FROM generate_series(1, 60000) g; -- multi-granule table so parallel ROLLUP/CUBE/GROUPING SETS launches workers

CREATE INDEX rd_facts_col ON rd_facts USING sift_col (a, b, c, d, t, all_null, v);
VACUUM (FREEZE, ANALYZE) rd_facts;

CREATE TABLE rd_empty (
	a int,
	b int,
	c int,
	v bigint
) WITH (autovacuum_enabled = false);
CREATE INDEX rd_empty_col ON rd_empty USING sift_col (a, b, c, v);
VACUUM (FREEZE, ANALYZE) rd_empty;

CREATE FUNCTION rd_rows(q text, node bool, workers int) RETURNS text LANGUAGE plpgsql
SET sift.enable_agg FROM CURRENT SET max_parallel_workers_per_gather FROM CURRENT AS $$
DECLARE r text;
BEGIN
	PERFORM set_config('sift.enable_agg', node::text, true);
	PERFORM set_config('max_parallel_workers_per_gather', workers::text, true);
	EXECUTE format('SELECT md5(coalesce(string_agg(t::text, E''\n'' ORDER BY t::text), '''')) FROM (%s) t', q) INTO r;
	RETURN r;
END $$;

CREATE FUNCTION rd_check(q text, OUT node bool, OUT par bool, OUT same_pg bool, OUT same_serial bool) LANGUAGE plpgsql AS $$
DECLARE
	j jsonb;
	workers int := current_setting('max_parallel_workers_per_gather')::int;
	planned int;
BEGIN
	EXECUTE 'EXPLAIN (COSTS OFF, FORMAT JSON) ' || q INTO j;
	node := jsonb_path_exists(j, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate")');
	planned := coalesce((jsonb_path_query_first(j, '$.** ? (@."Node Type" == "Gather")."Workers Planned"'))::int, 0);
	par := planned >= 2 AND jsonb_path_exists(j, '$.** ? (@."Custom Plan Provider" == "Sift Aggregate" && @."Parallel Aware" == true)');
	same_pg := rd_rows(q, true, workers) = rd_rows(q, false, 0);
	same_serial := rd_rows(q, true, workers) = rd_rows(q, true, 0);
END $$;

CREATE TABLE rd_queries (n int, label text, q text);
INSERT INTO rd_queries VALUES
	(1, 'ROLLUP with count(DISTINCT) + GROUPING',
		$q$SELECT a, b, grouping(a, b) AS gb, count(DISTINCT c), sum(v) FROM rd_facts GROUP BY ROLLUP (a, b)$q$),
	(2, 'CUBE with multi-distinct + text + sum(DISTINCT)',
		$q$SELECT a, b, grouping(a, b) AS gb, count(DISTINCT c), count(DISTINCT d), count(DISTINCT t), sum(DISTINCT c) FROM rd_facts GROUP BY CUBE (a, b)$q$),
	(3, 'GROUPING SETS with fused FILTER distinct arms',
		$q$SELECT a, b, grouping(a, b) AS gb,
			count(DISTINCT c) FILTER (WHERE v < 40),
			count(DISTINCT c) FILTER (WHERE v >= 40),
			count(DISTINCT c) FILTER (WHERE v % 2 = 0)
		FROM rd_facts GROUP BY GROUPING SETS ((), (a), (a, b))$q$),
	(4, 'duplicate empty grouping sets',
		$q$SELECT count(DISTINCT c), sum(v) FROM rd_facts GROUP BY GROUPING SETS ((), ())$q$),
	(5, 'all-NULL distinct argument',
		$q$SELECT a, b, grouping(a, b) AS gb, count(DISTINCT all_null), count(*) FROM rd_facts GROUP BY ROLLUP (a, b)$q$),
	(6, 'empty after WHERE',
		$q$SELECT a, b, grouping(a, b) AS gb, count(DISTINCT c), sum(v) FROM rd_facts WHERE a = 999999 GROUP BY ROLLUP (a, b)$q$),
	(7, 'multi-column distinct with ROLLUP',
		$q$SELECT a, b, grouping(a, b) AS gb, count(DISTINCT (c, t)) FROM rd_facts GROUP BY ROLLUP (a, b)$q$);

SELECT n, label, c.* FROM rd_queries, LATERAL rd_check(q) c ORDER BY n;

-- Empty input table (0 rows): verify exact 1-row grand-total output for ROLLUP
SELECT a, b, grouping(a, b) AS gb, count(DISTINCT c) AS dc, sum(v) AS sv
FROM rd_empty
GROUP BY ROLLUP (a, b);

-- Parity on empty input table against PostgreSQL and serial Sift
SELECT
	rd_rows('SELECT a, b, grouping(a, b), count(DISTINCT c), sum(v) FROM rd_empty GROUP BY ROLLUP (a, b)', true, 4) =
	rd_rows('SELECT a, b, grouping(a, b), count(DISTINCT c), sum(v) FROM rd_empty GROUP BY ROLLUP (a, b)', false, 0) AS empty_same_pg,
	rd_rows('SELECT a, b, grouping(a, b), count(DISTINCT c), sum(v) FROM rd_empty GROUP BY ROLLUP (a, b)', true, 4) =
	rd_rows('SELECT a, b, grouping(a, b), count(DISTINCT c), sum(v) FROM rd_empty GROUP BY ROLLUP (a, b)', true, 0) AS empty_same_serial;

DROP FUNCTION rd_check(text), rd_rows(text, bool, int);
DROP TABLE rd_queries, rd_facts, rd_empty;
