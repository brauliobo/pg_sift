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

-- RowCompareExpr short-circuit parity across all 4 flavors (F2/F1 sift_table & sift_col) at default GUCs:
-- element 0 is unconditional (pushes and matches PostgreSQL), while element 1+ short-circuits (no spurious 22023 or silent wrong results).
RESET max_parallel_workers_per_gather;
RESET jit;
RESET seq_page_cost;
RESET random_page_cost;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;

CREATE TABLE rc_dim (id int PRIMARY KEY, flag bool, cut int);
INSERT INTO rc_dim SELECT i, (i % 50 <> 0), i % 3 FROM generate_series(1, 200) i;

CREATE TABLE rc_t2 (id int PRIMARY KEY, dim_id int, grp int, metrics jsonb) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_paths('rc_t2', 'metrics', 'metrics.* float8') IS NOT NULL AS paths;
INSERT INTO rc_t2
SELECT i, 1 + ((i - 1) % 200), i % 4,
       CASE WHEN i % 50 = 0 THEN '{"m1": 5, "m2": "bad"}'::jsonb
            WHEN i % 10 = 0 THEN '{"m1": 5, "m2": null}'::jsonb
            ELSE jsonb_build_object('m1', i % 7, 'm2', i::float8) END
FROM generate_series(1, 10000) i;
VACUUM (FREEZE, ANALYZE) rc_t2;

SET sift.test_create_format1 = on;
CREATE TABLE rc_t1 (LIKE rc_t2 INCLUDING ALL) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_paths('rc_t1', 'metrics', 'metrics.* float8') IS NOT NULL AS paths;
INSERT INTO rc_t1 SELECT * FROM rc_t2;
VACUUM (FREEZE, ANALYZE) rc_t1;
SET sift.test_create_format1 = off;

CREATE TABLE rc_c2 (LIKE rc_t2 INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO rc_c2 SELECT * FROM rc_t2;
CREATE INDEX rc_c2_col ON rc_c2 USING sift_col (id, dim_id, grp, metrics) WITH (paths = 'metrics.* float8');
VACUUM (FREEZE, ANALYZE) rc_c2;

SET sift.test_create_format1 = on;
CREATE TABLE rc_c1 (LIKE rc_t2 INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO rc_c1 SELECT * FROM rc_t2;
CREATE INDEX rc_c1_col ON rc_c1 USING sift_col (id, dim_id, grp, metrics) WITH (paths = 'metrics.* float8');
VACUUM (FREEZE, ANALYZE) rc_c1;
RESET sift.test_create_format1;
ANALYZE rc_dim;

CREATE FUNCTION rc_outcome(q text, agg bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
  PERFORM set_config('sift.enable_agg', CASE WHEN agg THEN 'on' ELSE 'off' END, true);
  EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text)::text, ''[]'') FROM (' || q || ') t' INTO r;
  RETURN r;
EXCEPTION WHEN OTHERS THEN
  RETURN 'ERR ' || SQLSTATE || ': ' || SQLERRM;
END $$;

CREATE FUNCTION rc_pushed(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
  PERFORM set_config('sift.enable_agg', 'on', true);
  FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
    IF l ~ 'Custom Scan \(Sift' THEN RETURN true; END IF;
  END LOOP;
  RETURN false;
END $$;

SELECT t, v.name,
       rc_pushed(format(v.q, t)) AS pushed,
       rc_outcome(format(v.q, t), true) = rc_outcome(format(v.q, t), false) AS same,
       left(rc_outcome(format(v.q, t), true), 65) AS res
FROM unnest(ARRAY['rc_t2', 'rc_t1', 'rc_c2', 'rc_c1']) t,
(VALUES
  ('01. elem0 uncond WHERE raises',
   $q$SELECT e.key, count(*) FROM %I f, jsonb_each(f.metrics) e WHERE ROW(e.value::float8, f.grp) < ROW(5, 1) GROUP BY 1$q$),
  ('02. elem0 uncond count(ROW) clean',
   $q$SELECT e.key, count(ROW(e.value::float8, f.grp) < ROW(5, 1)) FROM %I f, jsonb_each(f.metrics) e WHERE f.id %% 50 <> 0 GROUP BY 1$q$),
  ('03. elem0 uncond + elem1 repeat',
   $q$SELECT e.key, count(ROW(e.value::float8, e.value::float8) < ROW(5, 5)) FROM %I f, jsonb_each(f.metrics) e WHERE f.id %% 50 <> 0 GROUP BY 1$q$),
  ('04. elem1 short WHERE ROW(grp, val)',
   $q$SELECT e.key, count(*) FROM %I f, jsonb_each(f.metrics) e WHERE ROW(f.grp, e.value::float8) < ROW(1, 5) GROUP BY 1$q$),
  ('05. elem1 short count(ROW)',
   $q$SELECT e.key, count(ROW(f.grp, e.value::float8) < ROW(1, 5)) FROM %I f, jsonb_each(f.metrics) e GROUP BY 1$q$),
  ('06. elem1 short sum(CASE WHEN ROW)',
   $q$SELECT e.key, sum(CASE WHEN ROW(f.grp, e.value::float8) < ROW(1, 5) THEN 10 ELSE 1 END) FROM %I f, jsonb_each(f.metrics) e GROUP BY 1$q$),
  ('07. single-table WHERE ROW',
   $q$SELECT f.grp, count(*) FROM %I f WHERE ROW(f.grp, (f.metrics->>'m2')::float8) < ROW(1, 5) GROUP BY 1$q$),
  ('08. div-by-zero elem1 count(ROW)',
   $q$SELECT f.grp, count(ROW(f.grp, 100 / (f.id - 50)) < ROW(1, 2)) FROM %I f GROUP BY 1$q$),
  ('09. div-by-zero elem1 sum(CASE)',
   $q$SELECT f.grp, sum(CASE WHEN ROW(f.grp, 100 / (f.id - 50)) < ROW(1, 2) THEN 10 ELSE 1 END) FROM %I f GROUP BY 1$q$),
  ('10. JOIN rc_dim count(ROW) foreign var',
   $q$SELECT d.cut, count(ROW(d.flag, e.value::float8) < ROW(true, 5)) FROM %I f JOIN rc_dim d ON d.id = f.dim_id LEFT JOIN LATERAL jsonb_each(f.metrics) e ON e.key = 'm2' GROUP BY 1$q$),
  ('11. JOIN rc_dim sum(CASE) foreign var',
   $q$SELECT d.cut, sum(CASE WHEN ROW(d.flag, e.value::float8) < ROW(true, 5) THEN 10 ELSE 1 END) FROM %I f JOIN rc_dim d ON d.id = f.dim_id LEFT JOIN LATERAL jsonb_each(f.metrics) e ON e.key = 'm2' GROUP BY 1$q$),
  ('12. JOIN rc_dim WHERE ROW foreign var',
   $q$SELECT d.cut, count(*) FROM %I f JOIN rc_dim d ON d.id = f.dim_id LEFT JOIN LATERAL jsonb_each(f.metrics) e ON e.key = 'm2' WHERE ROW(d.flag, e.value::float8) < ROW(true, 5) GROUP BY 1$q$),
  ('13. JOIN rc_dim FILTER + count(ROW) mixed',
   $q$SELECT d.cut, sum(e.value::float8) FILTER (WHERE d.flag), count(ROW(d.flag, e.value::float8) < ROW(true, 5)) FROM %I f JOIN rc_dim d ON d.id = f.dim_id LEFT JOIN LATERAL jsonb_each(f.metrics) e ON e.key = 'm2' GROUP BY 1$q$)
) v(name, q)
ORDER BY t, v.name;

DROP TABLE rc_dim, rc_t2, rc_t1, rc_c2, rc_c1;

-- JsonExpr (JSON_EXISTS / JSON_VALUE / JSON_QUERY) short-circuit parity across all 4 flavors (F2/F1 sift_table & sift_col) at default GUCs:
-- only formatted_expr evaluates unconditionally; path_spec, passing_values, on_empty, and on_error short-circuit.
SET sift.test_create_format1 = off;
CREATE TABLE je_dim (id int PRIMARY KEY, flag bool, cut int);
INSERT INTO je_dim SELECT i, (i % 50 <> 0), i % 3 FROM generate_series(1, 200) i;

CREATE TABLE je_t2 (id int PRIMARY KEY, dim_id int, grp int, doc jsonb, metrics jsonb) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_paths('je_t2', 'doc', 'doc.* float8') IS NOT NULL AS doc_paths,
       sift.table_set_paths('je_t2', 'metrics', 'metrics.* float8') IS NOT NULL AS metrics_paths;
INSERT INTO je_t2
SELECT i, 1 + ((i - 1) % 200), i % 4,
       CASE WHEN i % 50 = 0 THEN NULL::jsonb
            WHEN i % 10 = 0 THEN '{}'::jsonb
            ELSE jsonb_build_object('a', i % 7, 'x', i) END,
       CASE WHEN i % 50 = 0 THEN '{"m1": 5, "m2": "bad"}'::jsonb
            WHEN i % 10 = 0 THEN '{"m1": 5, "m2": null}'::jsonb
            ELSE jsonb_build_object('m1', i % 7, 'm2', i::float8) END
FROM generate_series(1, 10000) i;
VACUUM (FREEZE, ANALYZE) je_t2;

SET sift.test_create_format1 = on;
CREATE TABLE je_t1 (LIKE je_t2 INCLUDING ALL) USING sift_table WITH (autovacuum_enabled = false);
SELECT sift.table_set_paths('je_t1', 'doc', 'doc.* float8') IS NOT NULL AS doc_paths,
       sift.table_set_paths('je_t1', 'metrics', 'metrics.* float8') IS NOT NULL AS metrics_paths;
INSERT INTO je_t1 SELECT * FROM je_t2;
VACUUM (FREEZE, ANALYZE) je_t1;
SET sift.test_create_format1 = off;

CREATE TABLE je_c2 (LIKE je_t2 INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO je_c2 SELECT * FROM je_t2;
CREATE INDEX je_c2_col ON je_c2 USING sift_col (id, dim_id, grp, doc, metrics) WITH (paths = 'doc.* float8, metrics.* float8');
VACUUM (FREEZE, ANALYZE) je_c2;

SET sift.test_create_format1 = on;
CREATE TABLE je_c1 (LIKE je_t2 INCLUDING ALL) WITH (autovacuum_enabled = false);
INSERT INTO je_c1 SELECT * FROM je_t2;
CREATE INDEX je_c1_col ON je_c1 USING sift_col (id, dim_id, grp, doc, metrics) WITH (paths = 'doc.* float8, metrics.* float8');
VACUUM (FREEZE, ANALYZE) je_c1;
RESET sift.test_create_format1;
ANALYZE je_dim;

SELECT t, v.name,
       rc_pushed(format(v.q, t)) AS pushed,
       rc_outcome(format(v.q, t), true) = rc_outcome(format(v.q, t), false) AS same,
       left(rc_outcome(format(v.q, t), true), 65) AS res
FROM unnest(ARRAY['je_t2', 'je_t1', 'je_c2', 'je_c1']) t,
(VALUES
  ('01. JSON_EXISTS uncond formatted_expr raises',
   $q$SELECT e.key, count(*) FROM %I f, jsonb_each(f.metrics) e WHERE JSON_EXISTS(jsonb_build_object('v', e.value::float8), '$.v ? (@ < 5)') GROUP BY 1$q$),
  ('02. JSON_EXISTS NULL formatted_expr PASSING WHERE',
   $q$SELECT e.key, count(*) FROM %I f, jsonb_each(f.metrics) e WHERE JSON_EXISTS(f.doc, '$.a ? (@ < $v)' PASSING e.value::float8 AS v) GROUP BY 1$q$),
  ('03. JSON_EXISTS NULL formatted_expr PASSING count',
   $q$SELECT e.key, count(JSON_EXISTS(f.doc, '$.a ? (@ < $v)' PASSING e.value::float8 AS v)) FROM %I f, jsonb_each(f.metrics) e GROUP BY 1$q$),
  ('04. JSON_EXISTS CASE WHEN THEN 10 ELSE 1 END',
   $q$SELECT e.key, sum(CASE WHEN JSON_EXISTS(f.doc, '$.a ? (@ < $v)' PASSING e.value::float8 AS v) THEN 10 ELSE 1 END) FROM %I f, jsonb_each(f.metrics) e GROUP BY 1$q$),
  ('05. JSON_VALUE NULL formatted_expr PASSING',
   $q$SELECT e.key, count(JSON_VALUE(f.doc, '$.x ? (@ <= $v)' PASSING e.value::float8 AS v RETURNING float8)) FROM %I f, jsonb_each(f.metrics) e GROUP BY 1$q$),
  ('06. JSON_QUERY NULL formatted_expr PASSING',
   $q$SELECT e.key, count(JSON_QUERY(f.doc, '$.a ? (@ < $v)' PASSING e.value::float8 AS v)) FROM %I f, jsonb_each(f.metrics) e GROUP BY 1$q$),
  ('07. JSON_VALUE DEFAULT ON EMPTY raising expr',
   $q$SELECT e.key, sum(JSON_VALUE(CASE WHEN f.id %% 50 = 0 THEN NULL::jsonb ELSE jsonb_build_object('x', f.grp) END, '$.x ? (@ >= 0 || @ == $v)' PASSING e.value::float8 AS v RETURNING float8 DEFAULT current_setting('server_encoding')::float8 ON EMPTY)) FROM %I f, jsonb_each(f.metrics) e GROUP BY 1$q$),
  ('08. JSON_VALUE DEFAULT ON ERROR raising expr',
   $q$SELECT e.key, sum(JSON_VALUE(CASE WHEN f.id %% 50 = 0 THEN NULL::jsonb ELSE jsonb_build_object('x', f.grp) END, '$.x' RETURNING float8 DEFAULT current_setting('server_encoding')::float8 ON ERROR)) FROM %I f, jsonb_each(f.metrics) e GROUP BY 1$q$),
  ('09. JSON_QUERY DEFAULT ON EMPTY/ERROR raising expr',
   $q$SELECT e.key, count(JSON_QUERY(CASE WHEN f.id %% 50 = 0 THEN NULL::jsonb ELSE jsonb_build_object('x', f.grp) END, '$.x' DEFAULT to_jsonb(current_setting('server_encoding')::float8) ON EMPTY)), count(JSON_QUERY(CASE WHEN f.id %% 50 = 0 THEN NULL::jsonb ELSE jsonb_build_object('x', f.grp) END, '$.x' WITHOUT WRAPPER DEFAULT to_jsonb(current_setting('server_encoding')::float8) ON ERROR)) FROM %I f, jsonb_each(f.metrics) e GROUP BY 1$q$),
  ('10. single-table jsonb_order WHERE JSON_EXISTS',
   $q$SELECT f.grp, count(*) FROM %I f WHERE JSON_EXISTS(f.doc, '$.a ? (@ < $v)' PASSING (f.metrics->>'m2')::float8 AS v) GROUP BY 1$q$),
  ('11. single-table jsonb_order FILTER JSON_EXISTS',
   $q$SELECT f.grp, count(*) FILTER (WHERE JSON_EXISTS(f.doc, '$.a ? (@ < $v)' PASSING (f.metrics->>'m2')::float8 AS v)) FROM %I f GROUP BY 1$q$),
  ('12. single-table jsonb_order SELECT JSON_VALUE/QUERY',
   $q$SELECT f.grp, sum(JSON_VALUE(f.doc, '$.x ? (@ <= $v)' PASSING (f.metrics->>'m2')::float8 AS v RETURNING float8)), count(JSON_QUERY(f.doc, '$.a ? (@ < $v)' PASSING (f.metrics->>'m2')::float8 AS v)) FROM %I f GROUP BY 1$q$),
  ('13. single-table div-by-zero JSON_EXISTS NULL doc',
   $q$SELECT f.grp, count(JSON_EXISTS(f.doc, '$.a ? (@ < $v)' PASSING (100 / (f.id - 50)) AS v)) FROM %I f GROUP BY 1$q$),
  ('14. JOIN je_dim count(JSON_EXISTS) foreign var',
   $q$SELECT d.cut, count(JSON_EXISTS(CASE WHEN NOT d.flag THEN NULL::jsonb ELSE '{"a": 5}'::jsonb END, '$.a ? (@ < $v)' PASSING e.value::float8 AS v)) FROM %I f JOIN je_dim d ON d.id = f.dim_id LEFT JOIN LATERAL jsonb_each(f.metrics) e ON e.key = 'm2' GROUP BY 1$q$),
  ('15. JOIN je_dim CASE WHEN JSON_EXISTS foreign var',
   $q$SELECT d.cut, sum(CASE WHEN JSON_EXISTS(CASE WHEN NOT d.flag THEN NULL::jsonb ELSE '{"a": 5}'::jsonb END, '$.a ? (@ < $v)' PASSING e.value::float8 AS v) THEN 10 ELSE 1 END) FROM %I f JOIN je_dim d ON d.id = f.dim_id LEFT JOIN LATERAL jsonb_each(f.metrics) e ON e.key = 'm2' GROUP BY 1$q$),
  ('16. JOIN je_dim WHERE JSON_EXISTS foreign var',
   $q$SELECT d.cut, count(*) FROM %I f JOIN je_dim d ON d.id = f.dim_id LEFT JOIN LATERAL jsonb_each(f.metrics) e ON e.key = 'm2' WHERE JSON_EXISTS(CASE WHEN NOT d.flag THEN NULL::jsonb ELSE '{"a": 5}'::jsonb END, '$.a ? (@ < $v)' PASSING e.value::float8 AS v) GROUP BY 1$q$),
  ('17. JOIN je_dim FILTER + JSON_VALUE/QUERY mixed',
   $q$SELECT d.cut, sum(e.value::float8) FILTER (WHERE d.flag), count(JSON_VALUE(CASE WHEN NOT d.flag THEN NULL::jsonb ELSE '{"x": 5}'::jsonb END, '$.x ? (@ <= $v)' PASSING e.value::float8 AS v RETURNING float8)), count(JSON_QUERY(CASE WHEN NOT d.flag THEN NULL::jsonb ELSE '{"a": 5}'::jsonb END, '$.a ? (@ <= $v)' PASSING e.value::float8 AS v)) FROM %I f JOIN je_dim d ON d.id = f.dim_id LEFT JOIN LATERAL jsonb_each(f.metrics) e ON e.key = 'm2' GROUP BY 1$q$),
  ('18. top-n ORDER BY LIMIT WHERE JSON_EXISTS',
   $q$SELECT f.id, f.grp FROM %I f WHERE JSON_EXISTS(f.doc, '$.a ? (@ < $v)' PASSING (100 / (f.id - 50)) AS v) ORDER BY f.id LIMIT 5$q$),
  ('19. top-n ORDER BY LIMIT SELECT JSON_VALUE',
   $q$SELECT f.id, JSON_VALUE(f.doc, '$.x ? (@ <= $v)' PASSING (f.metrics->>'m2')::float8 AS v RETURNING float8) FROM %I f ORDER BY f.id LIMIT 5$q$)
) v(name, q)
ORDER BY t, v.name;

DROP FUNCTION rc_outcome(text, bool), rc_pushed(text);
DROP TABLE je_dim, je_t2, je_t1, je_c2, je_c1;
