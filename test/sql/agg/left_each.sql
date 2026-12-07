-- `LEFT JOIN LATERAL jsonb_each(doc) r ON r.key = 'k'` is the member k of each row: a row without it stays, with NULL columns. Its value is read at the
-- row level (or by a correlated child through casts), with PostgreSQL's results and errors; the scan rechecks JSON null members with PostgreSQL's cast when it raises.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE facts (id int, dim_a_id int, metrics jsonb);
INSERT INTO facts
SELECT i, i % 40,
       CASE i % 7 WHEN 0 THEN '{}'::jsonb WHEN 1 THEN '{"other": 3}'::jsonb WHEN 2 THEN NULL WHEN 3 THEN '{"m_total": 6.5, "other": 9}'::jsonb
                  ELSE jsonb_build_object('m_total', i % 10, 'other', i % 3) END
FROM generate_series(1, 20000) i;
CREATE INDEX facts_col ON facts USING sift_col (id, dim_a_id, metrics) WITH (paths = 'metrics.* float8');
VACUUM (FREEZE, ANALYZE) facts;
-- The result, or the SQLSTATE and message, with the scan off and on. on: the table scans are off, so a Custom Scan (SiftAgg) runs when the query is one it can run.
\ir test/common/sql/agg/base.sql
CREATE FUNCTION check_query(name text, q text) RETURNS TABLE (label text, scan bool, same bool, outcome text) LANGUAGE plpgsql AS $$
BEGIN
  RETURN QUERY SELECT name, runs_in_scan(q), outcome(q, false) = outcome(q, true), left(outcome(q, true), 100);
END $$;
-- the rows without the member are counted, with NULL columns
SELECT * FROM check_query('count', $q$
 SELECT f.dim_a_id % 3 AS k, count(*) AS rows, count(CAST(r.value AS float)) AS dim_b, sum(CAST(r.value AS float)) AS total
 FROM facts f LEFT JOIN LATERAL jsonb_each(f.metrics) r ON r.key = 'm_total' GROUP BY 1
$q$);
SELECT * FROM check_query('filter', $q$
 SELECT count(*) AS n, avg(CAST(r.value AS float)) AS mean
 FROM facts f LEFT JOIN LATERAL (SELECT key, value FROM jsonb_each(f.metrics)) r ON r.key = 'm_total' WHERE f.dim_a_id < 30
$q$);
-- a correlated child reads the member through casts: a row without it gives the child NULL
SELECT * FROM check_query('child', $q$
 SELECT c.category, count(*) AS n, count(DISTINCT f.id) AS ids
 FROM facts f LEFT JOIN LATERAL (SELECT key, value FROM jsonb_each(f.metrics)) ra ON ra.key = 'm_total'
 JOIN LATERAL (SELECT 'all' AS category UNION (SELECT CASE WHEN CAST(ra.value AS integer) > 6 THEN 'high' ELSE 'low' END)) c ON true
 GROUP BY 1
$q$);
-- a child that reads the member another way: the normal plan; a read of the key: the scan
SELECT * FROM check_query('child text', $q$
 SELECT c.v, count(*) FROM facts f LEFT JOIN LATERAL jsonb_each(f.metrics) r ON r.key = 'm_total'
 JOIN LATERAL (SELECT r.value::text AS v UNION ALL SELECT 'x') c ON true GROUP BY 1
$q$);
SELECT * FROM check_query('key', $q$
 SELECT r.key, count(*) FROM facts f LEFT JOIN LATERAL jsonb_each(f.metrics) r ON r.key = 'm_total' GROUP BY 1
$q$);
SELECT * FROM check_query('child union all, bare read', $q$
 SELECT c.v, count(*) FROM facts f LEFT JOIN LATERAL jsonb_each(f.metrics) ra ON ra.key = 'm_total'
 JOIN LATERAL (SELECT 'a' AS v UNION ALL SELECT (ra.value IS NULL)::text) c ON true GROUP BY 1
$q$);
-- Error timing: the cast of the member raises for the rows that reach it, with PostgreSQL's SQLSTATE and message.
INSERT INTO facts VALUES (20001, 1, '{"m_total": 3000000000}'), (20002, 2, '{"m_total": 1e30}');
VACUUM (FREEZE, ANALYZE) facts;
SELECT * FROM check_query('excluded row', $q$SELECT c.category, count(*) AS n FROM facts f LEFT JOIN LATERAL jsonb_each(f.metrics) r ON r.key = 'm_total'
   JOIN LATERAL (SELECT 'all' AS category UNION ALL SELECT CASE WHEN r.value::int > 6 THEN 'high' ELSE 'low' END) c ON true
   WHERE f.id < 20000 GROUP BY 1$q$);
SELECT * FROM check_query('int out of range', $q$SELECT c.category, count(*) AS n FROM facts f LEFT JOIN LATERAL jsonb_each(f.metrics) r ON r.key = 'm_total'
   JOIN LATERAL (SELECT 'all' AS category UNION ALL SELECT CASE WHEN r.value::int > 6 THEN 'high' ELSE 'low' END) c ON true
   WHERE f.id = 20001 GROUP BY 1$q$);
-- A JSON null member gives the same result or error as the native plan.
INSERT INTO facts VALUES (20004, 4, '{"m_total": null}');
VACUUM (FREEZE, ANALYZE) facts;
SELECT * FROM check_query('json null', $q$SELECT count(*) AS n, sum(CAST(r.value AS float)) AS total FROM facts f LEFT JOIN LATERAL jsonb_each(f.metrics) r ON r.key = 'm_total' WHERE f.id = 20004$q$);
SELECT runs_in_scan($q$SELECT count(*) AS n, sum(CAST(r.value AS float)) AS total FROM facts f LEFT JOIN LATERAL jsonb_each(f.metrics) r ON r.key = 'm_total'$q$) AS json_null_scanned;
-- a document that is not an object raises PostgreSQL's error for the rows that reach the join, and so does a member that is no number: the scan raises them as the normal plan does
INSERT INTO facts VALUES (20003, 3, '[1, 2]'), (20005, 5, '{"m_total": "abc"}');
VACUUM (FREEZE, ANALYZE) facts;
SELECT * FROM check_query('array document', $q$SELECT count(*), sum(CAST(r.value AS float)) FROM facts f LEFT JOIN LATERAL jsonb_each(f.metrics) r ON r.key = 'm_total' WHERE f.id = 20003$q$);
SELECT * FROM check_query('string member', $q$SELECT count(*), sum(CAST(r.value AS float)) FROM facts f LEFT JOIN LATERAL jsonb_each(f.metrics) r ON r.key = 'm_total' WHERE f.id = 20005$q$);
-- Short-circuited value casts in join residuals and lateral_union CASE arms never raise eagerly on rows PG short-circuits past.
CREATE TABLE le_d (id int PRIMARY KEY, flag bool);
INSERT INTO le_d SELECT id, id < 20000 FROM facts;
VACUUM (FREEZE, ANALYZE) le_d;
SELECT * FROM check_query('filter or short-circuit', $q$
 SELECT count(*), sum(r.value::float8) FILTER (WHERE d.flag)
 FROM facts f JOIN le_d d ON d.id = f.id
 LEFT JOIN LATERAL jsonb_each(f.metrics) r ON r.key = 'm_total'
 WHERE f.id <= 20005 AND f.id <> 20003 AND (NOT d.flag OR r.value::float8 > 3)
$q$);
SELECT * FROM check_query('and short-circuit no filter', $q$
 SELECT count(*), sum(r.value::float8)
 FROM facts f JOIN le_d d ON d.id = f.id
 LEFT JOIN LATERAL jsonb_each(f.metrics) r ON r.key = 'm_total'
 WHERE f.id <= 20005 AND f.id <> 20003 AND (d.flag AND r.value::float8 > 3)
$q$);
CREATE TABLE facts_tbl (id int, dim_a_id int, metrics jsonb) USING sift_table;
INSERT INTO facts_tbl SELECT * FROM facts;
VACUUM (FREEZE, ANALYZE) facts_tbl;
SELECT * FROM check_query('filter or short-circuit table', $q$
 SELECT count(*), sum(r.value::float8) FILTER (WHERE d.flag)
 FROM facts_tbl f JOIN le_d d ON d.id = f.id
 LEFT JOIN LATERAL jsonb_each(f.metrics) r ON r.key = 'm_total'
 WHERE f.id <= 20005 AND f.id <> 20003 AND (NOT d.flag OR r.value::float8 > 3)
$q$);
SELECT * FROM check_query('child union all short-circuit', $q$
 SELECT c.category, count(*) AS n
 FROM facts f LEFT JOIN LATERAL jsonb_each(f.metrics) r ON r.key = 'm_total'
 JOIN LATERAL (SELECT 'all' AS category UNION ALL SELECT CASE WHEN f.id < 20000 AND r.value::int > 3 THEN 'high' ELSE 'low' END) c ON true
 WHERE f.id <= 20001 GROUP BY 1
$q$);
SELECT * FROM check_query('child union short-circuit', $q$
 SELECT c.category, count(*) AS n
 FROM facts f LEFT JOIN LATERAL jsonb_each(f.metrics) r ON r.key = 'm_total'
 JOIN LATERAL (SELECT 'all' AS category UNION SELECT CASE WHEN f.id < 20000 AND r.value::int > 3 THEN 'high' ELSE 'low' END) c ON true
 WHERE f.id <= 20001 GROUP BY 1
$q$);
-- Filtered lateral_union arms (WHERE c.ok / ON c.ok) must not dispatch arms unconditionally.
SELECT * FROM check_query('child union all where c.ok float8', $q$
 SELECT count(*), sum(c.v)
 FROM facts f
 LEFT JOIN LATERAL jsonb_each(f.metrics) e ON e.key = 'm_total'
 JOIN LATERAL (
   SELECT true AS ok, 0::float8 AS v
   UNION ALL
   SELECT f.id < 20000, e.value::float8
 ) c ON true
 WHERE f.id <> 20003 AND c.ok
$q$);
SELECT * FROM check_query('child union all on c.ok float8', $q$
 SELECT count(*), sum(c.v)
 FROM facts f
 LEFT JOIN LATERAL jsonb_each(f.metrics) e ON e.key = 'm_total'
 JOIN LATERAL (
   SELECT true AS ok, 0::float8 AS v
   UNION ALL
   SELECT f.id < 20000, e.value::float8
 ) c ON c.ok
 WHERE f.id <> 20003
$q$);
SELECT * FROM check_query('child union all where c.ok int', $q$
 SELECT count(*), sum(c.v)
 FROM facts f
 LEFT JOIN LATERAL jsonb_each(f.metrics) e ON e.key = 'm_total'
 JOIN LATERAL (
   SELECT true AS ok, 0::int AS v
   UNION ALL
   SELECT f.id < 20000, e.value::int
 ) c ON true
 WHERE f.id <> 20003 AND c.ok
$q$);
SELECT * FROM check_query('child union all on c.ok int', $q$
 SELECT count(*), sum(c.v)
 FROM facts f
 LEFT JOIN LATERAL jsonb_each(f.metrics) e ON e.key = 'm_total'
 JOIN LATERAL (
   SELECT true AS ok, 0::int AS v
   UNION ALL
   SELECT f.id < 20000, e.value::int
 ) c ON c.ok
 WHERE f.id <> 20003
$q$);
SELECT * FROM check_query('child union all where c.ok table', $q$
 SELECT count(*), sum(c.v)
 FROM facts_tbl f
 LEFT JOIN LATERAL jsonb_each(f.metrics) e ON e.key = 'm_total'
 JOIN LATERAL (
   SELECT true AS ok, 0::float8 AS v
   UNION ALL
   SELECT f.id < 20000, e.value::float8
 ) c ON true
 WHERE f.id <> 20003 AND c.ok
$q$);
-- Plain FILTER (WHERE d.flag) on joined dim must not raise eagerly on late columns when d.flag is false.
SELECT * FROM check_query('plain filter dim each', $q$
 SELECT count(*), sum(e.value::float8) FILTER (WHERE d.flag)
 FROM facts f JOIN le_d d ON d.id = f.id
 LEFT JOIN LATERAL jsonb_each(f.metrics) e ON e.key = 'm_total'
 WHERE f.id <> 20003
$q$);
SELECT * FROM check_query('plain filter dim each_text', $q$
 SELECT count(*), sum(e.value::float8) FILTER (WHERE d.flag)
 FROM facts f JOIN le_d d ON d.id = f.id
 LEFT JOIN LATERAL jsonb_each_text(f.metrics) e ON e.key = 'm_total'
 WHERE f.id <> 20003
$q$);
SELECT * FROM check_query('plain filter dim each table', $q$
 SELECT count(*), sum(e.value::float8) FILTER (WHERE d.flag)
 FROM facts_tbl f JOIN le_d d ON d.id = f.id
 LEFT JOIN LATERAL jsonb_each(f.metrics) e ON e.key = 'm_total'
 WHERE f.id <> 20003
$q$);
SELECT * FROM check_query('plain filter fact each', $q$
 SELECT count(*), sum(e.value::float8) FILTER (WHERE f.id < 20000)
 FROM facts f
 LEFT JOIN LATERAL jsonb_each(f.metrics) e ON e.key = 'm_total'
 WHERE f.id <> 20003
$q$);
CREATE TABLE facts_arr (id int, items jsonb);
INSERT INTO facts_arr
SELECT id, CASE WHEN id = 20005 THEN '[{"kind": "m_total", "q": "abc"}]'::jsonb
                WHEN metrics ? 'm_total' AND metrics->'m_total' <> 'null'::jsonb
                THEN jsonb_build_array(jsonb_build_object('kind', 'm_total', 'q', metrics->'m_total'))
                ELSE '[]'::jsonb END
FROM facts WHERE id <> 20003;
CREATE INDEX facts_arr_col ON facts_arr USING sift_col (id, items) WITH (paths = 'items[]{kind text, q float8}');
CREATE TABLE facts_arr_tbl (id int, items jsonb) USING sift_table;
INSERT INTO facts_arr_tbl SELECT * FROM facts_arr;
VACUUM (FREEZE, ANALYZE) facts_arr, facts_arr_tbl;
SELECT * FROM check_query('plain filter dim array_elements', $q$
 SELECT count(*), sum((e->>'q')::float8) FILTER (WHERE d.flag)
 FROM facts_arr f JOIN le_d d ON d.id = f.id
 LEFT JOIN LATERAL jsonb_array_elements(f.items) e ON e->>'kind' = 'm_total'
$q$);
SELECT * FROM check_query('plain filter dim array_elements table', $q$
 SELECT count(*), sum((e->>'q')::float8) FILTER (WHERE d.flag)
 FROM facts_arr_tbl f JOIN le_d d ON d.id = f.id
 LEFT JOIN LATERAL jsonb_array_elements(f.items) e ON e->>'kind' = 'm_total'
$q$);
SELECT * FROM check_query('plain filter fact array_elements', $q$
 SELECT count(*), sum((e->>'q')::float8) FILTER (WHERE f.id < 20000)
 FROM facts_arr f
 LEFT JOIN LATERAL jsonb_array_elements(f.items) e ON e->>'kind' = 'm_total'
$q$);
-- Rewritten CASE->FILTER and non-rewritten CASE on joined dim must not raise eagerly on late columns when d.flag is false.
SELECT * FROM check_query('case dim each', $q$
 SELECT count(*), sum(CASE WHEN d.flag THEN e.value::float8 END)
 FROM facts f JOIN le_d d ON d.id = f.id
 LEFT JOIN LATERAL jsonb_each(f.metrics) e ON e.key = 'm_total'
 WHERE f.id <> 20003
$q$);
SELECT * FROM check_query('case dim each_text', $q$
 SELECT count(*), sum(CASE WHEN d.flag THEN e.value::float8 END)
 FROM facts f JOIN le_d d ON d.id = f.id
 LEFT JOIN LATERAL jsonb_each_text(f.metrics) e ON e.key = 'm_total'
 WHERE f.id <> 20003
$q$);
SELECT * FROM check_query('case dim each table', $q$
 SELECT count(*), sum(CASE WHEN d.flag THEN e.value::float8 END)
 FROM facts_tbl f JOIN le_d d ON d.id = f.id
 LEFT JOIN LATERAL jsonb_each(f.metrics) e ON e.key = 'm_total'
 WHERE f.id <> 20003
$q$);
SELECT * FROM check_query('case dim array_elements', $q$
 SELECT count(*), sum(CASE WHEN d.flag THEN (e->>'q')::float8 END)
 FROM facts_arr f JOIN le_d d ON d.id = f.id
 LEFT JOIN LATERAL jsonb_array_elements(f.items) e ON e->>'kind' = 'm_total'
$q$);
SELECT * FROM check_query('count case else 0 dim each', $q$
 SELECT count(*), count(CASE WHEN d.flag THEN e.value::int ELSE 0 END) AS c
 FROM facts f JOIN le_d d ON d.id = f.id
 LEFT JOIN LATERAL jsonb_each(f.metrics) e ON e.key = 'm_total'
 WHERE f.id <> 20003
$q$);
SELECT * FROM check_query('having case dim each', $q$
 SELECT f.dim_a_id % 3 AS k, sum(CASE WHEN d.flag THEN e.value::float8 END) AS s
 FROM facts f JOIN le_d d ON d.id = f.id
 LEFT JOIN LATERAL jsonb_each(f.metrics) e ON e.key = 'm_total'
 WHERE f.id <> 20003
 GROUP BY 1 HAVING sum(CASE WHEN d.flag THEN e.value::float8 END) > 0
$q$);
-- GROUPING SETS with fact/elem-only FILTER (WHERE e.value::float8 >= 8.0), including foreign args, keeps the scan.
SELECT * FROM check_query('gsets elem filter each', $q$
 SELECT f.dim_a_id % 3 AS k, e.key, sum(e.value::float8) FILTER (WHERE e.value::float8 >= 8.0) AS s
 FROM facts f LEFT JOIN LATERAL jsonb_each(f.metrics) e ON e.key = 'm_total'
 WHERE f.id < 20000
 GROUP BY GROUPING SETS ((f.dim_a_id % 3, e.key), (f.dim_a_id % 3))
$q$);
SELECT * FROM check_query('gsets foreign arg elem filter each', $q$
 SELECT f.dim_a_id % 3 AS k, e.key, count(d.id) FILTER (WHERE e.value::float8 >= 8.0) AS n
 FROM facts f JOIN le_d d ON d.id = f.id
 LEFT JOIN LATERAL jsonb_each(f.metrics) e ON e.key = 'm_total'
 WHERE f.id < 20000
 GROUP BY GROUPING SETS ((f.dim_a_id % 3, e.key), (f.dim_a_id % 3))
$q$);
-- PG19 simplifies DistinctExpr over provably non-null CASE arms to OpExpr(<>) or BoolExpr(NOT); keep scan + parity.
SELECT * FROM check_query('child int union', $q$
 SELECT c.b, count(*) AS n
 FROM facts f LEFT JOIN LATERAL (SELECT key, value FROM jsonb_each(f.metrics)) ra ON ra.key = 'm_total'
 JOIN LATERAL (SELECT 0 AS b UNION (SELECT CASE WHEN CAST(ra.value AS integer) > 6 THEN 1 ELSE 2 END)) c ON true
 WHERE f.id < 20000 GROUP BY 1
$q$);
SELECT * FROM check_query('child bool union', $q$
 SELECT c.ok, count(*) AS n
 FROM facts f LEFT JOIN LATERAL (SELECT key, value FROM jsonb_each(f.metrics)) ra ON ra.key = 'm_total'
 JOIN LATERAL (SELECT true AS ok UNION (SELECT CASE WHEN CAST(ra.value AS integer) > 6 THEN true ELSE false END)) c ON true
 WHERE f.id < 20000 GROUP BY 1
$q$);
DROP FUNCTION check_query(text, text), outcome(text, bool), runs_in_scan(text), pushed, runq;
DROP TABLE facts_arr_tbl, facts_arr, facts_tbl, le_d, facts;
