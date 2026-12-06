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

-- A user's function named as a builtin is the user's: one of no argument in a sum, and a remainder whose value is no remainder
CREATE FUNCTION int4pl() RETURNS int LANGUAGE sql STABLE AS $$ SELECT 1 $$;
CREATE FUNCTION int4mod(int, int) RETURNS int LANGUAGE sql STABLE AS $$ SELECT 2147483647 + $1 * 0 $$;
SELECT * FROM check_query('function named int4pl in a lookup', $q$ SELECT d, count(*) FROM facts WHERE dim_id NOT IN (SELECT i + int4pl() FROM generate_series(1, 30) i) GROUP BY d $q$);
SELECT * FROM check_query('function named int4mod in a lookup', $q$ SELECT d, count(*) FROM facts WHERE dim_id NOT IN (SELECT rsafe.int4mod(i, 7) + 1 FROM generate_series(1, 30) i) GROUP BY d $q$);
-- an index holds its expression for the rows of its table: not for the NULL columns of a row a LEFT JOIN adds when the expression is not strict, nor for the rows of a child table
CREATE TABLE d_nn (id int PRIMARY KEY, x int NOT NULL);
INSERT INTO d_nn SELECT g, g FROM generate_series(1, 5) g;
CREATE INDEX d_nn_ratio ON d_nn ((100 / COALESCE(x, 0)));
CREATE TABLE ip (id int, x int);
CREATE TABLE ic () INHERITS (ip);
INSERT INTO ip SELECT g, g FROM generate_series(1, 5) g;
INSERT INTO ic VALUES (6, 0);
CREATE INDEX ip_ratio ON ip ((100 / x));
VACUUM ANALYZE d_nn, ip, ic;
SELECT * FROM check_query('LEFT JOIN of a non-strict indexed expression in a lookup', $q$ SELECT d, count(*) FROM facts
 WHERE dim_id NOT IN (SELECT 100 / COALESCE(n.x, 0) FROM dims s LEFT JOIN d_nn n ON n.id = s.id) GROUP BY d $q$);
SELECT * FROM check_query('indexed expression of an inherited table in a lookup', $q$ SELECT d, count(*) FROM facts WHERE dim_id NOT IN (SELECT 100 / x FROM ip) GROUP BY d $q$);
-- the statements of a SQL function run as PostgreSQL runs them: through its views, with the privileges of the invoker, one at a time, and those of a volatile one at its own times
CREATE VIEW v_raise AS SELECT 100 / (count(*) - 40) AS val FROM dims;
CREATE FUNCTION view_ratio() RETURNS int LANGUAGE sql STABLE BEGIN ATOMIC SELECT val FROM v_raise; END;
CREATE TABLE secret (id int);
CREATE FUNCTION secret_count() RETURNS bigint LANGUAGE sql STABLE AS $$ SELECT count(*) FROM rsafe.secret $$;
CREATE TABLE drop_me (id int);
CREATE FUNCTION two_steps(int) RETURNS bigint LANGUAGE sql STABLE AS $$ SELECT $1; SELECT count(*) FROM drop_me $$;
DROP TABLE drop_me;
CREATE TABLE ins_log (id int PRIMARY KEY);
INSERT INTO ins_log VALUES (1);
CREATE FUNCTION log_one() RETURNS bigint LANGUAGE sql AS $$ WITH w AS (INSERT INTO ins_log VALUES (1) RETURNING id) SELECT count(*) FROM w $$;
SELECT * FROM check_query('SQL function of a view in a lookup', $q$ SELECT d, count(*) FROM facts WHERE dim_id NOT IN (SELECT id FROM dims WHERE view_ratio() > 0 AND id % 7 = 0) GROUP BY d $q$);
CREATE ROLE regress_rsafe_reader;
GRANT USAGE ON SCHEMA rsafe TO regress_rsafe_reader;
GRANT SELECT ON facts, dims TO regress_rsafe_reader;
SET ROLE regress_rsafe_reader;
SELECT * FROM check_query('SQL function of a table the invoker may not read', $q$ SELECT d, count(*) FROM facts
 WHERE dim_id NOT IN (SELECT id FROM dims WHERE secret_count() >= 0 AND id % 7 = 0) GROUP BY d $q$);
RESET ROLE;
SELECT * FROM check_query('SQL function of two statements, a dropped table', $q$ WITH c AS (SELECT * FROM facts WHERE id < 0 AND two_steps(id) = 0) SELECT count(*) FROM c $q$);
SELECT * FROM check_query('volatile SQL function that inserts', $q$ SELECT d, count(*) FROM facts WHERE dim_id NOT IN (SELECT id FROM dims WHERE log_one() > 0 AND id % 7 = 0) GROUP BY d $q$);
-- a call PostgreSQL never plans, in a branch it drops, does not raise while the statement is planned: a constant division, a body that does not parse
CREATE FUNCTION zero_div() RETURNS int LANGUAGE sql STABLE AS $$ SELECT 1 / 0 $$;
SET check_function_bodies = off;
CREATE FUNCTION bad_syntax() RETURNS int LANGUAGE sql STABLE AS $$ SELEC 1 $$;
RESET check_function_bodies;
SELECT * FROM check_query('dead CASE branch of a constant division', $q$ WITH c AS (SELECT * FROM facts WHERE CASE WHEN false THEN zero_div() ELSE 1 END = 1 AND id < 100) SELECT count(*) FROM c $q$);
SELECT * FROM check_query('dead CASE branch of a body that does not parse', $q$ WITH c AS (SELECT * FROM facts WHERE CASE WHEN false THEN bad_syntax() ELSE 1 END = 1 AND id < 100) SELECT count(*) FROM c $q$);
SELECT * FROM check_query('WHERE false of a body that does not parse', $q$ WITH c AS (SELECT * FROM facts WHERE false AND bad_syntax() = 1) SELECT count(*) FROM c $q$);
-- a sub-select of a limit, an aggregate that is the user's: one row of no raising
CREATE FUNCTION boom_step(int, int) RETURNS int LANGUAGE sql IMMUTABLE AS $$ SELECT $1 / ($2 - $2) $$;
CREATE AGGREGATE boom_agg(int) (sfunc = boom_step, stype = int, initcond = '0');
SELECT * FROM check_query('sub-select of a negative LIMIT', $q$ SELECT sum(f.id * (SELECT count(*)::numeric FROM dims LIMIT -1)) FROM facts f WHERE f.id < 0 $q$);
SELECT * FROM check_query('sub-select of a negative OFFSET', $q$ SELECT sum((SELECT count(*)::numeric FROM dims OFFSET -1) * f.id) FROM facts f WHERE f.id < 0 $q$);
SELECT * FROM check_query('sub-select of a user aggregate', $q$ SELECT sum(f.id * (SELECT boom_agg(id)::numeric FROM dims)) FROM facts f WHERE f.id < 0 $q$);
-- a pattern that compiles may still fail to match, an array of patterns is no pattern
SELECT * FROM check_query('nested bounded repetition', $q$ SELECT c.category, count(*) FROM facts f
 JOIN LATERAL (SELECT 'all' AS category UNION ALL SELECT CASE WHEN (f.metrics ->> 'main') ~ '^(a{1,250}){1,250}b$' THEN 'n' ELSE 'x' END) c ON true
 WHERE c.category <> 'none' AND f.id < 2000 GROUP BY 1 $q$);
SELECT * FROM check_query('array of patterns', $q$ SELECT c.category, count(*) FROM facts f
 JOIN LATERAL (SELECT 'all' AS category UNION ALL SELECT CASE WHEN (f.metrics ->> 'main') ~ ANY ('{"(a","b)"}'::text[]) THEN 'n' ELSE 'x' END) c ON true
 WHERE c.category <> 'none' AND f.id < 2000 GROUP BY 1 $q$);
-- the ON condition of a lateral over a LEFT JOINed set-returning function decides which rows reach it
UPDATE facts SET items = '[]' WHERE id = 2;
VACUUM (FREEZE, ANALYZE) facts;
SELECT * FROM check_query('lateral UNION ON a LEFT JOINed function', $q$ SELECT u.v, count(*) FROM facts f LEFT JOIN LATERAL jsonb_array_elements(f.items) s(k) ON true
 JOIN LATERAL (SELECT 1 AS v UNION SELECT 100 / (f.id - 2)) u ON s.k IS NOT NULL WHERE f.id < 10 GROUP BY 1 $q$);
SELECT * FROM check_query('lateral ON a LEFT JOINed function', $q$ SELECT u.v, count(*) FROM facts f LEFT JOIN LATERAL jsonb_array_elements(f.items) s(k) ON true
 JOIN LATERAL (SELECT 100 / (f.id - 2) AS v) u ON s.k IS NOT NULL WHERE f.id < 10 GROUP BY 1 $q$);

SET client_min_messages = warning;
DROP SCHEMA rsafe CASCADE;
DROP OWNED BY regress_rsafe_reader;
DROP ROLE regress_rsafe_reader;
RESET ALL;
