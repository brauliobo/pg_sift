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

-- A lateral relation joined above a RIGHT or FULL join runs after it, on the rows of no fact row too; joined under it, its function runs first
CREATE TABLE dims_rj AS SELECT * FROM dims UNION ALL SELECT 41, 'k9', 3;
CREATE TABLE facts_rj (LIKE facts_fn);
INSERT INTO facts_rj SELECT * FROM facts_fn WHERE id <= 300;
INSERT INTO facts_rj VALUES (90014, 5, '{"main": 1, "x": "bad", "b": 2}', '[{"kind": "x"}]', '{}'), (90013, 999, '{"main": 1, "x": "bad", "b": 2}', '7', '{}');
CREATE INDEX facts_rj_col ON facts_rj USING sift_col (id, dim_id, metrics, items, tags) WITH (paths = 'metrics.* float8, items[]{kind text}');
CREATE TABLE facts_rj1 (LIKE facts_rj);
INSERT INTO facts_rj1 SELECT * FROM facts_rj;
SET sift.test_create_format1 = on;
CREATE INDEX facts_rj1_col ON facts_rj1 USING sift_col (id, dim_id, metrics, items, tags) WITH (paths = 'metrics.* float8, items[]{kind text}');
RESET sift.test_create_format1;
VACUUM (FREEZE, ANALYZE) dims_rj, facts_rj, facts_rj1;
SELECT c.* FROM unnest(ARRAY['facts_rj', 'facts_rj1']) t, check_query(t || ': RIGHT JOIN, lateral above, unmatched raising row', format($q$
 SELECT x ->> 'kind' AS k, d.kind, count(*) FROM %s f RIGHT JOIN dims_rj d ON d.id = f.dim_id CROSS JOIN LATERAL jsonb_array_elements(f.items) x GROUP BY 1, 2 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['facts_rj', 'facts_rj1']) t, check_query(t || ': RIGHT JOIN on a condition, lateral above', format($q$
 SELECT x ->> 'kind' AS k, d.kind, count(*) FROM %s f RIGHT JOIN dims_rj d ON d.score > f.id CROSS JOIN LATERAL jsonb_array_elements(f.items) x GROUP BY 1, 2 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['facts_rj', 'facts_rj1']) t, check_query(t || ': RIGHT JOIN, left lateral above', format($q$
 SELECT x ->> 'kind' AS k, d.kind, count(*) FROM %s f RIGHT JOIN dims_rj d ON d.id = f.dim_id LEFT JOIN LATERAL jsonb_array_elements(f.items) x ON true GROUP BY 1, 2 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['facts_rj', 'facts_rj1']) t, check_query(t || ': FULL JOIN, lateral above, WHERE', format($q$
 SELECT x ->> 'kind' AS k, d.kind, count(*) FROM %s f FULL JOIN dims_rj d ON d.id = f.dim_id CROSS JOIN LATERAL jsonb_array_elements(f.items) x
 WHERE f.id IS NULL OR d.score > f.id GROUP BY 1, 2 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['facts_rj', 'facts_rj1']) t, check_query(t || ': FULL JOIN, lateral above, raising ON cast', format($q$
 SELECT x ->> 'kind' AS k, d.kind, count(*) FROM %s f FULL JOIN dims_rj d ON d.id = f.dim_id AND d.score < (f.metrics -> 'x')::float8
 CROSS JOIN LATERAL jsonb_array_elements(f.items) x GROUP BY 1, 2 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['facts_rj', 'facts_rj1']) t, check_query(t || ': RIGHT JOIN, lateral under, the function first', format($q$
 SELECT x ->> 'kind' AS k, d.kind, count(*) FROM %s f CROSS JOIN LATERAL jsonb_array_elements(f.items) x RIGHT JOIN dims_rj d ON d.id = f.dim_id GROUP BY 1, 2 $q$, t)) c;

-- A pair reaches the key of a dimension once the conditions of the joins before it passed: a row they drop raises nothing, a cast they read raises first
CREATE TABLE dims_k (kind text PRIMARY KEY, name text);
INSERT INTO dims_k VALUES ('x', 'X'), ('y', 'Y'), ('z', 'Z');
ANALYZE dims_k;
SELECT c.* FROM unnest(ARRAY['facts_fn', 'facts_fn1']) t, check_query(t || ': condition of a dimension drops the row, element key after', format($q$
 SELECT d1.kind, d2.name, count(*) FROM %s f JOIN dims d1 ON d1.id = f.dim_id AND d1.score > f.id CROSS JOIN LATERAL jsonb_array_elements(f.items) x
 LEFT JOIN dims_k d2 ON d2.kind = x ->> 'kind' WHERE f.id < 10 OR f.id = 90012 GROUP BY 1, 2 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['facts_fn', 'facts_fn1']) t, check_query(t || ': cast of a dimension raises before the element key after', format($q$
 SELECT d1.kind, d2.name, count(*) FROM %s f JOIN dims d1 ON d1.id = f.dim_id AND d1.score < (f.metrics -> 'x')::float8 CROSS JOIN LATERAL jsonb_array_elements(f.items) x
 LEFT JOIN dims_k d2 ON d2.kind = x ->> 'kind' WHERE f.id < 10 OR f.id = 90012 GROUP BY 1, 2 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['facts_fn', 'facts_fn1']) t, check_query(t || ': condition of a dimension drops the row, ->> int key after', format($q$
 SELECT d1.kind, d2.name, count(*) FROM %s f JOIN dims d1 ON d1.id = f.dim_id AND d1.score > f.id LEFT JOIN dims2 d2 ON d2.id = (f.metrics ->> 'b')::int
 WHERE f.id < 10 OR f.id = 90012 GROUP BY 1, 2 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['facts_fn', 'facts_fn1']) t, check_query(t || ': condition of a dimension drops the row, -> bigint key after', format($q$
 SELECT d1.kind, d2.name, count(*) FROM %s f JOIN dims d1 ON d1.id = f.dim_id AND d1.score > f.id LEFT JOIN dims2 d2 ON d2.id = (f.metrics -> 'b')::bigint
 WHERE f.id < 10 OR f.id = 90012 GROUP BY 1, 2 $q$, t)) c;

-- The conditions of the WHERE that read no element are tested before the function, those that read it after
SELECT c.* FROM unnest(ARRAY['facts_fn', 'facts_fn1']) t, check_query(t || ': WHERE, element equality then a dropping condition', format($q$
 SELECT d.kind, count(*) FROM %s f JOIN dims d ON d.id = f.dim_id CROSS JOIN LATERAL jsonb_array_elements(f.items) x
 WHERE (f.id < 10 OR f.id = 90012) AND d.kind = x ->> 'kind' AND d.score > f.id GROUP BY 1 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['facts_fn', 'facts_fn1']) t, check_query(t || ': WHERE, element inequality then a dropping condition', format($q$
 SELECT d.kind, count(*) FROM %s f JOIN dims d ON d.id = f.dim_id CROSS JOIN LATERAL jsonb_array_elements(f.items) x
 WHERE (f.id < 10 OR f.id = 90012) AND d.kind <> x ->> 'kind' AND d.score > f.id GROUP BY 1 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['facts_fn', 'facts_fn1']) t, check_query(t || ': WHERE, element equality then a cast', format($q$
 SELECT d.kind, count(*) FROM %s f JOIN dims d ON d.id = f.dim_id CROSS JOIN LATERAL jsonb_array_elements(f.items) x
 WHERE (f.id < 10 OR f.id = 90012) AND d.kind = x ->> 'kind' AND d.score < (f.metrics -> 'x')::float8 GROUP BY 1 $q$, t)) c;

-- An EXISTS of a FILTER clause runs for the pairs that reach the groups, after the join, the WHERE and the keys of the groups
SELECT c.* FROM unnest(ARRAY['facts_fn', 'facts_fn1']) t, check_query(t || ': FILTER EXISTS, inner join condition drops the row', format($q$
 SELECT d.kind, count(*) FILTER (WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE x ->> 'kind' = 'x')) AS n
 FROM %s f JOIN dims d ON d.id = f.dim_id AND d.score > f.id WHERE f.id < 72 OR f.id = 90012 GROUP BY 1 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['facts_fn', 'facts_fn1']) t, check_query(t || ': FILTER EXISTS, WHERE drops the row', format($q$
 SELECT d.kind, count(*) FILTER (WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE x ->> 'kind' = 'x')) AS n
 FROM %s f LEFT JOIN dims d ON d.id = f.dim_id WHERE (f.id < 72 OR f.id = 90012) AND (d.score IS NULL OR d.score > f.id) GROUP BY 1 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['facts_rj', 'facts_rj1']) t, check_query(t || ': FILTER EXISTS, RIGHT JOIN drops the row', format($q$
 SELECT d.kind, count(*) FILTER (WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE x ->> 'kind' = 'x')) AS n
 FROM %s f RIGHT JOIN dims_rj d ON d.id = f.dim_id GROUP BY 1 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['facts_fn', 'facts_fn1']) t, check_query(t || ': FILTER EXISTS, ON cast raises first', format($q$
 SELECT d.kind, count(*) FILTER (WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE x ->> 'kind' = 'x')) AS n
 FROM %s f LEFT JOIN dims d ON d.id = f.dim_id AND d.score < (f.metrics -> 'x')::float8 WHERE f.id < 72 OR f.id = 90012 GROUP BY 1 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['facts_fn', 'facts_fn1']) t, check_query(t || ': FILTER EXISTS, WHERE cast raises first', format($q$
 SELECT d.kind, count(*) FILTER (WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE x ->> 'kind' = 'x')) AS n
 FROM %s f LEFT JOIN dims d ON d.id = f.dim_id WHERE (f.id < 72 OR f.id = 90012) AND (d.score < (f.metrics -> 'x')::float8 OR f.id < 0) GROUP BY 1 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['facts_fn', 'facts_fn1']) t, check_query(t || ': FILTER EXISTS, cast of the groups raises first', format($q$
 SELECT (f.metrics -> 'x')::float8 AS g, count(*) FILTER (WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE x ->> 'kind' = 'x')) AS n
 FROM %s f LEFT JOIN dims d ON d.id = f.dim_id WHERE f.id < 72 OR f.id = 90012 GROUP BY 1 $q$, t)) c;

-- A row Top-N whose join key may raise reads every row PostgreSQL computes it for: its bound leaves no granule out
CREATE TABLE facts_tn (LIKE facts_fn);
INSERT INTO facts_tn SELECT i, 1 + i % 40, jsonb_build_object('main', i % 9 + 1, 'x', i % 7, 'b', i % 20 + 1), '[]', '{}' FROM generate_series(1, 20000) i;
INSERT INTO facts_tn VALUES (90012, 5, '{"main": 1, "x": "bad", "b": "bad"}', '[]', '{}');
CREATE INDEX facts_tn_col ON facts_tn USING sift_col (id, dim_id, metrics, items, tags) WITH (paths = 'metrics.* float8, items[]{kind text}');
VACUUM (FREEZE, ANALYZE) facts_tn;
SELECT * FROM check_query('Top-N, LEFT JOIN keyed on -> bigint cast', $q$
 SELECT f.id, d2.name FROM facts_tn f LEFT JOIN dims2 d2 ON d2.id = (f.metrics -> 'b')::bigint WHERE f.id <= 15000 OR f.id = 90012 ORDER BY f.id LIMIT 5 $q$);
SELECT * FROM check_query('Top-N, JOIN keyed on -> bigint cast', $q$
 SELECT f.id, d2.name FROM facts_tn f JOIN dims2 d2 ON d2.id = (f.metrics -> 'b')::bigint WHERE f.id <= 15000 OR f.id = 90012 ORDER BY f.id LIMIT 5 $q$);
SELECT * FROM check_query('Top-N, LEFT JOIN keyed on ->> int cast', $q$
 SELECT f.id, d2.name FROM facts_tn f LEFT JOIN dims2 d2 ON d2.id = (f.metrics ->> 'b')::int WHERE f.id <= 15000 OR f.id = 90012 ORDER BY f.id LIMIT 5 $q$);
SELECT * FROM check_query('Top-N, JOIN keyed on ->> int cast', $q$
 SELECT f.id, d2.name FROM facts_tn f JOIN dims2 d2 ON d2.id = (f.metrics ->> 'b')::int WHERE f.id <= 15000 OR f.id = 90012 ORDER BY f.id LIMIT 5 $q$);
SELECT * FROM check_query('Top-N, LEFT JOIN keyed on a column', $q$
 SELECT f.id, d.kind FROM facts_tn f LEFT JOIN dims d ON d.id = f.dim_id WHERE f.id <= 15000 OR f.id = 90012 ORDER BY f.id LIMIT 5 $q$);

-- The order PostgreSQL joins in is its own: a shape where a raising expression and a join that drops rows may run in either order stays on PostgreSQL, the others match it
CREATE TABLE p3 (LIKE facts_fn);
INSERT INTO p3 SELECT * FROM facts_fn WHERE id <= 300;
CREATE TABLE p3r (LIKE facts_fn);
INSERT INTO p3r SELECT * FROM p3;
INSERT INTO p3r VALUES (90012, 5, '{"main": 1, "x": "bad", "b": "bad"}', '7', '{}'), (90013, 999, '{"main": 1, "x": "bad", "b": "bad_2"}', '7', '{}');
CREATE TABLE p31 (LIKE p3);
INSERT INTO p31 SELECT * FROM p3;
CREATE TABLE p3r1 (LIKE p3r);
INSERT INTO p3r1 SELECT * FROM p3r;
CREATE TABLE dims_f (id int PRIMARY KEY, tag text);
INSERT INTO dims_f SELECT g, 'f' || g % 4 FROM generate_series(1, 300) g UNION ALL SELECT 90013, 'fy';
CREATE TABLE facts_tn1 (LIKE facts_tn);
INSERT INTO facts_tn1 SELECT * FROM facts_tn;
CREATE INDEX ON p3 USING sift_col (id, dim_id, metrics, items, tags) WITH (paths = 'metrics.* float8, items[]{kind text}');
CREATE INDEX ON p3r USING sift_col (id, dim_id, metrics, items, tags) WITH (paths = 'metrics.* float8, items[]{kind text}');
SET sift.test_create_format1 = on;
CREATE INDEX ON p31 USING sift_col (id, dim_id, metrics, items, tags) WITH (paths = 'metrics.* float8, items[]{kind text}');
CREATE INDEX ON p3r1 USING sift_col (id, dim_id, metrics, items, tags) WITH (paths = 'metrics.* float8, items[]{kind text}');
CREATE INDEX ON facts_tn1 USING sift_col (id, dim_id, metrics, items, tags) WITH (paths = 'metrics.* float8, items[]{kind text}');
RESET sift.test_create_format1;
VACUUM (FREEZE, ANALYZE) p3, p3r, p31, p3r1, facts_tn1, dims_f;
SELECT c.* FROM unnest(ARRAY['p3', 'p31']) t, check_query(t || ': RIGHT JOIN, WHERE EXISTS of an unnest drops the rows of no fact row', format($q$
 SELECT d.kind, count(*) FROM %s f RIGHT JOIN dims_rj d ON d.id = f.dim_id WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE x ->> 'kind' = 'x')
 GROUP BY 1 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['p3r', 'p3r1']) t, check_query(t || ': RIGHT JOIN, WHERE EXISTS, unmatched raising row', format($q$
 SELECT d.kind, count(*) FROM %s f RIGHT JOIN dims_rj d ON d.id = f.dim_id AND d.score > f.id
 WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE x ->> 'kind' = 'x') GROUP BY 1 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['p3r', 'p3r1']) t, check_query(t || ': lateral, inner join drops the row, RIGHT JOIN after', format($q$
 SELECT x ->> 'kind' AS k, d2.kind, count(*) FROM %s f CROSS JOIN LATERAL jsonb_array_elements(f.items) x JOIN dims d1 ON d1.id = f.dim_id AND d1.score > f.id
 RIGHT JOIN dims_rj d2 ON d2.id = f.dim_id GROUP BY 1, 2 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['p3r', 'p3r1']) t, check_query(t || ': two inner joins, raising key of the second', format($q$
 SELECT d1.kind, d2.name, count(*) FROM %s f JOIN dims_rj d1 ON d1.id = f.dim_id JOIN dims2 d2 ON d2.id = (f.metrics ->> 'b')::bigint
 WHERE f.id < 300 OR f.id = 90013 GROUP BY 1, 2 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['p3r', 'p3r1']) t, check_query(t || ': WHERE of the row and the element, computed key drops the row', format($q$
 SELECT d0.kind, count(*) FROM %s f JOIN dims d0 ON d0.id = f.dim_id + 0::bigint CROSS JOIN LATERAL jsonb_array_elements(f.items) x
 WHERE length(x ->> 'kind') <> f.dim_id AND f.id <> 90012 GROUP BY 1 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['p3r', 'p3r1']) t, check_query(t || ': WHERE of a dimension and the element, computed key of the next drops the row', format($q$
 SELECT d1.tag, count(*) FROM %s f JOIN dims_f d1 ON d1.id = f.id CROSS JOIN LATERAL jsonb_array_elements(f.items) x JOIN dims d2 ON d2.id = f.dim_id + 0::bigint
 WHERE d1.tag <> x ->> 'kind' AND f.id <> 90012 GROUP BY 1 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['p3r', 'p3r1']) t, check_query(t || ': EXISTS reads a dimension, two inner joins', format($q$
 SELECT d1.kind, count(*) FROM %s f JOIN dims d1 ON d1.id = f.dim_id JOIN dims_f d2 ON d2.id = f.id
 WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE d1.kind <> x ->> 'kind') AND f.id <> 90013 GROUP BY 1 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['p3r', 'p3r1']) t, check_query(t || ': FILTER, false condition before the EXISTS', format($q$
 SELECT d1.kind, count(*) FILTER (WHERE d1.score > f.id AND EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE x ->> 'kind' = 'x')) AS n
 FROM %s f JOIN dims d1 ON d1.id = f.dim_id GROUP BY 1 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['p3r', 'p3r1']) t, check_query(t || ': FILTER, false condition before the EXISTS, one table', format($q$
 SELECT count(*) FILTER (WHERE id < 100 AND EXISTS (SELECT 1 FROM jsonb_array_elements(items) x WHERE x ->> 'kind' = 'x')) AS n FROM %s $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['p3r', 'p3r1']) t, check_query(t || ': FILTER EXISTS before a raising argument', format($q$
 SELECT count(*) FILTER (WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(items) x WHERE x ->> 'kind' = 'x')) AS n, sum((metrics -> 'x')::float8) AS s
 FROM %s WHERE id < 300 OR id = 90012 $q$, t)) c;
SELECT c.* FROM unnest(ARRAY['p3r', 'p3r1']) t, check_query(t || ': FILTER EXISTS, raising group of a dimension', format($q$
 SELECT d1.score + 100.0 / (f.id - 90012) AS g, count(*) FILTER (WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE x ->> 'kind' = 'x')) AS n
 FROM %s f JOIN dims d1 ON d1.id = f.dim_id WHERE f.id < 300 OR f.id = 90012 GROUP BY 1 $q$, t)) c;

-- A row Top-N computes the output, the sort keys and the WHERE of every row PostgreSQL reads: one that may raise leaves no granule out
SELECT c.* FROM unnest(ARRAY['facts_tn', 'facts_tn1']) t, (VALUES
 ('raising output', 'SELECT f.id, 100 / (f.id - 90012) AS q, d.kind FROM %s f LEFT JOIN dims d ON d.id = f.dim_id ORDER BY f.id LIMIT 5'),
 ('raising cast output', $q$SELECT f.id, (f.metrics -> 'x')::float8 AS q, d.kind FROM %s f LEFT JOIN dims d ON d.id = f.dim_id ORDER BY f.id LIMIT 5$q$),
 ('raising output of a dimension', 'SELECT f.id, 100.0 / (d.score + f.id - 90018) AS q FROM %s f LEFT JOIN dims d ON d.id = f.dim_id ORDER BY f.id LIMIT 5'),
 ('raising second sort key', 'SELECT f.id, d.kind FROM %s f LEFT JOIN dims d ON d.id = f.dim_id ORDER BY f.id, 100.0 / (d.score + f.id - 90018) LIMIT 5'),
 ('raising cast second sort key', $q$SELECT f.id, d.kind FROM %s f LEFT JOIN dims d ON d.id = f.dim_id ORDER BY f.id, (f.metrics -> 'x')::float8 LIMIT 5$q$),
 ('quiet output', $q$SELECT f.id, f.metrics -> 'x' AS q, d.kind FROM %s f LEFT JOIN dims d ON d.id = f.dim_id ORDER BY f.id LIMIT 5$q$),
 ('one table, raising cast output', $q$SELECT id, (metrics -> 'b')::bigint AS b FROM %s ORDER BY id LIMIT 5$q$),
 ('one table, quiet output', $q$SELECT id, metrics ->> 'b' AS b FROM %s ORDER BY id LIMIT 5$q$)) v(name, q),
 check_query(t || ': Top-N, ' || v.name, format(v.q, t)) c;
SELECT c.* FROM unnest(ARRAY['facts_tn', 'facts_tn1']) t, (VALUES
 ('outer WHERE drops raising row', $q$SELECT f.id, d.kind FROM %s f LEFT JOIN dims d ON d.id = f.dim_id WHERE d.kind = 'k1' ORDER BY f.id, (f.metrics -> 'x')::float8 LIMIT 5$q$),
 ('outer OR WHERE drops raising row', $q$SELECT f.id, d.kind FROM %s f LEFT JOIN dims d ON d.id = f.dim_id WHERE d.kind IS NULL OR d.kind = 'k1' ORDER BY f.id, (f.metrics -> 'x')::float8 LIMIT 5$q$),
 ('raising cast then raising dim key', $q$SELECT f.id, d.kind FROM %s f LEFT JOIN dims d ON d.id = f.dim_id ORDER BY (f.metrics -> 'x')::float8, 100.0 / (d.id - 5) LIMIT 5$q$),
 ('raising dim key then raising cast', $q$SELECT f.id, d.kind FROM %s f LEFT JOIN dims d ON d.id = f.dim_id ORDER BY 100.0 / (d.id - 5), (f.metrics -> 'x')::float8 LIMIT 5$q$)) v(name, q),
 check_query(t || ': ' || v.name, format(v.q, t)) c;
SELECT c.label, c.same FROM unnest(ARRAY['facts_tn', 'facts_tn1']) t,
 check_query(t || ': FILTER excludes raising row',
  format($q$SELECT d.kind, sum((f.metrics -> 'x')::float8) FILTER (WHERE f.id < 300) FROM %s f LEFT JOIN dims d ON d.id = f.dim_id GROUP BY 1$q$, t)) c;

-- The arms of a FILTER after an EXISTS over the same unnest, which raised for the row first, and conditions that cannot raise: the scan keeps them; another unnest, or a condition of
-- its own that may raise, keeps the normal plan, as a CASE whose EXISTS is not its first WHEN, a raising aggregate of the HAVING, and a raising key of a dimension; an ON clause
-- PostgreSQL proved true by a constant of the WHERE raises nothing
SELECT c.* FROM unnest(ARRAY['p3r', 'p3r1']) t, (VALUES
 ('FILTER, EXISTS AND NOT EXISTS of one unnest', $q$SELECT count(*) FILTER (WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(items) x WHERE x ->> 'kind' = 'x')
   AND NOT EXISTS (SELECT 1 FROM jsonb_array_elements(items) x WHERE x ->> 'kind' = 'w')) AS n FROM %s WHERE id < 300$q$),
 ('FILTER, EXISTS OR EXISTS of one unnest, raising row', $q$SELECT count(*) FILTER (WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(items) x WHERE x ->> 'kind' = 'x')
   OR EXISTS (SELECT 1 FROM jsonb_array_elements(items) x WHERE x ->> 'kind' = 'y')) AS n FROM %s WHERE id < 300 OR id = 90012$q$),
 ('FILTER, EXISTS of another unnest after one', $q$SELECT count(*) FILTER (WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(items) x WHERE x ->> 'kind' = 'x')
   AND EXISTS (SELECT 1 FROM jsonb_array_elements(metrics -> 'main') x)) AS n FROM %s WHERE id < 300$q$),
 ('FILTER, raising condition of the second EXISTS', $q$SELECT count(*) FILTER (WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(items) x WHERE x ->> 'kind' = 'x')
   AND EXISTS (SELECT 1 FROM jsonb_array_elements(items) x WHERE (x ->> 'kind')::int > 0)) AS n FROM %s WHERE id < 300$q$),
 ('CASE, EXISTS of the second WHEN', $q$SELECT count(CASE WHEN id > 90011 THEN 1 WHEN EXISTS (SELECT 1 FROM jsonb_array_elements(items) x WHERE x ->> 'kind' = 'x') THEN 1 END) AS n FROM %s$q$),
 ('CASE, EXISTS of the ELSE', $q$SELECT count(CASE WHEN id > 90011 THEN 1 ELSE CASE WHEN EXISTS (SELECT 1 FROM jsonb_array_elements(items) x WHERE x ->> 'kind' = 'x') THEN 1 END END) AS n
   FROM %s$q$),
 ('HAVING, raising FILTER beside a FILTER EXISTS', $q$SELECT dim_id FROM %s GROUP BY dim_id HAVING count(*) FILTER (WHERE 100 / (id - 90012) > 0) >= 0
   AND count(*) FILTER (WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(items) x WHERE x ->> 'kind' = 'x')) >= 0$q$),
 ('RIGHT JOIN keyed on a cast beside an inner join that drops the row', $q$SELECT d1.kind, d2.name, count(*) FROM %s f JOIN dims d1 ON d1.id = f.dim_id AND d1.score > f.id
   RIGHT JOIN dims2 d2 ON d2.id = (f.metrics ->> 'x')::int GROUP BY 1, 2$q$),
 ('two LEFT JOINs keyed on raising expressions', $q$SELECT a.name, b.name AS bn, count(*) FROM %s f LEFT JOIN dims2 a ON a.id = (f.metrics ->> 'x')::int
   LEFT JOIN dims2 b ON b.id = 100 / (f.id - 90012) GROUP BY 1, 2$q$),
 ('raising key of a dimension, no fact row', 'SELECT d1.kind, count(*) FROM %s f JOIN dims d1 ON 100 / (d1.id - 5) = f.dim_id WHERE f.id < 0 GROUP BY 1'),
 ('WHERE EXISTS beside an inner join PostgreSQL may run first', $q$SELECT d.kind, count(*) FROM %s f JOIN dims d ON d.id = f.dim_id
   WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE x ->> 'kind' = 'x') AND d.kind = 'k1' GROUP BY 1$q$),
 ('WHERE NOT EXISTS beside an inner join PostgreSQL may run first', $q$SELECT d.kind, count(*) FROM %s f JOIN dims d ON d.id = f.dim_id
   WHERE NOT EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE x ->> 'kind' = 'x') AND d.kind = 'k1' GROUP BY 1$q$),
 ('LEFT JOIN of a UNION, a key the WHERE makes constant', $q$SELECT s.kind, count(*) FROM %s f LEFT JOIN (SELECT id, kind FROM dims WHERE id < 10 UNION SELECT id, kind FROM dims WHERE id > 30) s
   ON s.id = f.dim_id WHERE f.dim_id = 7 GROUP BY 1$q$),
 ('JOIN of a UNION, a key the WHERE makes constant', $q$SELECT s.kind, count(*) FROM %s f JOIN (SELECT id, kind FROM dims WHERE id < 10 UNION SELECT id, kind FROM dims WHERE id > 30) s
   ON s.id = f.dim_id WHERE f.dim_id = 7 GROUP BY 1$q$)) v(name, q),
 check_query(t || ': ' || v.name, format(v.q, t)) c;

-- A row Top-N: a key the WHERE bounds cannot overflow; with an OFFSET, PostgreSQL computes every output of the rows it skips, a costly one too
CREATE FUNCTION slow_div(x int) RETURNS int LANGUAGE plpgsql IMMUTABLE COST 1000 AS $$ BEGIN RETURN 100 / (x - 90012); END $$;
SELECT c.* FROM unnest(ARRAY['facts_tn', 'facts_tn1']) t, (VALUES
 ('Top-N, a key after a column the WHERE bounds', 'SELECT id, dim_id FROM %s WHERE id BETWEEN 1 AND 20000 ORDER BY dim_id, id * 2 DESC LIMIT 5'),
 ('Top-N, OFFSET past a raising costly output', 'SELECT id, slow_div(id) AS q FROM %s ORDER BY id DESC OFFSET 1 LIMIT 3'),
 ('Top-N, OFFSET past a raising output of many operators', $q$SELECT id, 100 / (id - 90012) + id * 2 + id * 3 + id * 4 + id * 5 + id * 6 + id * 7 + id * 8 + id * 9 + id * 10 + id * 11 AS q
   FROM %s ORDER BY id DESC OFFSET 1 LIMIT 3$q$)) v(name, q),
 check_query(t || ': ' || v.name, format(v.q, t)) c;

-- A row Top-N that may skip a row PostgreSQL computes: the row past the K-th that the Limit of WITH TIES reads, the rows of an OFFSET with an init plan's output, what a branch
-- (CASE, AND, COALESCE) computes for one row alone; a user's function named as a builtin bounds no column; a list of bigint keys bounds the column
CREATE FUNCTION int4eq(a int, b int) RETURNS bool LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN true; END $$;
CREATE OPERATOR === (FUNCTION = runjoin.int4eq, LEFTARG = int, RIGHTARG = int);
CREATE TABLE t_int8 (id bigint, b bigint);
INSERT INTO t_int8 SELECT i, i % 7 FROM generate_series(1, 20000) i;
CREATE TABLE t_int81 (LIKE t_int8);
INSERT INTO t_int81 SELECT * FROM t_int8;
CREATE INDEX ON t_int8 USING sift_col (id, b);
SET sift.test_create_format1 = on;
CREATE INDEX ON t_int81 USING sift_col (id, b);
RESET sift.test_create_format1;
VACUUM (FREEZE, ANALYZE) t_int8, t_int81;
SET application_name = 'abcd';
SELECT c.* FROM unnest(ARRAY['', '1']) t, (VALUES
 ('Top-N, WITH TIES, costly output of the row past the K-th', 'SELECT id, slow_div(id) AS q FROM facts_tn%s WHERE id > 19990 ORDER BY id FETCH FIRST 10 ROWS WITH TIES'),
 ('Top-N, OFFSET, raising init plan output', 'SELECT id, (SELECT 100 / (count(*) - 40) FROM dims) AS q FROM facts_tn%s WHERE id = 1 ORDER BY id OFFSET 1 LIMIT 3'),
 ('Top-N, CASE of a raising init plan', 'SELECT id, CASE WHEN id = 90012 THEN (SELECT 100 / (count(*) - 40) FROM dims) ELSE 0 END AS q FROM facts_tn%s ORDER BY dim_id, id LIMIT 5'),
 ('Top-N, CASE of a raising hashed sub-plan', 'SELECT id, CASE WHEN id = 90012 THEN id IN (SELECT 100 / (id - 5) FROM dims) ELSE false END AS q FROM facts_tn%s ORDER BY dim_id, id LIMIT 5'),
 ('Top-N, AND of a raising constant division', $q$SELECT id, (id = 90012 AND 100 / (length(current_setting('application_name')) - 4) > 0) AS q FROM facts_tn%s ORDER BY dim_id, id LIMIT 5$q$),
 ('Top-N, COALESCE of a raising constant division', $q$SELECT id, COALESCE(NULLIF(id, 90012), 100 / (length(current_setting('application_name')) - 4)) AS q FROM facts_tn%s
   ORDER BY dim_id, id LIMIT 5$q$)) v(name, q),
 check_query('facts_tn' || t || ': ' || v.name, format(v.q, t)) c;
SELECT c.label, c.scan, c.same FROM unnest(ARRAY['', '1']) t, (VALUES
 ('ANY', 'd.id === ANY (ARRAY[5])'), ('one key', 'd.id === 5')) v(name, q),
 check_query('facts_tn' || t || ': a user operator named int4eq bounds no key of a dimension, ' || v.name,
  format('SELECT d.tag, count(*) FROM facts_tn%s f JOIN dims_f d ON d.id * 100000 = f.dim_id WHERE f.id < 0 AND %s GROUP BY 1', t, v.q)) c;
SELECT c.* FROM unnest(ARRAY['', '1']) t, (VALUES
 ('Top-N, bigint IN list', 'SELECT id, b + 1 AS q FROM t_int8%s WHERE b IN (1, 2, 3) ORDER BY id LIMIT 5'),
 ('Top-N, bigint ANY array', 'SELECT id, b + 1 AS q FROM t_int8%s WHERE id = ANY (ARRAY[1, 2, 3]::bigint[]) ORDER BY id LIMIT 5')) v(name, q),
 check_query('t_int8' || t || ': ' || v.name, format(v.q, t)) c;
RESET application_name;

-- A condition of the fact table that may raise, beside an inner join by a key of an index of it: PostgreSQL may scan the fact table by that index for the rows of the dimension
-- alone and never test the row that raises, so the normal plan stays; a condition the WHERE bounds (a list of keys, the length of a text) cannot raise and keeps the scan
CREATE TABLE facts_pk (id int PRIMARY KEY, v int, metrics jsonb, kind text);
INSERT INTO facts_pk SELECT i, i % 7 + 2, jsonb_build_object('x', i % 5), 'k' || i % 3 FROM generate_series(1, 20000) i;
INSERT INTO facts_pk VALUES (90012, 1, '{"x": "bad"}', 'k1');
CREATE TABLE facts_pk1 (LIKE facts_pk INCLUDING INDEXES);
INSERT INTO facts_pk1 SELECT * FROM facts_pk;
CREATE INDEX ON facts_pk USING sift_col (id, v, metrics, kind) WITH (paths = 'metrics.* float8');
SET sift.test_create_format1 = on;
CREATE INDEX ON facts_pk1 USING sift_col (id, v, metrics, kind) WITH (paths = 'metrics.* float8');
RESET sift.test_create_format1;
VACUUM (FREEZE, ANALYZE) facts_pk, facts_pk1;
SELECT c.* FROM unnest(ARRAY['facts_pk', 'facts_pk1']) t, (VALUES
 ('raising division of the fact table beside an inner join by its key', $q$SELECT d.tag, count(*) FROM %s f JOIN dims_f d ON d.id = f.id WHERE 100 / (f.v - 1) > 0 AND d.tag = 'f1' GROUP BY 1$q$),
 ('raising cast of the fact table beside an inner join by its key', $q$SELECT d.tag, count(*) FROM %s f JOIN dims_f d ON d.id = f.id WHERE (f.metrics ->> 'x')::int >= 0 AND d.tag = 'f1' GROUP BY 1$q$),
 ('bounded sum of the fact table beside an inner join by its key', $q$SELECT d.tag, count(*) FROM %s f JOIN dims_f d ON d.id = f.id WHERE f.id IN (1, 5, 9, 13, 90012)
   AND (f.id + length(f.kind)) %% 3 <> 1 AND d.tag = 'f1' GROUP BY 1$q$)) v(name, q),
 check_query(t || ': ' || v.name, format(v.q, t)) c;

-- The same beside a dimension of one row, where the only index of the fact table is its sift_col index: PostgreSQL scans that index for the key of the row (Index Cond) and never
-- tests the row whose division by zero a scan of the whole table raises
CREATE TABLE facts_one_key (k int, v int);
INSERT INTO facts_one_key SELECT i, i % 7 + 2 FROM generate_series(1, 50000) i;
INSERT INTO facts_one_key VALUES (200000, 1);
CREATE INDEX facts_one_key_col ON facts_one_key USING sift_col (k, v);
CREATE TABLE one_dim (id int, tag text);
INSERT INTO one_dim VALUES (7, 'a');
VACUUM (FREEZE, ANALYZE) facts_one_key, one_dim;
EXPLAIN (COSTS OFF) SELECT d.tag, count(*) FROM facts_one_key f JOIN one_dim d ON f.k = d.id WHERE 100 / (f.v - 1) > 0 GROUP BY 1;
SELECT * FROM check_query('raising division beside a one-row dimension probed by the sift_col index', $q$
 SELECT d.tag, count(*) FROM facts_one_key f JOIN one_dim d ON f.k = d.id WHERE 100 / (f.v - 1) > 0 GROUP BY 1 $q$);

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
RESET sift.test_create_format1;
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
RESET sift.test_create_format1;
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
RESET sift.test_create_format1;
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
RESET sift.test_create_format1;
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
RESET sift.test_create_format1;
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

-- A CROSS JOIN LATERAL drops empty/filtered arrays before probing pre-lateral dimensions or conditions, whereas PostgreSQL runs those joins and conditions first
CREATE TABLE facts_le (LIKE facts_fn);
INSERT INTO facts_le SELECT * FROM facts_fn WHERE id <= 300;
INSERT INTO facts_le VALUES
  (91001, 5, '{"main": "bad", "x": "bad", "b": 1}', '[]', '{}'),
  (91002, 5, '{"main": "bad", "x": "bad", "b": 1}', '[{"kind": "x"}]', '{}'),
  (91003, 5, '{"main": "bad", "x": 1, "b": 1}', '7', '{}');
CREATE TABLE facts_le1 (LIKE facts_le);
INSERT INTO facts_le1 SELECT * FROM facts_le;
CREATE INDEX ON facts_le USING sift_col (id, dim_id, metrics, items, tags) WITH (paths = 'metrics.* float8, items[]{kind text}');
SET sift.test_create_format1 = on;
CREATE INDEX ON facts_le1 USING sift_col (id, dim_id, metrics, items, tags) WITH (paths = 'metrics.* float8, items[]{kind text}');
RESET sift.test_create_format1;
VACUUM (FREEZE, ANALYZE) facts_le, facts_le1;
SELECT c.* FROM unnest(ARRAY['facts_le', 'facts_le1']) t, (VALUES
 ('empty array, matched JOIN, ON cast raises',
  $q$SELECT x ->> 'kind' AS k, d.kind, count(*) FROM %s f JOIN dims d ON d.id = f.dim_id AND d.score < (f.metrics -> 'x')::float8
    CROSS JOIN LATERAL jsonb_array_elements(f.items) x WHERE f.id < 10 OR f.id = 91001 GROUP BY 1, 2$q$),
 ('empty array, matched LEFT JOIN, ON cast raises',
  $q$SELECT x ->> 'kind' AS k, d.kind, count(*) FROM %s f LEFT JOIN dims d ON d.id = f.dim_id AND d.score < (f.metrics -> 'x')::float8
    CROSS JOIN LATERAL jsonb_array_elements(f.items) x WHERE f.id < 10 OR f.id = 91001 GROUP BY 1, 2$q$),
 ('elem qual drops elements, ON cast raises',
  $q$SELECT x ->> 'kind' AS k, d.kind, count(*) FROM %s f JOIN dims d ON d.id = f.dim_id AND d.score < (f.metrics -> 'x')::float8
    CROSS JOIN LATERAL jsonb_array_elements(f.items) x WHERE (f.id < 10 OR f.id = 91002) AND x ->> 'kind' = 'z' GROUP BY 1, 2$q$),
 ('empty array, JOIN, element equality then cast',
  $q$SELECT d.kind, count(*) FROM %s f JOIN dims d ON d.id = f.dim_id CROSS JOIN LATERAL jsonb_array_elements(f.items) x
    WHERE (f.id < 10 OR f.id = 91001) AND d.kind = x ->> 'kind' AND d.score < (f.metrics -> 'x')::float8 GROUP BY 1$q$),
 ('empty array, d1 ON cast raises before d2 element key',
  $q$SELECT d1.kind, d2.name, count(*) FROM %s f JOIN dims d1 ON d1.id = f.dim_id AND d1.score < (f.metrics -> 'x')::float8
    CROSS JOIN LATERAL jsonb_array_elements(f.items) x LEFT JOIN dims_k d2 ON d2.kind = x ->> 'kind' WHERE f.id < 10 OR f.id = 91001 GROUP BY 1, 2$q$),
 ('empty array, WHERE cheaper condition true before cast',
  $q$SELECT x ->> 'kind' AS k, d.kind, count(*) FROM %s f LEFT JOIN dims d ON d.id = f.dim_id CROSS JOIN LATERAL jsonb_array_elements(f.items) x
    WHERE (f.id = 91001 OR f.id < 10) AND d.score > f.id - 91000 AND d.score < (f.metrics -> 'main')::float8 GROUP BY 1, 2$q$),
 ('empty array, JOIN ON div-by-zero',
  $q$SELECT x ->> 'kind' AS k, d.kind, count(*) FROM %s f JOIN dims d ON d.id = f.dim_id AND d.score < 100 / (f.id - 91001)
    CROSS JOIN LATERAL jsonb_array_elements(f.items) x WHERE f.id < 10 OR f.id = 91001 GROUP BY 1, 2$q$),
 ('empty array, LEFT JOIN ON div-by-zero',
  $q$SELECT x ->> 'kind' AS k, d.kind, count(*) FROM %s f LEFT JOIN dims d ON d.id = f.dim_id AND d.score < 100 / (f.id - 91001)
    CROSS JOIN LATERAL jsonb_array_elements(f.items) x WHERE f.id < 10 OR f.id = 91001 GROUP BY 1, 2$q$),
 ('empty array, lateral under FULL JOIN simplified to LEFT by WHERE',
  $q$SELECT x ->> 'kind' AS k, d.kind, count(*) FROM %s f CROSS JOIN LATERAL jsonb_array_elements(f.items) x
    FULL JOIN dims d ON d.id = f.dim_id AND d.score < (f.metrics -> 'x')::float8 WHERE f.id < 10 OR f.id = 91001 GROUP BY 1, 2$q$),
 ('LEFT LATERAL, empty array, JOIN ON div-by-zero',
  $q$SELECT x ->> 'kind' AS k, d.kind, count(*) FROM %s f JOIN dims d ON d.id = f.dim_id AND d.score < 100 / (f.id - 91001)
    LEFT JOIN LATERAL jsonb_array_elements(f.items) x ON true WHERE f.id < 10 OR f.id = 91001 GROUP BY 1, 2$q$),
 ('EXISTS referencing main LEFT JOIN dim, empty array, ON div-by-zero',
  $q$SELECT d.kind, count(*) FROM %s f LEFT JOIN dims d ON d.id = f.dim_id AND d.score < 100 / (f.id - 91001)
    WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE x ->> 'kind' = d.kind) AND (f.id < 10 OR f.id = 91001) GROUP BY 1$q$),
 ('EXISTS referencing main LEFT JOIN dim, non-array scalar, ON div-by-zero',
  $q$SELECT d.kind, count(*) FROM %s f LEFT JOIN dims d ON d.id = f.dim_id AND d.score < 100 / (f.id - 91003)
    WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE x ->> 'kind' = d.kind) AND (f.id < 10 OR f.id = 91003) GROUP BY 1$q$),
 ('EXISTS referencing main LEFT JOIN dim, empty array, ON cast raises',
  $q$SELECT d.kind, count(*) FROM %s f LEFT JOIN dims d ON d.id = f.dim_id AND d.score < (f.metrics -> 'x')::float8
    WHERE EXISTS (SELECT 1 FROM jsonb_array_elements(f.items) x WHERE x ->> 'kind' = d.kind) AND (f.id < 10 OR f.id = 91001) GROUP BY 1$q$),
 ('EXISTS unnest referencing main LEFT JOIN dim, empty array, ON div-by-zero',
  $q$SELECT d.kind, count(*) FROM %s f LEFT JOIN dims d ON d.id = f.dim_id AND d.score < 100 / (f.id - 91001)
    WHERE EXISTS (SELECT 1 FROM unnest(f.tags) u WHERE u::text = d.kind) AND (f.id < 10 OR f.id = 91001) GROUP BY 1$q$),
 ('LATERAL + non-lateral INNER JOIN on elem, empty array, div-by-zero',
  $q$SELECT d.kind, count(*) FROM %s f CROSS JOIN LATERAL jsonb_array_elements(f.items) x
    JOIN dims d ON d.kind = x ->> 'kind' AND (d.id < 0 OR d.score < 100 / (f.id - 91001))
    WHERE f.id < 10 OR f.id = 91001 GROUP BY 1$q$),
 ('LATERAL + non-lateral INNER JOIN on elem + chained LEFT JOIN, empty array, ON div-by-zero',
  $q$SELECT d2.kind, count(*) FROM %s f CROSS JOIN LATERAL jsonb_array_elements(f.items) x
    JOIN dims_k d1 ON d1.kind = x ->> 'kind'
    LEFT JOIN dims d2 ON d2.id = f.dim_id AND d2.kind <> d1.kind AND d2.score < 100 / (f.id - 91001)
    WHERE f.id < 10 OR f.id = 91001 GROUP BY 1$q$)) v(name, q),
 check_query(t || ': ' || v.name, format(v.q, t)) c;

-- Incomplete rollback of cross-table FILTER slots on retry, LEFT JOIN with cross-table ON and raising post-join jexprs, and GROUP BY order differing from SELECT targetlist order
CREATE TABLE jr_dim (id int PRIMARY KEY, kind text, b int, s text);
INSERT INTO jr_dim VALUES (1, 'k1', 5, 'x'), (2, 'k2', 3, 'bad'), (3, 'k1', 1, 'ok');
CREATE TABLE jr_f (id int, dim_id int, a int, v int, s text) USING sift_table;
CREATE TABLE jr_f_c (LIKE jr_f);
SET sift.test_create_format1 = on;
CREATE TABLE jr_f1 (LIKE jr_f) USING sift_table;
CREATE TABLE jr_f_c1 (LIKE jr_f);
RESET sift.test_create_format1;
DO $$
DECLARE t text;
BEGIN
  FOREACH t IN ARRAY ARRAY['jr_f', 'jr_f_c', 'jr_f1', 'jr_f_c1'] LOOP
    EXECUTE format($i$INSERT INTO %1$s VALUES (1, 1, 5, 1, '1'), (2, 2, 10, 10, '2'), (6, 3, 5, 5, '1'), (7, 3, 1, 1, '1');
      INSERT INTO %1$s SELECT i, 3, 10, 10, '1' FROM generate_series(8, 500) i$i$, t);
    IF t LIKE '%_c%' THEN
      PERFORM set_config('sift.test_create_format1', (t = 'jr_f_c1')::text, true);
      EXECUTE format('CREATE INDEX ON %s USING sift_col (id, dim_id, a, v, s)', t);
      PERFORM set_config('sift.test_create_format1', 'off', true);
    END IF;
  END LOOP;
END $$;
VACUUM (FREEZE, ANALYZE) jr_dim, jr_f, jr_f_c, jr_f1, jr_f_c1;
SELECT c.* FROM unnest(ARRAY['jr_f', 'jr_f_c', 'jr_f1', 'jr_f_c1']) t, (VALUES
 ('FILTER with raising post-join arg rollback',
  'SELECT d.kind, sum(1 + 0 / (f.a - d.b)) FILTER (WHERE f.a > d.b AND f.v > d.b) AS s1 FROM %s f JOIN jr_dim d ON f.dim_id = d.id WHERE f.id >= 6 GROUP BY d.kind'),
 ('LEFT JOIN with cross-table ON and two raising jexprs',
  'SELECT d.kind, sum(1 / (f.a - coalesce(d.b, 5))), sum((f.s || coalesce(d.s, ''3''))::int) FROM %s f LEFT JOIN jr_dim d ON f.dim_id = d.id AND f.v > d.b GROUP BY d.kind'),
 ('GROUP BY 2, 1 with two raising jexprs',
  'SELECT 1 / (f.a - d.b) AS x1, (f.s || d.s)::int AS x2, count(*) FROM %s f JOIN jr_dim d ON f.dim_id = d.id WHERE f.id <= 2 GROUP BY 2, 1'),
 ('GROUP BY 1, 2 with two raising jexprs',
  'SELECT 1 / (f.a - d.b) AS x1, (f.s || d.s)::int AS x2, count(*) FROM %s f JOIN jr_dim d ON f.dim_id = d.id WHERE f.id <= 2 GROUP BY 1, 2'),
 ('LEFT JOIN with cross-table ON and raising bit_and',
  'SELECT d.kind, bit_and(CASE WHEN f.id = 1 THEN (f.s || ''a'')::int ELSE 1 / (f.id - 2) END) FROM %s f LEFT JOIN jr_dim d ON f.dim_id = d.id AND f.v > d.b GROUP BY d.kind'),
 ('LEFT JOIN with cross-table ON and raising residual WHERE',
  'SELECT d.kind, count(*) FROM %s f LEFT JOIN jr_dim d ON f.dim_id = d.id AND f.v > d.b WHERE CASE WHEN f.id = 1 THEN (f.s || ''a'')::int ELSE 1 / (f.id - 2) END > coalesce(d.b, 0) - 10 GROUP BY d.kind'),
 ('LEFT JOIN with cross-table ON and 2nd dim raising probe key',
  'SELECT d.kind, d2.kind, count(*) FROM %s f LEFT JOIN jr_dim d ON f.dim_id = d.id AND f.v > d.b LEFT JOIN jr_dim d2 ON d2.id = CASE WHEN f.id = 1 THEN (f.s || ''a'')::int ELSE 1 / (f.id - 2) END + coalesce(d.b, 0) GROUP BY d.kind, d2.kind'),
 ('LEFT JOIN with cross-table ON and 2nd dim raising ON',
  'SELECT d.kind, d2.kind, count(*) FROM %s f LEFT JOIN jr_dim d ON f.dim_id = d.id AND f.v > d.b LEFT JOIN jr_dim d2 ON d2.id = f.dim_id AND d2.b > CASE WHEN f.id = 1 THEN (f.s || ''a'')::int ELSE 1 / (f.id - 2) END + coalesce(d.b, 0) GROUP BY d.kind, d2.kind')) v(name, q),
 check_query(t || ': ' || v.name, format(v.q, t)) c;

-- Snapshot rollback of elem and elem_names on native aggregate failure (stddev_pop with JSONB element FILTER)
CREATE TABLE jr_u (id int, a int, items jsonb);
INSERT INTO jr_u VALUES
  (1, 1, '[{"a": "va1", "b": "vb1"}, {"a": "va2", "b": "vb2"}]'),
  (2, 3, '[{"a": "va1", "b": "vb1"}, {"a": "va2", "b": "vb3"}]'),
  (3, 5, '[{"a": "va2", "b": "vb2"}]');
INSERT INTO jr_u SELECT i, i % 4, '[{"a": "va2", "b": "vb4"}]'::jsonb FROM generate_series(4, 300) i;
CREATE TABLE jr_u1 (LIKE jr_u);
INSERT INTO jr_u1 SELECT * FROM jr_u;
CREATE INDEX jr_u_col ON jr_u USING sift_col (id, a, items) WITH (paths = 'items[]{a text, b text}');
SET sift.test_create_format1 = on;
CREATE INDEX jr_u1_col ON jr_u1 USING sift_col (id, a, items) WITH (paths = 'items[]{a text, b text}');
RESET sift.test_create_format1;
VACUUM (FREEZE, ANALYZE) jr_u, jr_u1;
SELECT c.* FROM unnest(ARRAY['jr_u', 'jr_u1']) t, (VALUES
 ('stddev_pop with JSONB element FILTER then count and count distinct',
  $q$SELECT stddev_pop((f.a + 1)::float8) FILTER (WHERE e->>'a' = 'va1') AS sd1, count(e->>'b') AS cb, count(DISTINCT e->>'b') AS cdb
    FROM %s f CROSS JOIN LATERAL jsonb_array_elements(f.items) e$q$),
 ('stddev_pop with compound JSONB element FILTER fallback then count distinct',
  $q$SELECT stddev_pop((f.a + 1)::float8) FILTER (WHERE e->>'a' = 'va1' AND length(e->>'b') > 0) AS sd1, count(e->>'b') AS cb, count(DISTINCT e->>'b') AS cdb
    FROM %s f CROSS JOIN LATERAL jsonb_array_elements(f.items) e$q$)) v(name, q),
 check_query(t || ': ' || v.name, format(v.q, t)) c;

SET client_min_messages = warning;
DROP SCHEMA runjoin CASCADE;
RESET ALL;
