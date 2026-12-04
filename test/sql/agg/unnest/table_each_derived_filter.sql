-- LATERAL jsonb_each over a float8 map of a sift_table, with a WHERE on a column of the table and a FILTER over an expression of the member and a column
-- ((value #>> '{}')::float8 * 10 - grp < 3): the scan of the unnest computes the expression from the pairs, it reads no column of the table for it, on Format 1
-- and Format 2.0 alike; the rows are PostgreSQL's, and a member the cast cannot read raises PostgreSQL's error.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;

CREATE FUNCTION each_outcome(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE a jsonb; b jsonb; j jsonb;
BEGIN
	EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO a;
	PERFORM set_config('sift.enable_agg', 'off', true);
	EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(r) ORDER BY to_jsonb(r)::text), ''[]''::jsonb) FROM (' || q || ') r' INTO b;
	PERFORM set_config('sift.enable_agg', 'on', true);
	RETURN CASE WHEN j::text LIKE '%Sift Aggregate%' THEN 'scan' ELSE 'plain' END || ' ' || CASE WHEN a = b THEN 'same' ELSE 'differ' END;
END $$;

CREATE FUNCTION each_error(q text) RETURNS text LANGUAGE plpgsql AS $$
BEGIN
	EXECUTE q;
	RETURN 'no error';
EXCEPTION WHEN OTHERS THEN
	RETURN SQLSTATE || ': ' || SQLERRM;
END $$;

CREATE TABLE ev2 (id int PRIMARY KEY, grp int, ts date, val float8, metrics jsonb) USING sift_table;
SET sift.test_create_format1 = on;
CREATE TABLE ev1 (LIKE ev2 INCLUDING ALL) USING sift_table;
SELECT sift.table_set_paths(t, 'metrics', 'metrics.* float8') IS NOT NULL AS paths FROM unnest(ARRAY['ev1', 'ev2']) t;
INSERT INTO ev1 SELECT i, i % 5, date '2025-01-01' + i % 300, CASE WHEN i % 3 = 0 THEN 1.5 END,
	jsonb_build_object('m1', i % 7, 'm2', CASE WHEN i % 50 = 0 THEN 'true'::jsonb ELSE to_jsonb(i) END)
FROM generate_series(1, 3000) i;
VACUUM FULL ev1;
RESET sift.test_create_format1;
INSERT INTO ev2 SELECT * FROM ev1;
VACUUM FULL ev2;
ANALYZE ev1, ev2;

SELECT t, each_outcome(format($q$
	SELECT r.key, count(*), sum((r.value #>> '{}')::float8 * 10 - e.grp) FILTER (WHERE (r.value #>> '{}')::float8 * 10 - e.grp < 3)
	FROM %I e, jsonb_each(e.metrics) r WHERE e.val IS NULL AND r.key <> 'm2' GROUP BY 1 $q$, t)) AS filter_of_expression
FROM unnest(ARRAY['ev1', 'ev2']) t;

SELECT t, each_outcome(format($q$
	WITH p(period, lo, hi) AS (VALUES ('a', date '2025-01-01', date '2025-06-30'), ('z', date '2030-01-01', date '2030-12-31')),
	x AS (SELECT e.ts, r.key, (r.value #>> '{}')::float8 * 10 - e.grp AS v FROM %I e, jsonb_each(e.metrics) r WHERE e.val IS NULL AND r.key <> 'm2')
	SELECT p.period, x.key, sum(v) FILTER (WHERE v < 3) FROM p LEFT JOIN x ON x.ts BETWEEN p.lo AND p.hi GROUP BY GROUPING SETS ((p.period, x.key), (p.period)) $q$, t)) AS grouping_sets
FROM unnest(ARRAY['ev1', 'ev2']) t;

SELECT t, each_error(format($q$
	SELECT r.key, count(*) FILTER (WHERE (r.value #>> '{}')::float8 * 10 - e.grp >= 8)
	FROM %I e, jsonb_each(e.metrics) r WHERE e.val IS NULL GROUP BY 1 $q$, t)) AS cast_error
FROM unnest(ARRAY['ev1', 'ev2']) t;

DROP TABLE ev1, ev2;
DROP FUNCTION each_outcome(text), each_error(text);
