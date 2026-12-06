-- A row of a LATERAL unnest or an EXISTS whose read of a column raised, beside an outer join that reads the column, and the conditions of a join that may raise
-- requires: build col
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
CREATE SCHEMA runjoin;
SET search_path = runjoin, public;
\ir test/common/sql/agg/base.sql
CREATE FUNCTION check_query(name text, q text) RETURNS TABLE (label text, scan bool, same bool, outcome text) LANGUAGE sql AS $$
  SELECT name, runs_in_scan(q), outcome(q, false) = outcome(q, true), left(outcome(q, true), 90)
$$;
CREATE TABLE dims (id int PRIMARY KEY, kind text, score float8);
INSERT INTO dims SELECT g, 'k' || g % 3, g % 9 + 1 FROM generate_series(1, 40) g;
CREATE TABLE facts (id int, dim_id int, metrics jsonb, items jsonb, tags int[]);
INSERT INTO facts SELECT i, 1 + i % 40, jsonb_build_object('main', i % 9 + 1, 'side', i % 5),
  CASE WHEN i % 3 = 0 THEN '[{"kind": "x"}]'::jsonb ELSE '[{"kind": "y"}, {"kind": "z"}]'::jsonb END, ARRAY[50 + i % 3, 60]
FROM generate_series(1, 3000) i;
-- rows whose main holds no number: one no dimension matches (and no tag), one a dimension matches, one with no tag
INSERT INTO facts VALUES (90001, 999, '{"main": "bad", "side": 1}', '[{"kind": "x"}, {"kind": "w"}]', ARRAY[70, 71]),
  (90002, 5, '{"main": "bad", "side": 1}', '[{"kind": "x"}]', ARRAY[1, 70]),
  (90003, 999, '{"main": "bad", "side": 1}', '[]', '{}'), (90006, 99999, '{"main": 1, "side": 1}', '[]', '{}');
CREATE INDEX facts_col ON facts USING sift_col (id, dim_id, metrics, items, tags) WITH (paths = 'metrics.* float8, items[]{kind text}');
VACUUM (FREEZE, ANALYZE) facts, dims;

-- An EXISTS of the row beside a LEFT join no key matches, whose ON clause alone reads the cast: the row counts once
SELECT * FROM check_query('EXISTS jsonb, unmatched LEFT JOIN, ON-only cast', $q$
 SELECT count(*) AS n, count(d.kind) AS nd FROM facts f LEFT JOIN dims d ON d.id = f.dim_id AND d.score < (f.metrics -> 'main')::float8
 WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE x ->> 'kind' IN ('x', 'w')) AND (f.id = 90001 OR f.id < 72) $q$);
SELECT * FROM check_query('EXISTS unnest, unmatched LEFT JOIN, ON-only cast', $q$
 SELECT count(*) AS n, count(d.kind) AS nd FROM facts f LEFT JOIN dims d ON d.id = f.dim_id AND d.score < (f.metrics -> 'main')::float8
 WHERE EXISTS (SELECT 1 FROM unnest(f.tags) t WHERE t IN (50, 70)) AND (f.id = 90001 OR f.id < 72) $q$);

-- A join keyed on an element of the row: probed with the elements the row has
SELECT * FROM check_query('element-keyed LEFT JOIN, ON-only cast, matched', $q$
 SELECT u.tk, d.kind, count(*) FROM facts f CROSS JOIN LATERAL unnest(f.tags) AS u(tk)
 LEFT JOIN dims d ON d.id = u.tk AND d.score < (f.metrics -> 'main')::float8 WHERE f.id = 90002 OR f.id < 50 GROUP BY 1, 2 $q$);
SELECT * FROM check_query('element-keyed LEFT JOIN, ON-only cast, unmatched', $q$
 SELECT u.tk, d.kind, count(*) FROM facts f CROSS JOIN LATERAL unnest(f.tags) AS u(tk)
 LEFT JOIN dims d ON d.id = u.tk AND d.score < (f.metrics -> 'main')::float8 WHERE f.id = 90001 OR f.id < 50 GROUP BY 1, 2 $q$);

-- An outer join beside a lateral whose ON clause reads the cast of the row: raised only when a key matches it, or when the groups read it
SELECT * FROM check_query('LEFT JOIN, ON-only cast, unmatched row', $q$
 SELECT x ->> 'kind' AS k, d.kind, count(*) FROM facts f LEFT JOIN dims d ON d.id = f.dim_id AND d.score < (f.metrics -> 'main')::float8
 CROSS JOIN LATERAL jsonb_array_elements(f.items) x WHERE f.id = 90001 OR f.id < 100 GROUP BY 1, 2 $q$);
SELECT * FROM check_query('LEFT JOIN, ON-only cast, matched row', $q$
 SELECT x ->> 'kind' AS k, d.kind, count(*) FROM facts f LEFT JOIN dims d ON d.id = f.dim_id AND d.score < (f.metrics -> 'main')::float8
 CROSS JOIN LATERAL jsonb_array_elements(f.items) x WHERE f.id = 90002 OR f.id < 100 GROUP BY 1, 2 $q$);
SELECT * FROM check_query('LEFT JOIN, ON and grouped cast, unmatched row', $q$
 SELECT x ->> 'kind' AS k, d.kind, count(*), sum((f.metrics -> 'main')::float8) FROM facts f LEFT JOIN dims d ON d.id = f.dim_id AND d.score < (f.metrics -> 'main')::float8
 CROSS JOIN LATERAL jsonb_array_elements(f.items) x WHERE f.id = 90001 OR f.id < 100 GROUP BY 1, 2 $q$);
SELECT * FROM check_query('FULL JOIN, ON-only cast, unmatched row', $q$
 SELECT x ->> 'kind' AS k, d.kind, count(*) FROM facts f FULL JOIN dims d ON d.id = f.dim_id AND d.score < (f.metrics -> 'main')::float8
 CROSS JOIN LATERAL jsonb_array_elements(f.items) x WHERE f.id = 90001 OR f.id < 100 GROUP BY 1, 2 $q$);
SELECT * FROM check_query('LEFT LATERAL of no element, ON-only cast', $q$
 SELECT x ->> 'kind' AS k, d.kind, count(*) FROM facts f LEFT JOIN dims d ON d.id = f.dim_id AND d.score < (f.metrics -> 'main')::float8
 LEFT JOIN LATERAL jsonb_array_elements(f.items) x ON true WHERE f.id = 90003 OR f.id < 100 GROUP BY 1, 2 $q$);
SELECT * FROM check_query('LEFT LATERAL of no element, grouped cast', $q$
 SELECT x ->> 'kind' AS k, d.kind, count(*), sum((f.metrics -> 'main')::float8) FROM facts f LEFT JOIN dims d ON d.id = f.dim_id
 LEFT JOIN LATERAL jsonb_array_elements(f.items) x ON true WHERE f.id = 90003 OR f.id < 100 GROUP BY 1, 2 $q$);

-- Conditions of a join that may raise are tested in the order of PostgreSQL's plan, and an equality it hashes for every row of one side
SELECT * FROM check_query('unkeyed inner join, raising condition beside another', $q$
 SELECT d.kind, count(*) FROM facts f JOIN dims d ON d.score < 100.0 / (f.id - 2) AND d.score > f.id + 100 GROUP BY 1 $q$);
SELECT * FROM check_query('unkeyed inner join, raising condition after another', $q$
 SELECT d.kind, count(*) FROM facts f JOIN dims d ON d.score > f.id + 100 AND d.score < 100.0 / (f.id - 2) GROUP BY 1 $q$);
CREATE TABLE empty_dims (id int, kind text, score numeric);
INSERT INTO empty_dims SELECT g, 'k', g FROM generate_series(1, 5000) g;
ANALYZE empty_dims;
DELETE FROM empty_dims;
SELECT * FROM check_query('FULL JOIN of an emptied dimension, raising equality', $q$
 SELECT d.kind, count(*) FROM facts f FULL JOIN empty_dims d ON d.score = 100.0 / (f.id - 2) GROUP BY 1 $q$);

-- A cheaper condition that is false drops the pair before the cast that raises is tested
SELECT * FROM check_query('LEFT JOIN, cheaper condition before the cast', $q$
 SELECT x ->> 'kind' AS k, d.kind, count(*) FROM facts f LEFT JOIN dims d ON d.id = f.dim_id AND d.score > f.id AND d.score < (f.metrics -> 'main')::float8
 CROSS JOIN LATERAL jsonb_array_elements(f.items) x WHERE f.id = 90002 OR f.id < 100 GROUP BY 1, 2 $q$);
SELECT * FROM check_query('FULL JOIN, cheaper condition before the cast', $q$
 SELECT d.kind, count(*), count(f.id) FROM facts f FULL JOIN dims d ON d.id = f.dim_id AND d.score > f.id AND d.score < (f.metrics -> 'main')::float8 GROUP BY 1 $q$);
SELECT * FROM check_query('lateral FULL JOIN, cheaper condition before the cast', $q$
 SELECT x ->> 'kind' AS k, d.kind, count(*) FROM facts f CROSS JOIN LATERAL jsonb_array_elements(f.items) x
 FULL JOIN dims d ON d.id = f.dim_id AND d.score > f.id AND d.score < (f.metrics -> 'main')::float8 GROUP BY 1, 2 $q$);
SELECT * FROM check_query('lateral FULL JOIN, ON-only cast, matched row', $q$
 SELECT x ->> 'kind' AS k, d.kind, count(*) FROM facts f CROSS JOIN LATERAL jsonb_array_elements(f.items) x
 FULL JOIN dims d ON d.id = f.dim_id AND d.score < (f.metrics -> 'main')::float8 GROUP BY 1, 2 $q$);
SELECT * FROM check_query('WHERE, cheaper condition before the cast', $q$
 SELECT x ->> 'kind' AS k, d.kind, count(*) FROM facts f LEFT JOIN dims d ON d.id = f.dim_id CROSS JOIN LATERAL jsonb_array_elements(f.items) x
 WHERE (f.id = 90002 OR f.id < 100) AND d.score > f.id AND d.score < (f.metrics -> 'main')::float8 GROUP BY 1, 2 $q$);
SELECT * FROM check_query('EXISTS, cheaper condition before the cast', $q$
 SELECT count(*) AS n, count(d.kind) AS nd FROM facts f LEFT JOIN dims d ON d.id = f.dim_id AND d.score > f.id AND d.score < (f.metrics -> 'main')::float8
 WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE x ->> 'kind' IN ('x', 'w')) AND (f.id = 90002 OR f.id < 72) $q$);
SELECT * FROM check_query('FILTER EXISTS, cheaper condition before the cast', $q$
 SELECT d.kind, count(*) FILTER (WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE x ->> 'kind' = 'x')) AS n
 FROM facts f LEFT JOIN dims d ON d.id = f.dim_id AND d.score > f.id AND d.score < (f.metrics -> 'main')::float8 WHERE f.id = 90002 OR f.id < 72 GROUP BY 1 $q$);

-- An equality PostgreSQL merges by (no hash) is computed for every row of the sorted side, even of an empty table
CREATE TABLE empty_dims_mj (id int, kind text, m money, ts timestamp);
INSERT INTO empty_dims_mj SELECT g, 'k', g, timestamp '2020-01-01' + g * interval '1 day' FROM generate_series(1, 5000) g;
ANALYZE empty_dims_mj;
DELETE FROM empty_dims_mj;
SELECT * FROM check_query('FULL JOIN of an emptied dimension, raising money equality', $q$
 SELECT d.kind, count(*) FROM facts f FULL JOIN empty_dims_mj d ON d.m = (100 / (f.id - 2))::numeric::money GROUP BY 1 $q$);
SELECT * FROM check_query('JOIN of an emptied dimension, raising timestamp = date', $q$
 SELECT d.kind, count(*) FROM facts f JOIN empty_dims_mj d ON d.ts = (date '2020-01-01' + (100 / (f.id - 2))) GROUP BY 1 $q$);
SELECT * FROM check_query('FULL JOIN of an emptied dimension, raising timestamp = date', $q$
 SELECT d.kind, count(*) FROM facts f FULL JOIN empty_dims_mj d ON d.ts = (date '2020-01-01' + (100 / (f.id - 2))) GROUP BY 1 $q$);

-- A comparison of an indexed column of the dimension may be its Index Cond, tested for every fact row before any other condition or key
CREATE TABLE dims_idx (id int, kind text, score float8);
INSERT INTO dims_idx SELECT g, 'k' || g % 3, g % 997 + 1 FROM generate_series(1, 20000) g;
CREATE INDEX ON dims_idx (score);
CREATE TABLE dims_big (id int, kind text, score float8);
INSERT INTO dims_big SELECT g, 'k' || g % 3, g % 9 + 1 FROM generate_series(1, 20000) g;
CREATE INDEX ON dims_big (id, score);
ANALYZE dims_idx, dims_big;
SELECT * FROM check_query('JOIN, raising comparison of an indexed column', $q$
 SELECT d.kind, count(*) FROM facts f JOIN dims_idx d ON d.score < 100.0 / (f.id - 2) AND d.score > f.id + 100 GROUP BY 1 $q$);
SELECT * FROM check_query('LEFT JOIN, raising comparison of an indexed column', $q$
 SELECT d.kind, count(*) FROM facts f LEFT JOIN dims_idx d ON d.score < 100.0 / (f.id - 2) AND d.score > f.id + 100 GROUP BY 1 $q$);
SELECT * FROM check_query('JOIN, raising comparison of the second column of an index', $q$
 SELECT d.kind, count(*) FROM facts f JOIN dims_big d ON d.id = f.dim_id AND d.score < 100.0 / (f.id - 90006) WHERE f.id < 100 OR f.dim_id = 99999 GROUP BY 1 $q$);
SELECT * FROM check_query('LEFT JOIN, raising comparison of the second column of an index', $q$
 SELECT d.kind, count(*) FROM facts f LEFT JOIN dims_big d ON d.id = f.dim_id AND d.score < 100.0 / (f.id - 90006) WHERE f.id < 100 OR f.dim_id = 99999 GROUP BY 1 $q$);

-- Past 255 conditions of an ON clause before the cast: the cast still raises when a pair passes all of them, and none when one before is false
SELECT * FROM check_query('LEFT JOIN, cast after 255 conditions', (SELECT format($q$
 SELECT d.kind, count(*) FROM facts f LEFT JOIN dims d ON d.id = f.dim_id AND %s AND d.score < (f.metrics -> 'main')::float8
 WHERE f.id = 90002 OR f.id < 50 GROUP BY 1 $q$, string_agg(format('d.score > f.id - %s', 100000 + k), ' AND ')) FROM generate_series(1, 255) k));
SELECT * FROM check_query('lateral LEFT JOIN, cast after 255 conditions', (SELECT format($q$
 SELECT x ->> 'kind' AS k, d.kind, count(*) FROM facts f LEFT JOIN dims d ON d.id = f.dim_id AND %s AND d.score < (f.metrics -> 'main')::float8
 CROSS JOIN LATERAL jsonb_array_elements(f.items) x WHERE f.id = 90002 OR f.id < 50 GROUP BY 1, 2 $q$, string_agg(format('d.score > f.id - %s', 100000 + k), ' AND '))
 FROM generate_series(1, 255) k));
SELECT * FROM check_query('LEFT JOIN, cast after 256 conditions, one false', (SELECT format($q$
 SELECT d.kind, count(*) FROM facts f LEFT JOIN dims d ON d.id = f.dim_id AND %s AND d.score < (f.metrics -> 'main')::float8
 WHERE f.id = 90002 OR f.id < 50 GROUP BY 1 $q$, string_agg(format('d.score > f.id - %s', CASE WHEN k = 7 THEN 1000 ELSE 100000 + k END), ' AND '))
 FROM generate_series(1, 256) k));
SELECT * FROM check_query('lateral LEFT JOIN, cast after 256 conditions, one false', (SELECT format($q$
 SELECT x ->> 'kind' AS k, d.kind, count(*) FROM facts f LEFT JOIN dims d ON d.id = f.dim_id AND %s AND d.score < (f.metrics -> 'main')::float8
 CROSS JOIN LATERAL jsonb_array_elements(f.items) x WHERE f.id = 90002 OR f.id < 50 GROUP BY 1, 2 $q$,
 string_agg(format('d.score > f.id - %s', CASE WHEN k = 7 THEN 1000 ELSE 100000 + k END), ' AND ')) FROM generate_series(1, 256) k));

-- Two casts of a row raise: the error is that of the cast PostgreSQL meets first, the ON clause before the groups when a key matches the row
CREATE TABLE facts_ab (LIKE facts);
INSERT INTO facts_ab SELECT * FROM facts WHERE id <= 3000;
INSERT INTO facts_ab VALUES (90001, 999, '{"a": "bad_int", "b": "bad_f8"}', '[{"kind": "x"}]', ARRAY[70]),
  (90002, 5, '{"a": "bad_int", "b": "bad_f8"}', '[{"kind": "x"}]', ARRAY[70]);
CREATE INDEX facts_ab_col ON facts_ab USING sift_col (id, dim_id, metrics, items, tags) WITH (paths = 'metrics.* float8, items[]{kind text}');
VACUUM (FREEZE, ANALYZE) facts_ab;
SELECT * FROM check_query('two casts, ON before the groups, matched', $q$
 SELECT d.kind, sum((f.metrics ->> 'a')::float8) FROM facts_ab f LEFT JOIN dims d ON d.id = f.dim_id AND d.score < (f.metrics -> 'b')::float8
 WHERE f.id = 90002 OR f.id < 50 GROUP BY 1 $q$);
SELECT * FROM check_query('lateral, two casts, ON before the groups, matched', $q$
 SELECT x ->> 'kind' AS k, d.kind, sum((f.metrics ->> 'a')::float8) FROM facts_ab f LEFT JOIN dims d ON d.id = f.dim_id AND d.score < (f.metrics -> 'b')::float8
 CROSS JOIN LATERAL jsonb_array_elements(f.items) x WHERE f.id = 90002 OR f.id < 50 GROUP BY 1, 2 $q$);
SELECT * FROM check_query('two casts, non-strict ON before the groups, matched', $q$
 SELECT d.kind, sum((f.metrics ->> 'a')::float8) FROM facts_ab f LEFT JOIN dims d ON d.id = f.dim_id AND d.score IS DISTINCT FROM (f.metrics -> 'b')::float8
 WHERE f.id = 90002 OR f.id < 50 GROUP BY 1 $q$);
SELECT * FROM check_query('lateral, two casts, non-strict ON before the groups, matched', $q$
 SELECT x ->> 'kind' AS k, d.kind, sum((f.metrics ->> 'a')::float8) FROM facts_ab f LEFT JOIN dims d ON d.id = f.dim_id
 AND d.score IS DISTINCT FROM (f.metrics -> 'b')::float8 CROSS JOIN LATERAL jsonb_array_elements(f.items) x WHERE f.id = 90002 OR f.id < 50 GROUP BY 1, 2 $q$);
SELECT * FROM check_query('two casts, non-strict ON condition first, matched', $q$
 SELECT d.kind, count(*) FROM facts_ab f LEFT JOIN dims d ON d.id = f.dim_id AND d.score IS DISTINCT FROM (f.metrics -> 'b')::float8
 AND d.score < (f.metrics ->> 'a')::float8 WHERE f.id = 90002 OR f.id < 50 GROUP BY 1 $q$);
SELECT * FROM check_query('two casts, ON never runs, unmatched', $q$
 SELECT d.kind, sum((f.metrics ->> 'a')::float8) FROM facts_ab f LEFT JOIN dims d ON d.id = f.dim_id AND d.score < (f.metrics -> 'b')::float8
 WHERE f.id = 90001 OR f.id < 50 GROUP BY 1 $q$);
SELECT * FROM check_query('lateral, two casts, ON never runs, unmatched', $q$
 SELECT x ->> 'kind' AS k, d.kind, sum((f.metrics ->> 'a')::float8) FROM facts_ab f LEFT JOIN dims d ON d.id = f.dim_id AND d.score < (f.metrics -> 'b')::float8
 CROSS JOIN LATERAL jsonb_array_elements(f.items) x WHERE f.id = 90001 OR f.id < 50 GROUP BY 1, 2 $q$);

-- A lateral function that raises for a row (a scalar, not an array) runs after the join: a key or a condition that drops the row raises nothing, a cast an ON clause reads raises first
CREATE TABLE dims2 (id int PRIMARY KEY, name text);
INSERT INTO dims2 SELECT g, 'n' || g FROM generate_series(1, 20) g;
CREATE TABLE facts_fn (LIKE facts);
INSERT INTO facts_fn SELECT id, dim_id, metrics || jsonb_build_object('x', id % 7, 'b', id % 20 + 1), items, tags FROM facts WHERE id <= 300;
INSERT INTO facts_fn VALUES (90011, 5, '{"main": 1, "x": 1, "b": 3}', '7', '{}'), (90012, 5, '{"main": 1, "x": "bad", "b": "bad"}', '7', '{}'),
  (90013, 999, '{"main": 1, "x": "bad", "b": 2}', '7', '{}');
CREATE INDEX facts_fn_col ON facts_fn USING sift_col (id, dim_id, metrics, items, tags) WITH (paths = 'metrics.* float8, items[]{kind text}');
CREATE TABLE facts_fn1 (LIKE facts_fn);
INSERT INTO facts_fn1 SELECT * FROM facts_fn;
SET sift.test_create_format1 = on;
CREATE INDEX facts_fn1_col ON facts_fn1 USING sift_col (id, dim_id, metrics, items, tags) WITH (paths = 'metrics.* float8, items[]{kind text}');
RESET sift.test_create_format1;
VACUUM (FREEZE, ANALYZE) facts_fn, facts_fn1, dims2;
SELECT c.* FROM unnest(ARRAY['facts_fn', 'facts_fn1']) t, check_query(t || ': lateral function, condition of an inner join drops the row', format($q$
 SELECT x ->> 'kind' AS k, d.kind, count(*) FROM %s f JOIN dims d ON d.id = f.dim_id AND d.score > f.id
 CROSS JOIN LATERAL jsonb_array_elements(f.items) x WHERE f.id < 10 OR f.id = 90011 GROUP BY 1, 2 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['facts_fn', 'facts_fn1']) t, check_query(t || ': lateral function, inner join key drops the row', format($q$
 SELECT x ->> 'kind' AS k, d.kind, count(*) FROM %s f JOIN dims d ON d.id = f.dim_id
 CROSS JOIN LATERAL jsonb_array_elements(f.items) x WHERE f.id < 10 OR f.id = 90013 GROUP BY 1, 2 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['facts_fn', 'facts_fn1']) t, check_query(t || ': lateral function, matched LEFT JOIN, ON cast raises first', format($q$
 SELECT x ->> 'kind' AS k, d.kind, count(*) FROM %s f LEFT JOIN dims d ON d.id = f.dim_id AND d.score < (f.metrics -> 'x')::float8
 CROSS JOIN LATERAL jsonb_array_elements(f.items) x WHERE f.id < 10 OR f.id = 90012 GROUP BY 1, 2 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['facts_fn', 'facts_fn1']) t, check_query(t || ': lateral function, matched JOIN, ON cast raises first', format($q$
 SELECT x ->> 'kind' AS k, d.kind, count(*) FROM %s f JOIN dims d ON d.id = f.dim_id AND d.score < (f.metrics -> 'x')::float8
 CROSS JOIN LATERAL jsonb_array_elements(f.items) x WHERE f.id < 10 OR f.id = 90012 GROUP BY 1, 2 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['facts_fn', 'facts_fn1']) t, check_query(t || ': lateral function, unmatched LEFT JOIN, the function raises', format($q$
 SELECT x ->> 'kind' AS k, d.kind, count(*) FROM %s f LEFT JOIN dims d ON d.id = f.dim_id AND d.score < (f.metrics -> 'x')::float8
 CROSS JOIN LATERAL jsonb_array_elements(f.items) x WHERE f.id < 10 OR f.id = 90013 GROUP BY 1, 2 $q$, t)) c;

-- A dimension keyed on a cast of a member of a document
SELECT c.* FROM unnest(ARRAY['facts_fn', 'facts_fn1']) t, check_query(t || ': LEFT JOIN keyed on ->> int cast', format($q$
 SELECT d2.name, count(*) FROM %s f LEFT JOIN dims2 d2 ON d2.id = (f.metrics ->> 'b')::int WHERE f.id < 50 GROUP BY 1 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['facts_fn', 'facts_fn1']) t, check_query(t || ': LEFT JOIN keyed on -> bigint cast', format($q$
 SELECT d2.name, count(*) FROM %s f LEFT JOIN dims2 d2 ON d2.id = (f.metrics -> 'b')::bigint WHERE f.id < 50 GROUP BY 1 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['facts_fn', 'facts_fn1']) t, check_query(t || ': LEFT JOIN keyed on -> bigint cast, raising row', format($q$
 SELECT d2.name, count(*) FROM %s f LEFT JOIN dims2 d2 ON d2.id = (f.metrics -> 'b')::bigint WHERE f.id < 50 OR f.id = 90012 GROUP BY 1 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['facts_fn', 'facts_fn1']) t, check_query(t || ': two dimensions, keyed on ->> int cast, raising row', format($q$
 SELECT d.kind, d2.name, sum((f.metrics -> 'main')::float8) FROM %s f LEFT JOIN dims d ON d.id = f.dim_id LEFT JOIN dims2 d2 ON d2.id = (f.metrics ->> 'b')::int
 WHERE f.id < 50 OR f.id = 90012 GROUP BY 1, 2 $q$, t)) c;

SET client_min_messages = warning;
DROP SCHEMA runjoin CASCADE;
RESET ALL;
