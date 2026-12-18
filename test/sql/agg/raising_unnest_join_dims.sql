-- Raising expressions beside empty, indexed, range, CTE, and XMLTABLE dimensions
-- requires: build col
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
CREATE SCHEMA runjoin_dims;
SET search_path = runjoin_dims, public;
\ir test/common/sql/agg/base.sql
-- Each statement with the aggregate scan on and off as it is planned (the table scans on): whether the plan has a Sift node, the same answer, and the answer
CREATE FUNCTION check_plan(name text, q text) RETURNS TABLE (label text, scan bool, same bool, outcome text) LANGUAGE sql AS $$
  SELECT name, pushed(q), runq(q, true) = runq(q, false), left(runq(q, false), 90)
$$;
-- A dimension of no row (its condition keeps none, with fresh or stale statistics) beside a condition of the fact table that may raise. PostgreSQL's hash join reads the fact rows up to the
-- first its WHERE keeps before it builds the table of the dimension (row 1 raises, a late row does not), a nested loop over the fact table reads every row, and one that reads the
-- dimension first reads none
CREATE TABLE fe_first (id int, dim_id int, v int, metrics jsonb, items jsonb) USING sift_table;
CREATE TABLE fe_late (LIKE fe_first) USING sift_table;
CREATE TABLE fe_first_c (LIKE fe_first);
CREATE TABLE fe_late_c (LIKE fe_first);
SET sift.test_create_format1 = on;
CREATE TABLE fe_first1 (LIKE fe_first) USING sift_table;
CREATE TABLE fe_late1 (LIKE fe_first) USING sift_table;
CREATE TABLE fe_first_c1 (LIKE fe_first);
CREATE TABLE fe_late_c1 (LIKE fe_first);
SET sift.test_create_format1 = off;
DO $$
DECLARE t text;
BEGIN
  FOREACH t IN ARRAY ARRAY['', '_c', '1', '_c1'] LOOP
    EXECUTE format($i$INSERT INTO fe_first%1$s VALUES (1, 5, 1, '{"x": "bad"}', '7');
      INSERT INTO fe_first%1$s SELECT i, 1 + i %% 40, i %% 7 + 2, jsonb_build_object('x', i %% 5), '[{"k": 1}]' FROM generate_series(2, 20000) i;
      INSERT INTO fe_late%1$s SELECT i, 1 + i %% 40, i %% 7 + 2, jsonb_build_object('x', i %% 5), '[{"k": 1}]' FROM generate_series(1, 20000) i;
      INSERT INTO fe_late%1$s VALUES (90012, 5, 1, '{"x": "bad"}', '7')$i$, t);
    IF t LIKE '_c%' THEN
      PERFORM set_config('sift.test_create_format1', (t = '_c1')::text, true);
      EXECUTE format($i$CREATE INDEX ON fe_first%1$s USING sift_col (id, dim_id, v, metrics, items) WITH (paths = 'metrics.* float8, items[]{k int}');
        CREATE INDEX ON fe_late%1$s USING sift_col (id, dim_id, v, metrics, items) WITH (paths = 'metrics.* float8, items[]{k int}')$i$, t);
      PERFORM set_config('sift.test_create_format1', 'off', true);
    END IF;
  END LOOP;
END $$;
CREATE TABLE dims_e (id int PRIMARY KEY, kind text, score float8);
INSERT INTO dims_e SELECT g, 'k' || g % 3, g % 9 + 1 FROM generate_series(1, 2000) g;
CREATE TABLE dims_stale (id int, kind text, score float8);
INSERT INTO dims_stale SELECT * FROM dims_e;
VACUUM (FREEZE, ANALYZE) fe_first, fe_late, fe_first_c, fe_late_c, fe_first1, fe_late1, fe_first_c1, fe_late_c1, dims_e, dims_stale;
DELETE FROM dims_stale;
SELECT c.* FROM unnest(ARRAY['fe_first', 'fe_late', 'fe_first_c', 'fe_late_c', 'fe_first1', 'fe_late1', 'fe_first_c1', 'fe_late_c1']) t, (VALUES
 ('hash join, fresh statistics', 'SELECT d.kind, count(*) FROM %s f JOIN dims_e d ON d.id = f.dim_id WHERE 100 / (f.v - 1) > 0 AND d.score = 9.5 GROUP BY 1'),
 ('hash join, stale statistics', 'SELECT d.kind, count(*) FROM %s f JOIN dims_stale d ON d.id = f.dim_id WHERE 100 / (f.v - 1) > 0 GROUP BY 1'),
 ('hash join, EXISTS', 'SELECT d.kind, count(*) FROM %s f JOIN dims_e d ON d.id = f.dim_id WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x) AND d.score = 9.5 GROUP BY 1'),
 ('hash join, NOT EXISTS', $q$SELECT d.kind, count(*) FROM %s f JOIN dims_e d ON d.id = f.dim_id
   WHERE NOT EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE x ->> 'k' = '9') AND d.score = 9.5 GROUP BY 1$q$),
 ('semi join', 'SELECT count(*) FROM %s f WHERE 100 / (f.v - 1) > 0 AND f.dim_id IN (SELECT id FROM dims_e WHERE score = 9.5)'),
 ('Top-N', 'SELECT f.id, d.kind FROM %s f JOIN dims_e d ON d.id = f.dim_id WHERE 100 / (f.v - 1) > 0 AND d.score = 9.5 ORDER BY f.id LIMIT 3'),
 ('dimension read first', 'SELECT d.kind, count(*) FROM %s f JOIN dims_e d ON d.id = f.dim_id WHERE 100 / (f.v - 1) > 0 AND f.id < 30 AND d.score = 9.5 GROUP BY 1')) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;
SELECT c.label, c.same, c.outcome FROM unnest(ARRAY['fe_first', 'fe_late', 'fe_first_c', 'fe_late_c', 'fe_first1', 'fe_late1', 'fe_first_c1', 'fe_late_c1']) t,
 check_plan(t || ': hash join, raising cast', format($q$SELECT d.kind, count(*) FROM %s f JOIN dims_e d ON d.id = f.dim_id WHERE (f.metrics ->> 'x')::float8 >= 0 AND d.score > 999999
  GROUP BY 1$q$, t)) c;
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SELECT c.* FROM unnest(ARRAY['fe_first', 'fe_late', 'fe_first_c', 'fe_late_c', 'fe_first1', 'fe_late1', 'fe_first_c1', 'fe_late_c1']) t,
 check_plan(t || ': nested loop over the fact table', format('SELECT d.kind, count(*) FROM %s f JOIN dims_stale d ON d.id = f.dim_id WHERE 100 / (f.v - 1) > 0 GROUP BY 1', t)) c;
RESET enable_hashjoin;
RESET enable_mergejoin;

-- Under an EXISTS or an outer LIMIT, PostgreSQL may run the plan cheapest for the first groups: a nested loop that probes the fact table by its index and never reaches the row that raises
CREATE TABLE dims_tf (id int PRIMARY KEY, kind text);
INSERT INTO dims_tf SELECT g, 'k' || g % 3 FROM generate_series(1, 2000) g;
CREATE INDEX ON dims_tf (kind);
CREATE TABLE facts_tf (id int, dim_id int, v int);
INSERT INTO facts_tf SELECT i, 1 + i % 2000, i % 7 + 2 FROM generate_series(1, 50000) i;
INSERT INTO facts_tf VALUES (900012, 2, 1);
CREATE TABLE facts_tf1 (LIKE facts_tf);
INSERT INTO facts_tf1 SELECT * FROM facts_tf;
CREATE INDEX ON facts_tf (dim_id);
CREATE INDEX ON facts_tf1 (dim_id);
CREATE INDEX ON facts_tf USING sift_col (id, dim_id, v);
SET sift.test_create_format1 = on;
CREATE INDEX ON facts_tf1 USING sift_col (id, dim_id, v);
SET sift.test_create_format1 = off;
VACUUM (FREEZE, ANALYZE) dims_tf, facts_tf, facts_tf1;
SELECT c.* FROM unnest(ARRAY['facts_tf', 'facts_tf1']) t, (VALUES
 ('EXISTS of the groups', 'SELECT EXISTS (SELECT d.kind, count(*) FROM %s f JOIN dims_tf d ON d.id = f.dim_id WHERE 100 / (f.v - 1) > 0 GROUP BY d.kind)'),
 ('LIMIT over the ordered groups', $q$SELECT * FROM (SELECT d.kind, count(*) FROM %s f JOIN dims_tf d ON d.id = f.dim_id WHERE 100 / (f.v - 1) > 0 GROUP BY d.kind ORDER BY d.kind) s
   LIMIT 1$q$)) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;

-- A condition of a dimension that may raise, the fact table of no row: PostgreSQL's hash join reads no fact row and never reads the dimension
SELECT c.* FROM unnest(ARRAY['fe_late', 'fe_late_c', 'fe_late1', 'fe_late_c1']) t, (VALUES
 ('inner join', 'SELECT d.kind, count(*) FROM %s f JOIN dims_e d ON d.id = f.dim_id WHERE f.id + f.v < 0 AND 100 / (d.id - 5) > 0 GROUP BY 1'),
 ('LEFT join', 'SELECT d.kind, count(*) FROM %s f LEFT JOIN dims_e d ON d.id = f.dim_id AND 100 / (d.id - 5) > 0 WHERE f.id + f.v < 0 GROUP BY 1'),
 ('semi join', 'SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND EXISTS (SELECT 1 FROM dims_e d WHERE d.id = f.dim_id AND 100 / (d.id - 5) > 0)'),
 ('anti join', 'SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND NOT EXISTS (SELECT 1 FROM dims_e d WHERE d.id = f.dim_id AND 100 / (d.id - 5) > 0)')) v(name, q),
 check_plan(t || ': raising dimension condition, ' || v.name, format(v.q, t)) c;

-- An EXISTS in the argument of an aggregate with a FILTER: PostgreSQL tests the FILTER first, and never computes the EXISTS of a row it drops (row 90012 has a scalar for items)
SELECT c.* FROM unnest(ARRAY['fe_late', 'fe_late_c', 'fe_late1', 'fe_late_c1']) t, (VALUES
 ('count', $q$SELECT count(CASE WHEN EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE x ->> 'k' = '1') THEN 1 END) FILTER (WHERE f.id < 100) FROM %s f$q$),
 ('sum', $q$SELECT sum(CASE WHEN EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE x ->> 'k' = '1') THEN f.v END) FILTER (WHERE f.id < 100) FROM %s f$q$),
 ('count DISTINCT', $q$SELECT count(DISTINCT CASE WHEN EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE x ->> 'k' = '1') THEN f.v END) FILTER (WHERE f.id < 100)
   FROM %s f$q$),
 ('joined', $q$SELECT d.kind, count(CASE WHEN EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE x ->> 'k' = '1') THEN 1 END) FILTER (WHERE d.score > f.id)
   FROM %s f JOIN dims_e d ON d.id = f.dim_id GROUP BY 1$q$),
 ('GROUPING SETS', $q$SELECT f.dim_id %% 3 AS g, count(CASE WHEN EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE x ->> 'k' = '1') THEN 1 END) FILTER (WHERE f.id < 100)
   FROM %s f GROUP BY GROUPING SETS ((f.dim_id %% 3), ())$q$),
 ('HAVING', $q$SELECT f.dim_id %% 3 AS g, count(*) FROM %s f GROUP BY 1
   HAVING count(CASE WHEN EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE x ->> 'k' = '1') THEN 1 END) FILTER (WHERE f.id < 100) > 0$q$)) v(name, q),
 check_plan(t || ': EXISTS in the argument of an aggregate with a FILTER, ' || v.name, format(v.q, t)) c;

-- A dimension of periods with no row (f.id <@ d.r) empties the join as one of keys does; a RIGHT or FULL join above a join that reads every fact row reads them all too; a sub-select
-- that runs again (a LATERAL) reads the rows its hash join reads on that run, which depend on the runs before: it keeps the normal plan
CREATE TABLE dims_rng (id int, r int4range, kind text);
INSERT INTO dims_rng SELECT g, int4range(g * 10, g * 10 + 5), 'k' || g % 3 FROM generate_series(1, 200) g;
CREATE TABLE dims_rng_stale (LIKE dims_rng);
INSERT INTO dims_rng_stale SELECT * FROM dims_rng;
CREATE TABLE dims_lat (id int, grp int);
INSERT INTO dims_lat SELECT g, 1 FROM generate_series(1, 2000) g;
CREATE TABLE drv (grp int, min_id int);
INSERT INTO drv VALUES (2, 3), (2, 1);
VACUUM (FREEZE, ANALYZE) dims_rng, dims_rng_stale, dims_lat, drv;
DELETE FROM dims_rng_stale;
SELECT c.* FROM unnest(ARRAY['fe_first', 'fe_late', 'fe_first_c', 'fe_late_c', 'fe_first1', 'fe_late1', 'fe_first_c1', 'fe_late_c1']) t, (VALUES
 ('range join, no period', 'SELECT d.kind, count(*) FROM %s f JOIN dims_rng d ON f.id <@ d.r WHERE 100 / (f.v - 1) > 0 AND d.id < 0 GROUP BY 1'),
 ('FULL join over a range semi join of no period', $q$SELECT d2.kind, count(*), count(f.id) FROM (SELECT * FROM %s f WHERE 100 / (f.v - 1) > 0
   AND EXISTS (SELECT 1 FROM dims_rng d WHERE f.id <@ d.r AND d.id < 0)) f FULL JOIN dims_e d2 ON d2.id = f.dim_id GROUP BY 1$q$),
 ('RIGHT join over a range join of no period', $q$SELECT d2.kind, count(*), count(f.id) FROM (SELECT f.* FROM %s f JOIN dims_rng_stale d1 ON f.id <@ d1.r
   WHERE 100 / (f.v - 1) > 0) f RIGHT JOIN dims_e d2 ON d2.id = f.id GROUP BY 1$q$),
 ('LATERAL hash join run again', $q$SELECT drv.min_id, s.n FROM drv CROSS JOIN LATERAL (SELECT count(*) AS n FROM %s f JOIN dims_lat d ON d.id = f.dim_id
   WHERE d.grp = drv.grp AND f.id >= drv.min_id AND 100 / (f.v - 1) > 0) s$q$)) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;

-- A pseudo-constant condition PostgreSQL tests once, before it reads a row (a gating Result): false, no row raises, alone, beside a dimension of no row, or of rows
SELECT c.* FROM unnest(ARRAY['fe_first', 'fe_first_c', 'fe_first1', 'fe_first_c1']) t, (VALUES
 ('alone', $q$SELECT count(*) FROM %s f WHERE 100 / (f.v - 1) > 0 AND current_setting('application_name') = 'nope'$q$),
 ('dimension of no row', $q$SELECT d.kind, count(*) FROM %s f JOIN dims_e d ON d.id = f.dim_id
   WHERE 100 / (f.v - 1) > 0 AND current_setting('application_name') = 'nope' AND d.score = 9.5 GROUP BY 1$q$),
 ('dimension', $q$SELECT d.kind, count(*) FROM %s f JOIN dims_e d ON d.id = f.dim_id WHERE 100 / (f.v - 1) > 0 AND current_setting('application_name') = 'nope' GROUP BY 1$q$))
 v(name, q),
 check_plan(t || ': false pseudo-constant, ' || v.name, format(v.q, t)) c;

-- What PostgreSQL computes for the rows of a dimension that may raise, beside a fact table of no row: the output, HAVING, ORDER BY, window or UNION ALL of a sub-select, a VALUES list,
-- a function, a CTE. A plain sub-select or one of a safe aggregate keeps the scan
SELECT c.* FROM unnest(ARRAY['fe_late', 'fe_late_c', 'fe_late1', 'fe_late_c1']) t, (VALUES
 ('sub-select HAVING', $q$SELECT d.k, count(*) FROM %s f JOIN (SELECT id %% 40 AS id, max(kind) AS k FROM dims_e GROUP BY 1 HAVING 100 / (max(id) - 2000) > 0) d
   ON d.id = f.dim_id WHERE f.id + f.v < 0 GROUP BY 1$q$),
 ('sub-select ORDER BY', 'SELECT d.kind, count(*) FROM %s f JOIN (SELECT id, kind FROM dims_e ORDER BY 100 / (id - 5) LIMIT 50) d ON d.id = f.dim_id WHERE f.id + f.v < 0 GROUP BY 1'),
 ('sub-select UNION ALL', $q$SELECT d.x, count(*) FROM %s f JOIN (SELECT id, 1 AS x FROM dims_e UNION ALL SELECT id, 100 / (id - 5) FROM dims_e) d ON d.id = f.dim_id
   WHERE f.id + f.v < 0 GROUP BY 1$q$),
 ('sub-select window', $q$SELECT d.x, count(*) FROM %s f JOIN (SELECT id, 100 / (row_number() OVER (ORDER BY id) - 5) AS x FROM dims_e) d ON d.id = f.dim_id
   WHERE f.id + f.v < 0 GROUP BY 1$q$),
 ('VALUES', $q$SELECT d.x, count(*) FROM %s f JOIN (VALUES (5, 1), (6, 100 / (length(current_setting('application_name')) * 0))) d(id, x) ON d.id = f.dim_id
   WHERE f.id + f.v < 0 GROUP BY 1$q$),
 ('function', $q$SELECT d.id, count(*) FROM %s f JOIN jsonb_array_elements_text(('[' || current_setting('application_name') || ']')::jsonb) d(id) ON d.id::int = f.dim_id
   WHERE f.id + f.v < 0 GROUP BY 1$q$),
 ('CTE', 'WITH d AS MATERIALIZED (SELECT id, 100 / (id - 5) AS x FROM dims_e) SELECT d.x, count(*) FROM %s f JOIN d ON d.id = f.dim_id WHERE f.id + f.v < 0 GROUP BY 1'),
 ('plain sub-select', 'SELECT d.kind, count(*) FROM %s f JOIN (SELECT id, kind FROM dims_e WHERE score > 2) d ON d.id = f.dim_id GROUP BY 1'),
 ('sub-select of a safe aggregate', 'SELECT d.m, count(*) FROM %s f JOIN (SELECT id %% 40 AS id, max(score) AS m FROM dims_e GROUP BY 1) d ON d.id = f.dim_id GROUP BY 1')) v(name, q),
 check_plan(t || ': raising dimension relation, ' || v.name, format(v.q, t)) c;

-- A row Top-N whose WHERE may raise: PostgreSQL tests it on every row it sorts, or on the rows of an index in order up to the K-th; the scan, on the granules it reads alone
CREATE TABLE fe_pk (id int PRIMARY KEY, dim_id int, v int);
INSERT INTO fe_pk SELECT id, dim_id, v FROM fe_late_c;
CREATE TABLE fe_pk1 (LIKE fe_pk INCLUDING INDEXES);
INSERT INTO fe_pk1 SELECT * FROM fe_pk;
CREATE INDEX ON fe_pk USING sift_col (id, dim_id, v);
SET sift.test_create_format1 = on;
CREATE INDEX ON fe_pk1 USING sift_col (id, dim_id, v);
SET sift.test_create_format1 = off;
VACUUM (FREEZE, ANALYZE) fe_pk, fe_pk1;
SELECT c.* FROM unnest(ARRAY['fe_first', 'fe_late', 'fe_first_c', 'fe_late_c', 'fe_first1', 'fe_late1', 'fe_first_c1', 'fe_late_c1', 'fe_pk', 'fe_pk1']) t, (VALUES
 ('alone', 'SELECT f.id FROM %s f WHERE 100 / (f.v - 1) > 0 ORDER BY f.id LIMIT 1'),
 ('alone, descending', 'SELECT f.id FROM %s f WHERE 100 / (f.v - 1) > 0 ORDER BY f.id DESC LIMIT 1'),
 ('joined', 'SELECT f.id, d.kind FROM %s f JOIN dims_e d ON d.id = f.dim_id WHERE 100 / (f.v - 1) > 0 ORDER BY f.id LIMIT 1')) v(name, q),
 check_plan(t || ': Top-N of a raising WHERE, ' || v.name, format(v.q, t)) c;

-- The groups in the order of a nested loop of indexes, which PostgreSQL takes over a sort of the cheapest groups: it never reaches the row that raises
CREATE TABLE dims_ord (id int PRIMARY KEY, kind int);
-- 100,000 keys: the nested loop that probes the fact table for the first 50,000 costs more than one that reads every fact row, which the cheapest groups run
INSERT INTO dims_ord SELECT g, g FROM generate_series(1, 100000) g;
CREATE INDEX ON dims_ord (kind);
CREATE TABLE facts_ord (id int, dim_id int, v int);
-- a fact row for each of the 100,000 keys
INSERT INTO facts_ord SELECT i, i, i % 7 + 2 FROM generate_series(1, 100000) i;
INSERT INTO facts_ord VALUES (900001, 99999, 1);
CREATE TABLE facts_ord1 (LIKE facts_ord);
INSERT INTO facts_ord1 SELECT * FROM facts_ord;
CREATE INDEX ON facts_ord (dim_id);
CREATE INDEX ON facts_ord1 (dim_id);
CREATE INDEX ON facts_ord USING sift_col (id, dim_id, v);
SET sift.test_create_format1 = on;
CREATE INDEX ON facts_ord1 USING sift_col (id, dim_id, v);
SET sift.test_create_format1 = off;
VACUUM (FREEZE, ANALYZE) dims_ord, facts_ord, facts_ord1;
SET enable_sort = off;
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SELECT c.* FROM unnest(ARRAY['facts_ord', 'facts_ord1']) t,
 check_plan(t || ': ordered groups of a nested loop', format($q$SELECT d.kind, count(*) FROM %s f JOIN dims_ord d ON d.id = f.dim_id WHERE 100 / (f.v - 1) > 0 AND d.kind < 50000
  GROUP BY d.kind ORDER BY d.kind$q$, t)) c;
RESET enable_sort;
RESET enable_hashjoin;
RESET enable_mergejoin;

-- sift.score and sift.max_score outside the scan of a bm25 index raise for each row they are computed for: in a sub-select of an IN, PostgreSQL computes them for no row when no fact
-- row reaches the IN, and for every row of the sub-select when it does
SELECT c.* FROM unnest(ARRAY['fe_late', 'fe_late_c', 'fe_late1', 'fe_late_c1']) t, (VALUES
 ('score, IN', 'SELECT count(*) FROM %s f WHERE f.id %% 2 = 3 AND f.dim_id IN (SELECT id FROM (SELECT id, ctid FROM dims_e OFFSET 0) s WHERE sift.score(s.ctid) >= 0)'),
 ('score, NOT IN', 'SELECT count(*) FROM %s f WHERE f.id %% 2 = 3 AND f.dim_id NOT IN (SELECT id FROM (SELECT id, ctid FROM dims_e OFFSET 0) s WHERE sift.score(s.ctid) >= 0)'),
 ('max_score, IN', $q$SELECT count(*) FROM %s f WHERE f.id %% 2 = 3 AND f.dim_id IN (SELECT id FROM (SELECT id, ctid FROM dims_e OFFSET 0) s
   WHERE sift.max_score(s.ctid) >= 0)$q$)) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;

-- A builtin range operator compares the bounds of a range of a user's type by the comparison of its subtype, which may raise; a builtin range constructor raises for bounds out of
-- order, a union or difference of ranges for a result that is not contiguous, a multirange constructor for a NULL range: a dimension of them raises as one of a division
CREATE FUNCTION raising_int4_cmp(a int, b int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT btint4cmp(a, b) + 0 / (abs(a - b) < 1000)::int';
CREATE OPERATOR CLASS raising_int4_ops FOR TYPE int4 USING btree AS
  OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >, FUNCTION 1 raising_int4_cmp(int, int);
CREATE TYPE raising_range AS RANGE (subtype = int4, subtype_opclass = raising_int4_ops);
-- r and far compare by a division by zero: their bounds are 5,000 apart
CREATE TABLE dims_ur (id int PRIMARY KEY, r raising_range, far raising_range);
INSERT INTO dims_ur SELECT g, raising_range(g, g + 1), raising_range(g + 5000, g + 5001) FROM generate_series(1, 200) g;
VACUUM (FREEZE, ANALYZE) dims_ur;
SELECT c.* FROM unnest(ARRAY['fe_late', 'fe_late_c', 'fe_late1', 'fe_late_c1']) t, (VALUES
 ('user range overlap, LEFT join', 'SELECT d.id, count(*) FROM %s f LEFT JOIN dims_ur d ON d.id = f.dim_id AND d.r && d.far WHERE f.id + f.v < 0 GROUP BY 1'),
 ('user range equality, semi join', $q$SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND EXISTS (SELECT 1 FROM dims_ur d WHERE d.id = f.dim_id
   AND d.r = d.far)$q$),
 ('user range equality, anti join', $q$SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND NOT EXISTS (SELECT 1 FROM dims_ur d WHERE d.id = f.dim_id
   AND d.r = d.far)$q$),
 ('user range containment, IN', 'SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id IN (SELECT id FROM dims_ur d WHERE d.r @> d.id + 5000)'),
 ('user range containment, NOT IN', 'SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT id FROM dims_ur d WHERE d.r @> d.id + 5000)'),
 ('int4range bounds out of order', $q$SELECT d.kind, count(*) FROM %s f LEFT JOIN dims_rng d ON d.id = f.dim_id AND NOT isempty(int4range(d.id, 3))
   WHERE f.id + f.v < 0 GROUP BY 1$q$),
 ('int4range union not contiguous', $q$SELECT d.kind, count(*) FROM %s f LEFT JOIN dims_rng d ON d.id = f.dim_id AND NOT isempty(d.r + int4range(0, 1))
   WHERE f.id + f.v < 0 GROUP BY 1$q$),
 ('int4range difference not contiguous', $q$SELECT count(*) FROM %s f WHERE f.id + f.v < 0
   AND NOT EXISTS (SELECT 1 FROM dims_rng d WHERE d.id = f.dim_id AND NOT isempty(int4range(0, 5000) - d.r))$q$),
 ('multirange of a NULL range', $q$SELECT count(*) FROM %s f WHERE f.id + f.v < 0
   AND NOT EXISTS (SELECT 1 FROM dims_rng d WHERE d.id = f.dim_id AND NOT isempty(int4multirange(VARIADIC ARRAY[NULL::int4range, d.r])))$q$),
 ('builtin int4range overlap', 'SELECT d.kind, count(*) FROM %s f LEFT JOIN dims_rng d ON d.id = f.dim_id AND d.r && int4range(5, 50) GROUP BY 1')) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;

-- A CTE a dimension reads through another CTE or a sub-select raises as the CTE it reads; a join of two dimensions raises through its condition, a JSON_TABLE in it through its document
CREATE TABLE dims_b (id int, kind text);
INSERT INTO dims_b SELECT id, kind FROM dims_e;
VACUUM (FREEZE, ANALYZE) dims_b;
SELECT c.* FROM unnest(ARRAY['fe_late', 'fe_late_c', 'fe_late1', 'fe_late_c1']) t, (VALUES
 ('chained CTE', $q$WITH a AS MATERIALIZED (SELECT id, 100 / (id - 5) AS x FROM dims_e), b AS MATERIALIZED (SELECT id, x FROM a)
   SELECT b.x, count(*) FROM %s f JOIN b ON b.id = f.dim_id WHERE f.id + f.v < 0 GROUP BY 1$q$),
 ('chained CTE, LEFT join', $q$WITH a AS MATERIALIZED (SELECT id, 100 / (id - 5) AS x FROM dims_e), b AS MATERIALIZED (SELECT id, x FROM a)
   SELECT b.x, count(*) FROM %s f LEFT JOIN b ON b.id = f.dim_id WHERE f.id + f.v < 0 GROUP BY 1$q$),
 ('sub-select of a CTE', $q$WITH a AS MATERIALIZED (SELECT id, 100 / (id - 5) AS x FROM dims_e)
   SELECT d.x, count(*) FROM %s f LEFT JOIN (SELECT id, x FROM a OFFSET 0) d ON d.id = f.dim_id WHERE f.id + f.v < 0 GROUP BY 1$q$),
 ('CTE of a safe CTE', $q$WITH a AS MATERIALIZED (SELECT id, kind FROM dims_e), b AS MATERIALIZED (SELECT id, kind FROM a)
   SELECT b.kind, count(*) FROM %s f JOIN b ON b.id = f.dim_id GROUP BY 1$q$),
 ('LEFT join of a raising join', $q$SELECT b.kind, count(*) FROM %s f LEFT JOIN (dims_e a JOIN dims_b b ON a.id = b.id AND 100 / (a.id + b.id - 10) > 0) ON a.id = f.dim_id
   WHERE f.id + f.v < 0 GROUP BY 1$q$),
 ('semi join of a raising join', $q$SELECT count(*) FROM %s f WHERE f.id + f.v < 0
   AND EXISTS (SELECT 1 FROM dims_e a JOIN dims_b b ON a.id = b.id AND 100 / (a.id + b.id - 10) > 0 WHERE a.id = f.dim_id)$q$),
 ('anti join of a raising join', $q$SELECT count(*) FROM %s f WHERE f.id + f.v < 0
   AND NOT EXISTS (SELECT 1 FROM dims_e a JOIN dims_b b ON a.id = b.id AND 100 / (a.id + b.id - 10) > 0 WHERE a.id = f.dim_id)$q$),
 ('LEFT join of a JSON_TABLE join', $q$SELECT count(*) FROM %s f LEFT JOIN (dims_e a JOIN JSON_TABLE(('[' || current_setting('application_name') || ']')::jsonb, '$[*]'
   COLUMNS (x int PATH '$')) j ON j.x = a.id) ON a.id = f.dim_id WHERE f.id + f.v < 0$q$)) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;

-- A row Top-N whose WHERE may raise, by an index whose granules are in the order of its first key (order_array_columns): PostgreSQL sorts every row, so it tests the WHERE of each
CREATE TABLE fe_ord (LIKE fe_pk);
INSERT INTO fe_ord SELECT * FROM fe_pk;
CREATE TABLE fe_ord1 (LIKE fe_pk);
INSERT INTO fe_ord1 SELECT * FROM fe_pk;
CREATE INDEX ON fe_ord USING sift_col (id, dim_id, v) WITH (order_array_columns = 'id');
SET sift.test_create_format1 = on;
CREATE INDEX ON fe_ord1 USING sift_col (id, dim_id, v) WITH (order_array_columns = 'id');
SET sift.test_create_format1 = off;
VACUUM (FREEZE, ANALYZE) fe_ord, fe_ord1;
SELECT c.* FROM unnest(ARRAY['fe_ord', 'fe_ord1']) t, (VALUES
 ('alone', 'SELECT f.id FROM %s f WHERE 100 / (f.v - 1) > 0 ORDER BY f.id LIMIT 1'),
 ('alone, descending', 'SELECT f.id FROM %s f WHERE 100 / (f.v - 1) > 0 ORDER BY f.id DESC LIMIT 1'),
 ('quiet WHERE', 'SELECT f.id FROM %s f WHERE f.v > 1 ORDER BY f.id LIMIT 3')) v(name, q),
 check_plan(t || ': ordered granules, Top-N of a raising WHERE, ' || v.name, format(v.q, t)) c;

-- sift.score and sift.max_score are computed by the BM25 scan of the one table of a query whose conditions all match it: not of a table sampled, nor beside a join, nor under an OR
CREATE TABLE dims_tx (id int PRIMARY KEY, body text);
INSERT INTO dims_tx SELECT g, CASE WHEN g % 2 = 0 THEN 'word ' ELSE 'other ' END || g FROM generate_series(1, 200) g;
CREATE INDEX ON dims_tx USING sift (body);
VACUUM (FREEZE, ANALYZE) dims_tx;
SELECT c.* FROM unnest(ARRAY['fe_late', 'fe_late_c', 'fe_late1', 'fe_late_c1']) t, (VALUES
 ('score of a sampled table, NOT IN', $q$SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT id FROM dims_tx d TABLESAMPLE SYSTEM (100)
   WHERE d.body @@> 'word' AND sift.score(d.ctid) >= 0)$q$),
 ('score of a sampled table, IN', $q$SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id IN (SELECT id FROM dims_tx d TABLESAMPLE SYSTEM (100)
   WHERE d.body @@> 'word' AND sift.score(d.ctid) >= 0 OFFSET 0)$q$),
 ('max_score of a join, NOT IN', $q$SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT d.id FROM dims_tx d JOIN dims_e a ON a.id = d.id
   WHERE d.body @@> 'word' AND CASE WHEN a.id > 0 THEN sift.max_score(d.ctid) >= 0 ELSE true END)$q$),
 ('score under an OR of a FULL join, NOT IN', $q$SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT d.id FROM dims_tx d FULL JOIN dims_e a
   ON a.id = d.id WHERE (d.body @@> 'word' OR a.id = 1) AND (sift.score(d.ctid) >= 0 OR a.id = 1))$q$)) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;

-- PostgreSQL computes no call of a function that returns a record when it plans the query, whatever its volatility: the call raises where the plan runs it
CREATE FUNCTION raising_record(x int) RETURNS record LANGUAGE plpgsql IMMUTABLE AS $f$BEGIN RAISE EXCEPTION 'raising_record'; END$f$;
CREATE FUNCTION raising_out(x int, OUT a int, OUT b int) LANGUAGE plpgsql IMMUTABLE AS $f$BEGIN RAISE EXCEPTION 'raising_out'; END$f$;
SELECT c.* FROM unnest(ARRAY['fe_late', 'fe_late_c', 'fe_late1', 'fe_late_c1']) t, (VALUES
 ('immutable record, NOT IN', 'SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT id FROM dims_e d WHERE raising_record(1) IS NULL)'),
 ('immutable OUT parameters, NOT IN', 'SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT id FROM dims_e d WHERE (raising_out(1)).a = 1)'),
 ('immutable record, Top-N', $q$SELECT f.id FROM %s f WHERE CASE WHEN f.id = 90012 THEN raising_record(1) IS NULL ELSE true END ORDER BY f.id LIMIT 1$q$)) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;

-- Arrays, composites and records of a raising range compare by the comparison of its subtype, as the range does
CREATE TYPE raising_box AS (r raising_range);
CREATE TABLE dims_ua (id int PRIMARY KEY, r_arr raising_range[], far_arr raising_range[], mr_arr raising_multirange[], far_mr_arr raising_multirange[],
  b raising_box, far_b raising_box, r raising_range, far raising_range);
INSERT INTO dims_ua SELECT id, ARRAY[r], ARRAY[far], ARRAY[multirange(r)], ARRAY[multirange(far)], ROW(r)::raising_box, ROW(far)::raising_box, r, far FROM dims_ur;
VACUUM (FREEZE, ANALYZE) dims_ua;
SELECT c.* FROM unnest(ARRAY['fe_late', 'fe_late_c', 'fe_late1', 'fe_late_c1']) t, (VALUES
 ('array of ranges, LEFT join', 'SELECT d.id, count(*) FROM %s f LEFT JOIN dims_ua d ON d.id = f.dim_id AND d.r_arr = d.far_arr WHERE f.id + f.v < 0 GROUP BY 1'),
 ('array of ranges, NOT IN', 'SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT id FROM dims_ua d WHERE d.r_arr < d.far_arr)'),
 ('array of multiranges, NOT IN', 'SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT id FROM dims_ua d WHERE d.mr_arr = d.far_mr_arr)'),
 ('composite of a range, LEFT join', 'SELECT d.id, count(*) FROM %s f LEFT JOIN dims_ua d ON d.id = f.dim_id AND d.b = d.far_b WHERE f.id + f.v < 0 GROUP BY 1'),
 ('composite of a range, NOT IN', 'SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT id FROM dims_ua d WHERE d.b < d.far_b)'),
 ('array of records, NOT IN', 'SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT id FROM dims_ua d WHERE ARRAY[ROW(d.r)] = ARRAY[ROW(d.far)])'),
 ('row comparison, NOT IN', 'SELECT count(*) FROM %s f WHERE f.id + f.v < 0 AND f.dim_id NOT IN (SELECT id FROM dims_ua d WHERE ROW(d.r, d.id) < ROW(d.far, d.id))')) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;

-- CTEs of nested WITH queries and of CTEs several scans read; an XMLTABLE in a dimension; a sub-select of an outer CTE planned as an init plan or a hashed NOT IN
CREATE TABLE dims_bad (id int, d int);
INSERT INTO dims_bad VALUES (1, 0);
SELECT c.* FROM unnest(ARRAY['fe_late', 'fe_late_c', 'fe_late1', 'fe_late_c1']) t,
 check_plan(t || ': nested WITH of a safe CTE', format($q$WITH a AS MATERIALIZED (SELECT id, kind FROM dims_e) SELECT * FROM (WITH b AS MATERIALIZED (SELECT id, kind FROM a)
   SELECT d.kind, count(*) FROM %s f LEFT JOIN (SELECT id, kind FROM b OFFSET 0) d ON d.id = f.dim_id GROUP BY 1) s ORDER BY 1$q$, t)) c;
SELECT c.* FROM unnest(ARRAY['fe_late', 'fe_late_c', 'fe_late1', 'fe_late_c1']) t, (VALUES
 ('XMLTABLE in a sub-select', $q$SELECT count(*) FROM %s f LEFT JOIN (SELECT x FROM XMLTABLE('/r/x' PASSING '<r><x>a</x></r>' COLUMNS x int PATH '.')
   OFFSET 0) d ON d.x = f.dim_id WHERE f.id + f.v < 0$q$),
 ('XMLTABLE in a UNION ALL', $q$SELECT count(*) FROM %s f LEFT JOIN (SELECT id AS x FROM dims_e UNION ALL SELECT x FROM XMLTABLE('/r/x'
   PASSING '<r><x>a</x></r>' COLUMNS x int PATH '.')) d ON d.x = f.dim_id WHERE f.id + f.v < 0$q$),
 ('XMLTABLE in a CTE', $q$WITH d AS MATERIALIZED (SELECT x FROM XMLTABLE('/r/x' PASSING '<r><x>a</x></r>' COLUMNS x int PATH '.'))
   SELECT count(*) FROM %s f LEFT JOIN d ON d.x = f.dim_id WHERE f.id + f.v < 0$q$)) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;
-- whether the scan of the fact table tests the sub-select of a raising outer CTE before its other condition depends on the format of the table: the answers agree
SELECT c.label, c.same FROM unnest(ARRAY['fe_late', 'fe_late_c', 'fe_late1', 'fe_late_c1']) t, (VALUES
 ('NOT IN of a raising outer CTE', $q$WITH bad AS MATERIALIZED (SELECT id + 100 / d AS id FROM dims_bad)
   SELECT count(*) FROM %s f WHERE f.v = 999 AND f.dim_id NOT IN (SELECT id FROM bad)$q$),
 ('init plan of a raising outer CTE', $q$WITH bad AS MATERIALIZED (SELECT id + 100 / d AS id FROM dims_bad)
   SELECT count(*) FROM %s f WHERE f.v = 999 AND f.dim_id < (SELECT max(id) FROM bad)$q$)) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;
-- a diamond of 24 CTEs, each reading the one before twice, plans in time linear in their number
SELECT format('WITH c0 AS MATERIALIZED (SELECT id, kind FROM dims_e), %s SELECT d.kind, count(*) FROM fe_late_c f JOIN c24 d ON d.id = f.dim_id GROUP BY 1',
  string_agg(format('c%s AS MATERIALIZED (SELECT a.id, a.kind FROM c%s a JOIN c%s b USING (id))', g, g - 1, g - 1), ', ')) AS diamond FROM generate_series(1, 24) g \gset
SET statement_timeout = '20s';
SELECT * FROM check_plan('diamond of CTEs', :'diamond');
RESET statement_timeout;

-- A join of two or three dimensions whose equality may raise (merged into an equivalence class) or whose condition of no column may raise, the fact table of no row
SELECT c.* FROM unnest(ARRAY['fe_late', 'fe_late_c', 'fe_late1', 'fe_late_c1']) t, (VALUES
 ('raising equality of a joined dimension', $q$SELECT b.kind, count(*) FROM %s f LEFT JOIN (dims_e a JOIN dims_b b ON a.id = 100 / (b.id - 5)) ON a.id = f.dim_id
   WHERE f.id + f.v < 0 GROUP BY 1$q$),
 ('raising equality of three joined dimensions', $q$SELECT b.kind, count(*) FROM %s f LEFT JOIN (dims_e a JOIN dims_b b ON a.id = b.id JOIN dims_e e
   ON e.id = 100 / (b.id - 5)) ON a.id = f.dim_id WHERE f.id + f.v < 0 GROUP BY 1$q$),
 ('raising equality of an anti join', $q$SELECT count(*) FROM %s f WHERE f.id + f.v < 0
   AND NOT EXISTS (SELECT 1 FROM dims_e a JOIN dims_b b ON a.id = 100 / (b.id - 5) WHERE a.id = f.dim_id)$q$),
 ('raising constant condition of a joined dimension', $q$SELECT b.kind, count(*) FROM %s f LEFT JOIN (dims_e a JOIN dims_b b
   ON a.id = b.id AND 100 / (length(current_setting('application_name')) - length(current_setting('application_name'))) > 0) ON a.id = f.dim_id
   WHERE f.id + f.v < 0 GROUP BY 1$q$)) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;

SELECT c.* FROM unnest(ARRAY['fe_late', 'fe_late_c', 'fe_late1', 'fe_late_c1']) t, (VALUES
 ('LEFT JOIN, residual WHERE drops raising pre-join derivation',
  'SELECT d.kind, sum(1 / (f.v - 1)) FROM %s f LEFT JOIN dims_e d ON d.id = f.dim_id WHERE d.kind IS NULL OR d.kind = ''k1'' GROUP BY 1'),
 ('LEFT JOIN, raising ON before raising pre-join derivation',
  'SELECT d.kind, avg((f.id * 1e37)::float4) FROM %s f LEFT JOIN dims_e d ON d.id = f.dim_id AND 1 / (d.id + f.id - f.id - 2) > 0 GROUP BY 1'),
 ('LEFT JOIN, raising array_agg then raising pre-join derivation',
  'SELECT d.kind, array_agg(1 / (d.id - 2)), avg((f.id * 1e37)::float4) FROM %s f LEFT JOIN dims_e d ON d.id = f.dim_id GROUP BY 1'),
 ('LEFT JOIN, raising pre-join derivation then raising array_agg',
  'SELECT d.kind, avg((f.id * 1e37)::float4), array_agg(1 / (d.id - 2)) FROM %s f LEFT JOIN dims_e d ON d.id = f.dim_id GROUP BY 1'),
 ('LEFT JOIN, raising jsonb_agg then raising pre-join derivation',
  'SELECT d.kind, jsonb_agg(1 / (d.id - 2)), avg((f.id * 1e37)::float4) FROM %s f LEFT JOIN dims_e d ON d.id = f.dim_id GROUP BY 1'),
 ('LEFT JOIN, two raising post-join derivations',
  'SELECT d.kind, sum(CASE WHEN d.id = 3 THEN (''bad_'' || d.id)::int ELSE 1 END), avg(1 / (d.id - 2)) FROM %s f LEFT JOIN dims_e d ON d.id = f.dim_id GROUP BY 1'),
 ('LEFT JOIN, raising post-join derivation then raising array_agg',
  'SELECT d.kind, sum(CASE WHEN d.id = 3 THEN (''bad_'' || d.id)::int ELSE 1 END), array_agg(1 / (d.id - 2)) FROM %s f LEFT JOIN dims_e d ON d.id = f.dim_id GROUP BY 1'),
 ('LEFT JOIN, raising array_agg then raising post-join derivation',
  'SELECT d.kind, array_agg(CASE WHEN d.id = 3 THEN (''bad_'' || d.id)::int ELSE 1 END), sum(1 / (d.id - 2)) FROM %s f LEFT JOIN dims_e d ON d.id = f.dim_id GROUP BY 1')) v(name, q),
 check_plan(t || ': ' || v.name, format(v.q, t)) c;

SET client_min_messages = warning;
DROP SCHEMA runjoin_dims CASCADE;
RESET ALL;
