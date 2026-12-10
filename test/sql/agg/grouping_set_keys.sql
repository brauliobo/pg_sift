-- Group keys computed inside the nullable input of an outer join (placeholders) under grouping sets: one set leaves a key out, so the
-- grouping step marks the keys nulled; the keys are still the expressions of the input, NULL for the rows no input row matched.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET seq_page_cost = 10000; SET random_page_cost = 10000;
CREATE TABLE gs_facts (id int PRIMARY KEY, dim_a_id int, day date, kind text,
	metrics_a jsonb CHECK (jsonb_typeof(metrics_a) = 'object'));
INSERT INTO gs_facts SELECT i, i % 7, date '2024-01-01' + i % 5, (ARRAY['a', 'b', NULL])[1 + i % 3],
	jsonb_build_object('catg_i_catg_a', i % 10, 'catg_i', 3, 'catg_m', i % 4) FROM generate_series(1, 3000) i;
SELECT CASE WHEN current_setting('sift.test_create_format1', true) = 'on' THEN 'auto'
            ELSE 'rollup(metrics_a.*)' END AS gs_preagg \gset
CREATE INDEX gs_facts_col ON gs_facts USING sift_col (id, dim_a_id, day, kind, metrics_a) WITH (paths = 'metrics_a.* float8', preagg = :'gs_preagg');
VACUUM (FREEZE, ANALYZE) gs_facts;

\ir test/common/sql/agg/check_pushed.sql

-- two grouping sets: both include the computed key, one includes the attribute, and days without a match retain a row
SELECT * FROM check_query($q$
 WITH parsed AS (
   SELECT f.id, f.day, f.kind, split_part(e.key, '_', 1) AS category, nullif(split_part(e.key, '_', 2), '') AS val,
          CASE WHEN f.dim_a_id % 2 = 0 THEN 'even' ELSE 'odd' END AS attribute, e.value::float8 AS v
   FROM gs_facts f CROSS JOIN LATERAL jsonb_each(f.metrics_a) e
 )
 SELECT coalesce(p.category, 'm_total') AS category, p.val, p.attribute, d.day, count(DISTINCT p.id) AS n, avg(p.v) AS mean
 FROM (VALUES (date '2024-01-01'), (date '2024-01-03'), (date '2030-01-01')) d(day)
 LEFT JOIN parsed p ON p.day = d.day
 GROUP BY GROUPING SETS ((p.category, p.val, p.attribute, d.day), (p.category, p.val, d.day))
$q$);
-- the same with a ROLLUP over the placeholders and a parameterized native index path
SET enable_seqscan = off;
SELECT * FROM check_query($q$
 WITH parsed AS (
   SELECT f.id, f.day, split_part(e.key, '_', 1) AS category, e.value::float8 AS v
   FROM gs_facts f CROSS JOIN LATERAL jsonb_each(f.metrics_a) e
 )
 SELECT p.category, d.day, count(*) AS rows, count(p.id) AS n, sum(p.v) AS total
 FROM (VALUES (date '2024-01-01'), (date '2030-01-01')) d(day)
 LEFT JOIN parsed p ON p.day = d.day
 GROUP BY ROLLUP (p.category, d.day)
$q$);

RESET enable_seqscan;

-- a constant key: the scan groups by none of it, computes its GROUPING() and the empty set nulls it in the output (PostgreSQL 17 hands it over as the bare constant, 18 as a placeholder)
SELECT * FROM check_query($q$
 SELECT 'cur'::text AS label, kind, count(*) FROM gs_facts GROUP BY GROUPING SETS ((1, 2), ()) ORDER BY 1 NULLS FIRST, 2 NULLS FIRST
$q$);
-- a ROLLUP over a constant and a column; a constant that is no key stays the constant, and so does one read through an expression
SELECT * FROM check_query($q$
 SELECT 'cur'::text AS label, 7 AS seven, kind, 'x' || kind AS tagged, count(*) FROM gs_facts GROUP BY ROLLUP (1, kind) ORDER BY 1 NULLS FIRST, 3 NULLS FIRST
$q$);
-- two constants, one of them the key of a set of its own
SELECT * FROM check_query($q$
 SELECT 1 AS one, 'cur'::text AS label, count(*) FROM gs_facts GROUP BY GROUPING SETS ((1), (2), ())
$q$);
-- GROUPING() of two constants; a HAVING over one; a NULL constant; a CUBE with an expression of the constant that is no key; a distinct count beside the empty set
SELECT * FROM check_query($q$
 SELECT 1 AS one, 'cur'::text AS label, count(*), GROUPING(1, 'cur'::text) AS g FROM gs_facts GROUP BY GROUPING SETS ((1), (2), ())
$q$);
SELECT * FROM check_query($q$
 SELECT 'cur'::text AS label, kind, count(*) FROM gs_facts GROUP BY GROUPING SETS ((1, 2), ()) HAVING 'cur'::text IS NOT NULL
$q$);
SELECT * FROM check_query($q$
 SELECT NULL::text AS label, kind, count(*) FROM gs_facts GROUP BY GROUPING SETS ((1, 2), (2), ())
$q$);
SELECT * FROM check_query($q$
 SELECT 'cur'::text AS label, kind, upper('cur'::text) AS u, count(*) FROM gs_facts GROUP BY CUBE (1, 2)
$q$);
SELECT * FROM check_query($q$
 SELECT 'cur'::text AS label, kind, count(DISTINCT dim_a_id) FROM gs_facts GROUP BY GROUPING SETS ((1, 2), (1), ())
$q$);
-- two keys of one constant: their GROUPING() would be one expression, so the normal plan answers
SELECT * FROM check_query($q$
 SELECT 'cur'::text AS a, 'cur'::text AS b, count(*) FROM gs_facts GROUP BY GROUPING SETS ((1), (2), ())
$q$);
-- Keys that are expressions of a sub-select: PostgreSQL pulls the sub-select up and hands each key to the grouping step as a placeholder that the step nulls.
-- Each shape is pushed and gives the rows of the normal plan, GROUPING() and the NULL rows of the sets included (kind and dim_a_id hold NULLs of their own).
CREATE FUNCTION same_order(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE off text[]; on_ text[];
BEGIN
	SET LOCAL sift.enable_agg = off;
	EXECUTE 'SELECT array_agg(t::text) FROM (' || q || ') t' INTO off;
	SET LOCAL sift.enable_agg = on;
	EXECUTE 'SELECT array_agg(t::text) FROM (' || q || ') t' INTO on_;
	RETURN off = on_;
END $$;
CREATE TABLE gs_sub (n int, q text);
INSERT INTO gs_sub VALUES
	(1, 'SELECT k, count(*) AS n FROM (SELECT upper(kind) AS k FROM gs_facts) p GROUP BY GROUPING SETS ((k), ()) ORDER BY 1 NULLS FIRST, 2'),
	(2, 'SELECT k, g, GROUPING(k, g) AS gr, count(*) AS n FROM (SELECT coalesce(kind, ''none'') AS k, dim_a_id % 3 AS g FROM gs_facts) p GROUP BY ROLLUP (k, g) ORDER BY 3, 1 NULLS FIRST, 2 NULLS FIRST'),
	(3, 'SELECT k, g, GROUPING(k) AS gk, GROUPING(g) AS gg, sum(v) FROM (SELECT upper(kind) AS k, dim_a_id % 3 AS g, id AS v FROM gs_facts) p GROUP BY CUBE (k, g) ORDER BY 3, 4, 1 NULLS FIRST, 2 NULLS FIRST'),
	(4, 'SELECT k, d, count(*) AS n FROM (SELECT left(kind, 1) AS k, day + 1 AS d FROM gs_facts) p GROUP BY GROUPING SETS ((k, d), (d), (k)) ORDER BY 1 NULLS FIRST, 2 NULLS FIRST, 3'),
	(5, 'SELECT k, count(*) AS n, count(DISTINCT id) FILTER (WHERE id % 2 = 0) AS n_even FROM (SELECT id, kind || ''_'' || dim_a_id AS k FROM gs_facts) p GROUP BY ROLLUP (k) ORDER BY 1 NULLS FIRST, GROUPING(k)'),
	(6, 'SELECT k, count(*) AS n FROM (SELECT split_part(e.key, ''_'', 1) AS k FROM gs_facts f CROSS JOIN LATERAL jsonb_each(f.metrics_a) e) p GROUP BY GROUPING SETS ((k), ()) ORDER BY 1 NULLS FIRST, 2'),
	(7, 'SELECT k, count(*) AS n, sum(c) AS total FROM (SELECT lower(kind) AS k, id % 10 AS c FROM gs_facts) p GROUP BY GROUPING SETS ((k), ()) HAVING GROUPING(k) = 1 OR count(*) > 100 ORDER BY 1 NULLS FIRST, 2');
SELECT n, (check_query(q)).*, same_order(q) AS same_order FROM gs_sub ORDER BY n;
-- A dimension the facts join to
CREATE TABLE gs_dims (id int PRIMARY KEY, region text NOT NULL);
INSERT INTO gs_dims SELECT i, 'r' || i % 3 FROM generate_series(0, 6) i;
ANALYZE gs_dims;
-- The keys of a sub-select over a join to the dimension: the star computes a placeholder of an expression as it computes the expression
DELETE FROM gs_sub;
INSERT INTO gs_sub VALUES
	(8, 'SELECT p.region, p.k, count(*) AS n FROM (SELECT d.region, upper(f.kind) AS k FROM gs_facts f JOIN gs_dims d ON d.id = f.dim_a_id) p GROUP BY ROLLUP (p.region, p.k) ORDER BY 1 NULLS FIRST, 2 NULLS FIRST, 3'),
	(9, 'SELECT p.k, count(*) AS n, sum(p.v) AS total FROM (SELECT coalesce(f.kind, ''none'') || d.region AS k, f.id AS v FROM gs_facts f JOIN gs_dims d ON d.id = f.dim_a_id) p GROUP BY CUBE (p.k) ORDER BY 1 NULLS FIRST');
SELECT n, (check_query(q)).*, same_order(q) AS same_order FROM gs_sub ORDER BY n;
-- a condition on the placeholders of both tables is planned, and gives the rows of the normal plan
SELECT differences FROM check_query($q$
 SELECT p.k, count(*) AS n FROM (SELECT upper(f.kind) AS k, d.region FROM gs_facts f JOIN gs_dims d ON d.id = f.dim_a_id) p WHERE p.k <> 'B' AND p.region = 'r1' GROUP BY ROLLUP (p.k)
$q$);
DROP TABLE gs_sub;
DROP FUNCTION same_order(text);
DROP FUNCTION check_query(text);
DROP TABLE gs_facts, gs_dims;
