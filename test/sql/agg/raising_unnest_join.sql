-- A row of a LATERAL unnest or an EXISTS whose read of a column raised, beside an outer join that reads the column, and the conditions of a join that may raise
-- requires: build col
SET client_min_messages = warning;
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET max_parallel_workers_per_gather = 0;
CREATE SCHEMA runjoin;
SET search_path = runjoin, public;
\ir test/common/sql/agg/base.sql
CREATE FUNCTION check_query(name text, q text) RETURNS TABLE (label text, scan bool, same bool, outcome text) LANGUAGE plpgsql AS $$
DECLARE old bool := current_setting('server_version_num')::int < 180000;
  j jsonb; s bool; r_off text; r_on text;
BEGIN
  IF NOT old THEN
    RETURN QUERY SELECT name, runs_in_scan(q), outcome(q, false) = outcome(q, true), left(outcome(q, true), 90);
    RETURN;
  END IF;
  PERFORM set_config('sift.enable_agg', 'on', true), set_config('sift.agg_force', 'on', true);
  EXECUTE 'EXPLAIN (FORMAT JSON) ' || q INTO j;
  s := EXISTS (SELECT FROM jsonb_path_query(j, 'lax $.**."Custom Plan Provider"') p
    WHERE p #>> '{}' ~ '^Sift (Aggregate|Ordered Scan|Streaming Aggregate|Two-Level Aggregate|Top-N|Window|Distinct On|Join Key Aggregate|Scope Scan|Scope Summary)$');
  PERFORM set_config('sift.agg_force', 'off', true);
  r_off := runq(q, false);
  PERFORM set_config('sift.agg_force', 'on', true);
  r_on := runq(q, true);
  PERFORM set_config('sift.agg_force', 'off', true);
  RETURN QUERY SELECT name, s, r_off = r_on, left(CASE WHEN r_on = '[]' THEN 'no rows' WHEN r_on LIKE 'ERR %' THEN substr(r_on, 5) ELSE r_on END, 90);
END $$;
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
SET sift.test_create_format1 = off;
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
SET sift.test_create_format1 = off;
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
SET sift.test_create_format1 = off;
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
SET sift.test_create_format1 = off;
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
SET sift.test_create_format1 = off;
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
SET sift.test_create_format1 = off;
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
SET sift.test_create_format1 = off;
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
SET sift.test_create_format1 = off;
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
