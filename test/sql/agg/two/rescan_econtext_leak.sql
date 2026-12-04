-- Sift Two-Level Aggregate on the inner side of a nested loop runs again for each of 500 outer rows: every run uses the expression contexts the node made once
-- (agg/two/exec.c), so the contexts of the backend are as many after the last run as after the first.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE tw (id int PRIMARY KEY, g int, doc jsonb);
INSERT INTO tw SELECT i, i % 5, jsonb_build_object('parts', jsonb_build_array(jsonb_build_object('k', 'k' || i % 3, 'n', i % 11), jsonb_build_object('k', 'k' || i % 4, 'n', i % 7)))
FROM generate_series(1, 2000) i;
CREATE INDEX tw_col ON tw USING sift_col (id, g, doc) WITH (paths = 'doc.parts[]{k text, n float8}');
VACUUM (FREEZE, ANALYZE) tw;
-- the contexts of the expressions of the running statement, read for each outer row
CREATE FUNCTION ecx(x int) RETURNS bigint LANGUAGE sql VOLATILE AS $$ SELECT count(*) FROM pg_backend_memory_contexts WHERE name = 'ExprContext' $$;
-- one row to the planner, 500 to the executor: the aggregate is the inner side
CREATE FUNCTION outer_rows(n int) RETURNS SETOF int LANGUAGE sql ROWS 1 COST 100000 AS $$ SELECT generate_series(1, n) $$;
CREATE VIEW two AS WITH b AS NOT MATERIALIZED (SELECT t.id rid, p.k, p.n FROM tw t, jsonb_to_recordset(t.doc -> 'parts') p(k text, n float8))
	SELECT k, avg(a) a, count(DISTINCT rid) ids FROM (SELECT rid, k, avg(n) a FROM b GROUP BY rid, k UNION ALL SELECT rid, NULL::text, avg(n) FROM b GROUP BY rid) x GROUP BY k;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;
SET enable_memoize = off;
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SET enable_material = off;
EXPLAIN (COSTS OFF) SELECT o.x, s.k, ecx(o.x) FROM outer_rows(500) o(x) CROSS JOIN two s;
SELECT count(*) FILTER (WHERE x = 500) = 5 AS last_run_rows, max(e) FILTER (WHERE x = 500) = max(e) FILTER (WHERE x = 2) AS contexts_flat
FROM (SELECT o.x, s.k, ecx(o.x) e FROM outer_rows(500) o(x) CROSS JOIN two s) q;
RESET enable_material;
RESET enable_mergejoin;
RESET enable_hashjoin;
RESET enable_memoize;
RESET random_page_cost;
RESET seq_page_cost;
DROP VIEW two;
DROP FUNCTION outer_rows(int), ecx(int);
DROP TABLE tw;
