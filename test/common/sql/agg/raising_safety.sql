-- Shared by agg/raising_safety (Format 2) and agg/raising_safety_f1 (Format 1): what the planner proves of the errors a statement may raise, each statement with the scan off and on.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
CREATE SCHEMA rsafe;
SET search_path = rsafe, public;
\ir base.sql
CREATE FUNCTION check_query(name text, q text) RETURNS TABLE (label text, scan bool, same bool, outcome text) LANGUAGE sql AS $$
  SELECT name, runs_in_scan(q), outcome(q, false) = outcome(q, true), left(outcome(q, true), 90)
$$;
CREATE TABLE dims (id int PRIMARY KEY, kind text, score float8);
INSERT INTO dims SELECT g, 'k' || g % 3, g % 9 + 1 FROM generate_series(1, 40) g;
CREATE TABLE ndims AS SELECT * FROM dims;
CREATE TABLE spans (dim int, lo int, r int4range);
INSERT INTO spans SELECT g, g % 3, int4range(0, 30) FROM generate_series(1, 40) g;
CREATE TABLE facts (id int, dim_id int, d int, metrics jsonb, items jsonb);
INSERT INTO facts SELECT i, 1 + i % 40, i % 50, jsonb_build_object('main', i % 9 + 1, 'side', i % 5),
  CASE WHEN i % 3 = 0 THEN '[{"kind": "x"}]'::jsonb ELSE '[{"kind": "y"}, {"kind": "z"}]'::jsonb END
FROM generate_series(1, 3000) i;
-- a row no dimension matches, whose main holds no number
INSERT INTO facts VALUES (90001, 999, 1, '{"main": "bad", "side": 1}', '[{"kind": "x"}, {"kind": "w"}]');
CREATE INDEX facts_col ON facts USING sift_col (id, dim_id, d, metrics, items) WITH (paths = 'metrics.* float8, items[]{kind text}');
VACUUM (FREEZE, ANALYZE) facts, dims, ndims, spans;

-- A SQL function PostgreSQL inlines raises only when its body does; a recursive one, or one of a cycle, is not inlined again and may raise
CREATE FUNCTION countdown(x int) RETURNS int LANGUAGE sql IMMUTABLE AS $$ SELECT CASE WHEN x <= 0 THEN 0 ELSE countdown(x - 1) END $$;
SET check_function_bodies = off;
CREATE FUNCTION ping(x int) RETURNS int LANGUAGE sql IMMUTABLE AS $$ SELECT CASE WHEN x <= 0 THEN 0 ELSE pong(x - 1) END $$;
CREATE FUNCTION pong(x int) RETURNS int LANGUAGE sql IMMUTABLE AS $$ SELECT CASE WHEN x <= 0 THEN 1 ELSE ping(x - 1) END $$;
RESET check_function_bodies;
CREATE FUNCTION twice(x int) RETURNS int LANGUAGE sql IMMUTABLE AS $$ SELECT x + x $$;
SELECT * FROM check_query('recursive SQL function', $q$ WITH c AS (SELECT * FROM facts WHERE countdown(id % 5) = 0 AND id < 100) SELECT count(*) FROM c $q$);
SELECT * FROM check_query('mutually recursive SQL functions', $q$ WITH c AS (SELECT * FROM facts WHERE ping(id % 5) = 0 AND id < 100) SELECT count(*) FROM c $q$);
SELECT * FROM check_query('one SQL function called twice', $q$ WITH c AS (SELECT * FROM facts WHERE twice(id) > 10 AND twice(dim_id) > 4) SELECT count(*) FROM c $q$);
-- a call PostgreSQL cannot inline is not run by the planner: of no argument, polymorphic, VARIADIC, or an operator over an array
CREATE FUNCTION raises_now() RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RAISE EXCEPTION 'run while planned' USING ERRCODE = '22012'; END $$;
CREATE FUNCTION same_value(x anyelement) RETURNS anyelement LANGUAGE sql IMMUTABLE AS $$ SELECT x $$;
CREATE FUNCTION sum_two(VARIADIC xs int[]) RETURNS int LANGUAGE sql IMMUTABLE AS $$ SELECT xs[1] + xs[2] $$;
CREATE FUNCTION int_below(int, int) RETURNS bool LANGUAGE sql IMMUTABLE AS $$ SELECT $1 < $2 $$;
CREATE OPERATOR <<< (LEFTARG = int, RIGHTARG = int, FUNCTION = int_below);
SELECT * FROM check_query('function of no argument behind WHERE false', $q$ WITH c AS (SELECT * FROM facts WHERE false AND raises_now() = 1) SELECT count(*) FROM c $q$);
SELECT * FROM check_query('polymorphic SQL function', $q$ WITH c AS (SELECT * FROM facts WHERE same_value(id) > 10) SELECT count(*) FROM c $q$);
SELECT * FROM check_query('VARIADIC SQL function', $q$ WITH c AS (SELECT * FROM facts WHERE sum_two(id, dim_id) > 10) SELECT count(*) FROM c $q$);
SELECT * FROM check_query('SQL operator over an array', $q$ WITH c AS (SELECT * FROM facts WHERE id <<< ANY (ARRAY[10, 20])) SELECT count(*) FROM c $q$);

-- An ON condition of a LEFT or FULL join reads the cast of a row no key matches beside a lateral: PostgreSQL never evaluates it, so every pair of the row counts
SELECT * FROM check_query('LEFT JOIN ON cast of an unmatched row, lateral', $q$
 SELECT x ->> 'kind' AS k, count(*), max(coalesce(d.kind, '-')) FROM facts f LEFT JOIN dims d ON d.id = f.dim_id AND d.score < (f.metrics ->> 'main')::float8
 CROSS JOIN LATERAL jsonb_array_elements(f.items) x WHERE f.id = 90001 OR f.id < 100 GROUP BY 1 $q$);
SELECT * FROM check_query('LEFT JOIN ON cast of an unmatched row, lateral, no column of the join', $q$
 SELECT x ->> 'kind' AS k, count(*) FROM facts f LEFT JOIN dims d ON d.id = f.dim_id AND d.score < (f.metrics ->> 'main')::float8
 CROSS JOIN LATERAL jsonb_array_elements(f.items) x WHERE f.id = 90001 OR f.id < 100 GROUP BY 1 $q$);
SELECT * FROM check_query('FULL JOIN ON cast of an unmatched row, lateral', $q$
 SELECT x ->> 'kind' AS k, d.kind, count(*) FROM facts f FULL JOIN ndims d ON d.id = f.dim_id AND d.score < (f.metrics ->> 'main')::float8
 CROSS JOIN LATERAL jsonb_array_elements(f.items) x WHERE f.id = 90001 OR f.id < 100 GROUP BY 1, 2 $q$);
-- ... and the cast of another column of the row that the groups read raises
UPDATE facts SET metrics = '{"main": "bad", "side": "bad"}' WHERE id = 90001;
VACUUM (FREEZE, ANALYZE) facts;
SELECT * FROM check_query('LEFT JOIN ON cast of an unmatched row, lateral, grouped cast', $q$
 SELECT x ->> 'kind' AS k, count(*), sum((f.metrics ->> 'side')::float8) FROM facts f LEFT JOIN dims d ON d.id = f.dim_id AND d.score < (f.metrics ->> 'main')::float8
 CROSS JOIN LATERAL jsonb_array_elements(f.items) x WHERE f.id = 90001 OR f.id < 100 GROUP BY 1 $q$);
SELECT * FROM check_query('LEFT JOIN ON cast of an unmatched row, lateral, grouped cast first', $q$
 SELECT x ->> 'kind' AS k, count(*), sum((f.metrics ->> 'main')::float8) FROM facts f LEFT JOIN dims d ON d.id = f.dim_id AND d.score < (f.metrics ->> 'side')::float8
 CROSS JOIN LATERAL jsonb_array_elements(f.items) x WHERE f.id = 90001 OR f.id < 100 GROUP BY 1 $q$);

-- The period of an outer join is the same in either order of its ON clause
SELECT * FROM check_query('LEFT JOIN bound, then period', $q$
 SELECT p.dim, count(*) FROM facts f LEFT JOIN spans p ON f.d >= p.lo AND p.r @> f.d WHERE f.id < 1000 GROUP BY 1 $q$);
SELECT * FROM check_query('LEFT JOIN period, then bound', $q$
 SELECT p.dim, count(*) FROM facts f LEFT JOIN spans p ON p.r @> f.d AND f.d >= p.lo WHERE f.id < 1000 GROUP BY 1 $q$);
-- a raising equality beside another condition of an inner join no key says is evaluated on every pair
SELECT * FROM check_query('unkeyed inner join, raising equality', $q$
 SELECT d.kind, count(*) FROM facts f JOIN dims d ON d.score > f.id AND d.score = 100.0 / (f.id - 2) GROUP BY 1 $q$);

-- What may not raise: a match of a constant pattern that compiles, a SQL function PostgreSQL does not inline whose statements do not raise, a sum whose
-- operands' constants keep it in its type; what may: a pattern that does not compile, a statement that divides, a sum past its type
CREATE FUNCTION dim_count() RETURNS bigint LANGUAGE sql STABLE AS $$ SELECT count(*) FROM dims $$;
CREATE FUNCTION dim_ratio() RETURNS bigint LANGUAGE sql STABLE AS $$ SELECT 100 / (count(*) - 40) FROM dims $$;
SELECT * FROM check_query('constant pattern', $q$ SELECT c.category, count(*) FROM facts f
 JOIN LATERAL (SELECT 'all' AS category UNION ALL SELECT CASE WHEN (f.metrics ->> 'main') ~ '^[0-9]+$' THEN 'n' ELSE 'x' END) c ON true
 WHERE c.category <> 'none' AND f.id < 2000 GROUP BY 1 $q$);
SELECT * FROM check_query('pattern that does not compile', $q$ SELECT c.category, count(*) FROM facts f
 JOIN LATERAL (SELECT 'all' AS category UNION ALL SELECT CASE WHEN (f.metrics ->> 'main') ~ '(' THEN 'n' ELSE 'x' END) c ON true
 WHERE c.category <> 'none' AND f.id < 2000 GROUP BY 1 $q$);
SELECT * FROM check_query('SQL function of a table in a lookup', $q$ SELECT d, count(*) FROM facts WHERE dim_id NOT IN (SELECT id FROM dims WHERE dim_count() > 0 AND id % 7 = 0) GROUP BY d $q$);
SELECT * FROM check_query('SQL function that divides in a lookup', $q$ SELECT d, count(*) FROM facts WHERE dim_id NOT IN (SELECT id FROM dims WHERE dim_ratio() > 0 AND id % 7 = 0) GROUP BY d $q$);
SELECT * FROM check_query('bounded sum in a lookup', $q$ SELECT d, count(*) FROM facts WHERE dim_id NOT IN (SELECT i % 7 + 2147483640 FROM generate_series(1, 30) i) GROUP BY d $q$);
SELECT * FROM check_query('sum past int in a lookup', $q$ SELECT d, count(*) FROM facts WHERE dim_id NOT IN (SELECT i % 7 + 2147483647 FROM generate_series(1, 30) i) GROUP BY d $q$);

SET client_min_messages = warning;
DROP SCHEMA rsafe CASCADE;
RESET ALL;
