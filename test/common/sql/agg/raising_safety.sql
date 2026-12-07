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
-- builtin aggregates that raise: a float or an unbounded numeric sum past the largest value, min and max of records and arrays whose fields have no comparison. The
-- shared copy of a CTE read twice computes all its columns, where its inline plan drops a column no reader reads; a numeric of a bounded precision cannot overflow
CREATE TYPE pt_row AS (p point);
CREATE TABLE nums (k int, v numeric, b numeric(12, 2), w float8);
INSERT INTO nums SELECT g % 200 + 1, g, g, g FROM generate_series(1, 20000) g;
INSERT INTO nums VALUES (500, '9e131071', 1, 1.7e308), (500, '9e131071', 1, 1.7e308);
CREATE INDEX nums_col ON nums USING sift_col (k, v, b, w);
VACUUM (FREEZE, ANALYZE) nums;
SELECT * FROM check_query('unread CTE column of an overflowing float sum', $q$ WITH s AS (SELECT k, count(*) c, sum(w) a FROM nums GROUP BY 1)
 SELECT (SELECT sum(c) FROM s), (SELECT max(c) FROM s WHERE k = 5) $q$);
SELECT * FROM check_query('unread CTE column of an overflowing numeric sum', $q$ WITH s AS (SELECT k, count(*) c, sum(v) a FROM nums GROUP BY 1)
 SELECT (SELECT sum(c) FROM s), (SELECT max(c) FROM s WHERE k = 5) $q$);
SELECT * FROM check_query('unread CTE column of an overflowing numeric average', $q$ WITH s AS (SELECT k, count(*) c, avg(v) a FROM nums GROUP BY 1)
 SELECT (SELECT sum(c) FROM s), (SELECT max(c) FROM s WHERE k = 5) $q$);
SELECT * FROM check_query('unread CTE column of max of a record', $q$ WITH s AS (SELECT k, count(*) c, max(CASE WHEN k = 500 THEN ROW(point(k, 0))::pt_row END) a
 FROM nums GROUP BY 1) SELECT (SELECT sum(c) FROM s), (SELECT max(c) FROM s WHERE k = 5) $q$);
SELECT * FROM check_query('unread CTE column of min of an array of records', $q$ WITH s AS (SELECT k, count(*) c,
 min(CASE WHEN k = 500 THEN ARRAY[ROW(point(k, 0))::pt_row] END) a FROM nums GROUP BY 1) SELECT (SELECT sum(c) FROM s), (SELECT max(c) FROM s WHERE k = 5) $q$);
-- an aggregate's ORDER BY or DISTINCT, and a window's ORDER BY or PARTITION BY, compare a record of a point by an operator PostgreSQL finds only at run time
SET sift.agg_force = on;
SELECT * FROM check_query('unread CTE column of count ordered by a record', $q$ WITH s AS (SELECT k, count(*) c, count(k ORDER BY CASE WHEN k = 500 THEN ROW(point(k, 0)) END) a
 FROM nums GROUP BY 1) SELECT (SELECT sum(c) FROM s), (SELECT max(c) FROM s WHERE k = 5) $q$);
SELECT * FROM check_query('unread CTE column of count of distinct records', $q$ WITH s AS (SELECT k, count(*) c, count(DISTINCT CASE WHEN k = 500 THEN ROW(point(k, 0)) END) a
 FROM nums GROUP BY 1) SELECT (SELECT sum(c) FROM s), (SELECT max(c) FROM s WHERE k = 5) $q$);
SELECT * FROM check_query('unread CTE column of a window ordered by a record', $q$ WITH s AS (SELECT k, count(*) c, count(*) OVER (ORDER BY k, ROW(point(k, 0))) a
 FROM nums GROUP BY 1) SELECT (SELECT sum(c) FROM s), (SELECT max(c) FROM s WHERE k = 5) $q$);
SELECT * FROM check_query('unread CTE column of a window partitioned by a record', $q$ WITH s AS (SELECT k, count(*) c, count(*) OVER (PARTITION BY ROW(point(k, 0))) a
 FROM nums GROUP BY 1) SELECT (SELECT sum(c) FROM s), (SELECT max(c) FROM s WHERE k = 5) $q$);
-- a UNION, INTERSECT or EXCEPT without ALL compares its rows; an ORDER BY of the body computes its aggregate though no column keeps it
SELECT * FROM check_query('unread CTE column of a UNION of records', $q$ WITH s AS (SELECT k, count(*) c, EXISTS (SELECT ROW(point(k, 0)) UNION SELECT ROW(point(k, 1))) a
 FROM nums GROUP BY 1) SELECT (SELECT sum(c) FROM s), (SELECT max(c) FROM s WHERE k = 5) $q$);
SELECT * FROM check_query('unread CTE column of a UNION ALL of records', $q$ WITH s AS (SELECT k, count(*) c, EXISTS (SELECT ROW(point(k, 0)) UNION ALL SELECT ROW(point(k, 1))) a
 FROM nums GROUP BY 1) SELECT (SELECT sum(c) FROM s), (SELECT max(c) FROM s WHERE k = 5) $q$);
SELECT * FROM check_query('CTE ordered by an overflowing sum', $q$ WITH s AS (SELECT k, count(*) c FROM nums GROUP BY k ORDER BY sum(w))
 SELECT (SELECT max(c) FROM s WHERE k = 5), (SELECT max(c) FROM s WHERE k = 6) $q$);
-- a bounded numeric sum or average ordered by a user's comparison that raises
CREATE FUNCTION boom_cmp(numeric, numeric) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$
BEGIN IF $1 = 1000 OR $2 = 1000 THEN RETURN 1 / 0; END IF; RETURN CASE WHEN $1 < $2 THEN -1 WHEN $1 > $2 THEN 1 ELSE 0 END; END $$;
CREATE FUNCTION boom_lt(numeric, numeric) RETURNS bool LANGUAGE sql IMMUTABLE AS $$ SELECT boom_cmp($1, $2) < 0 $$;
CREATE FUNCTION boom_le(numeric, numeric) RETURNS bool LANGUAGE sql IMMUTABLE AS $$ SELECT boom_cmp($1, $2) <= 0 $$;
CREATE FUNCTION boom_eq(numeric, numeric) RETURNS bool LANGUAGE sql IMMUTABLE AS $$ SELECT boom_cmp($1, $2) = 0 $$;
CREATE FUNCTION boom_ge(numeric, numeric) RETURNS bool LANGUAGE sql IMMUTABLE AS $$ SELECT boom_cmp($1, $2) >= 0 $$;
CREATE FUNCTION boom_gt(numeric, numeric) RETURNS bool LANGUAGE sql IMMUTABLE AS $$ SELECT boom_cmp($1, $2) > 0 $$;
CREATE OPERATOR <<< (LEFTARG = numeric, RIGHTARG = numeric, FUNCTION = boom_lt);
CREATE OPERATOR <<= (LEFTARG = numeric, RIGHTARG = numeric, FUNCTION = boom_le);
CREATE OPERATOR === (LEFTARG = numeric, RIGHTARG = numeric, FUNCTION = boom_eq);
CREATE OPERATOR >>= (LEFTARG = numeric, RIGHTARG = numeric, FUNCTION = boom_ge);
CREATE OPERATOR >>> (LEFTARG = numeric, RIGHTARG = numeric, FUNCTION = boom_gt);
CREATE OPERATOR CLASS boom_ops FOR TYPE numeric USING btree AS
 OPERATOR 1 <<<, OPERATOR 2 <<=, OPERATOR 3 ===, OPERATOR 4 >>=, OPERATOR 5 >>>, FUNCTION 1 boom_cmp(numeric, numeric);
SELECT * FROM check_query('unread CTE column of a bounded sum ordered by a raising comparison', $q$ WITH s AS (SELECT k, count(*) c, sum(b ORDER BY b USING <<<) a
 FROM nums GROUP BY 1) SELECT (SELECT sum(c) FROM s), (SELECT max(c) FROM s WHERE k = 5) $q$);
SELECT * FROM check_query('unread CTE column of a bounded average ordered by a raising comparison', $q$ WITH s AS (SELECT k, count(*) c, avg(b ORDER BY b USING <<<) a
 FROM nums GROUP BY 1) SELECT (SELECT sum(c) FROM s), (SELECT max(c) FROM s WHERE k = 5) $q$);
RESET sift.agg_force;
SELECT * FROM check_query('unread CTE column of a bounded numeric sum', $q$ WITH s AS (SELECT k, count(*) c, sum(b) a FROM nums GROUP BY 1)
 SELECT (SELECT sum(c) FROM s), (SELECT max(c) FROM s WHERE k = 5) $q$);
-- a frame offset of a window raises when it is negative, NULL or NaN; a step of 0 raises in generate_series
SELECT * FROM check_query('window of a negative ROWS offset', $q$ SELECT sum(f.id * (SELECT max(c)::numeric FROM (SELECT count(*) OVER (ORDER BY id ROWS BETWEEN -1 PRECEDING AND CURRENT ROW) c
 FROM dims) w)) FROM facts f WHERE f.id < 0 $q$);
SELECT * FROM check_query('window of a NULL ROWS offset', $q$ SELECT sum(f.id * (SELECT max(c)::numeric FROM (SELECT count(*) OVER (ORDER BY id ROWS BETWEEN NULL PRECEDING AND CURRENT ROW) c
 FROM dims) w)) FROM facts f WHERE f.id < 0 $q$);
SELECT * FROM check_query('window of a NaN RANGE offset', $q$ SELECT sum(f.id * (SELECT max(c)::numeric FROM (SELECT count(*) OVER (ORDER BY score RANGE BETWEEN 'NaN'::float8 PRECEDING
 AND CURRENT ROW) c FROM dims) w)) FROM facts f WHERE f.id < 0 $q$);
SELECT * FROM check_query('window of a ROWS offset of 1', $q$ SELECT sum(f.id * (SELECT max(c)::numeric FROM (SELECT count(*) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) c
 FROM dims) w)) FROM facts f WHERE f.id < 0 $q$);
SELECT * FROM check_query('generate_series of a step of 0', $q$ SELECT sum(f.id * (SELECT count(*)::numeric FROM generate_series(1, 30, 0))) FROM facts f WHERE f.id < 0 $q$);
SELECT * FROM check_query('generate_series of a step of 2', $q$ SELECT sum(f.id * (SELECT count(*)::numeric FROM generate_series(1, 30, 2))) FROM facts f WHERE f.id < 0 $q$);
-- a pattern that compiles may still fail to match, an array of patterns is no pattern
-- (the error is the regular expression's: too complex, or a request of memory past the limit, as the build of PostgreSQL runs it)
SELECT label, scan, same, regexp_replace(outcome, '^(XX000 invalid memory alloc request size|2201B invalid regular expression).*', 'regular expression error') AS outcome
FROM check_query('nested bounded repetition', $q$ SELECT c.category, count(*) FROM facts f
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

-- a CTE of aggregates read twice: a reader whose condition reads an aggregate keeps every group the body folds (HAVING), one whose condition reads a key folds only its groups
CREATE TABLE fl (k int, v float8);
INSERT INTO fl SELECT g % 20, g FROM generate_series(1, 2000) g;
INSERT INTO fl VALUES (3, 1.7e308), (3, 1.7e308);
CREATE INDEX fl_col ON fl USING sift_col (k, v);
VACUUM (FREEZE, ANALYZE) fl;
-- PostgreSQL folds the rows of every group before it gives the first: the overflow of a float sum, average or variance raises under a LIMIT, EXISTS or HAVING that keeps one group
-- (a HAVING on a key alone is a WHERE to PostgreSQL), unless WHERE drops the rows; a sum of an infinity does not overflow
SELECT * FROM check_query('LIMIT of an overflowing float sum', $q$ SELECT k, sum(v) FROM fl GROUP BY 1 LIMIT 1 $q$);
SELECT * FROM check_query('LIMIT of an overflowing float average', $q$ SELECT k, avg(v) FROM fl GROUP BY 1 LIMIT 1 $q$);
SELECT * FROM check_query('LIMIT of an overflowing variance', $q$ SELECT k, var_pop(v), stddev(v) FROM fl GROUP BY 1 LIMIT 1 $q$);
SELECT * FROM check_query('LIMIT of a sum whose argument cast overflows', $q$ SELECT k, sum(v::float4) FROM fl GROUP BY 1 LIMIT 1 $q$);
SELECT * FROM check_query('CTE of an overflowing float sum read by EXISTS', $q$ WITH s AS (SELECT k, sum(v) a FROM fl GROUP BY 1)
 SELECT EXISTS (SELECT a FROM s), EXISTS (SELECT a FROM s) $q$);
SELECT * FROM check_query('MATERIALIZED CTE of an overflowing float sum read by EXISTS', $q$ WITH s AS MATERIALIZED (SELECT k, sum(v) a FROM fl GROUP BY 1)
 SELECT EXISTS (SELECT a FROM s) $q$);
SELECT * FROM check_query('HAVING of a key over an overflowing float sum', $q$ SELECT k, sum(v) FROM fl GROUP BY 1 HAVING k = 5 $q$);
SELECT * FROM check_query('HAVING of an overflowing float sum under a LIMIT', $q$ SELECT k, count(*) FROM fl GROUP BY 1 HAVING sum(v) > 0 LIMIT 1 $q$);
SELECT * FROM check_query('ORDER BY a key LIMIT of an overflowing float sum', $q$ SELECT k, sum(v) FROM fl GROUP BY 1 ORDER BY k LIMIT 1 $q$);
SELECT * FROM check_query('LIMIT of a float sum whose overflowing rows WHERE drops', $q$ SELECT k, sum(v) FROM fl WHERE k <> 3 GROUP BY 1 ORDER BY k LIMIT 1 $q$);
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET sift.test_agg_par_min_rows = 0;
SELECT * FROM check_query('parallel CTE of an overflowing float sum read by EXISTS', $q$ WITH s AS MATERIALIZED (SELECT k, sum(v) a FROM fl GROUP BY 1)
 SELECT EXISTS (SELECT a FROM s) $q$);
-- a COUNT(DISTINCT) repartitions the groups, and a participant emits its partitions as the Gather asks (PostgreSQL sorts for it, and its GroupAggregate gives a group before it folds the next)
\set VERBOSITY sqlstate
SET enable_seqscan = off;
WITH s AS MATERIALIZED (SELECT k, sum(v) a, count(DISTINCT v) d FROM fl GROUP BY 1) SELECT EXISTS (SELECT a FROM s);
RESET enable_seqscan;
\set VERBOSITY default
RESET sift.test_agg_par_min_rows;
RESET parallel_tuple_cost;
RESET parallel_setup_cost;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE fbig (k int, v float8, f float4);
INSERT INTO fbig VALUES (1, 1e308, 3e38), (2, 1e308, 3e38), (3, 'Infinity', 1), (3, 1, 1), (4, 1, 1);
CREATE INDEX fbig_col ON fbig USING sift_col (k, v, f);
VACUUM (FREEZE, ANALYZE) fbig;
SELECT * FROM check_query('LIMIT of a ROLLUP whose total overflows', $q$ SELECT k, sum(v) FROM fbig WHERE k < 3 GROUP BY ROLLUP (k) LIMIT 1 $q$);
SELECT * FROM check_query('LIMIT of an overflowing float4 sum', $q$ SELECT k > 2, sum(f) FROM fbig GROUP BY 1 LIMIT 1 $q$);
SELECT * FROM check_query('LIMIT of a float sum of an infinity', $q$ SELECT k, sum(v) FROM fbig WHERE k > 2 GROUP BY 1 LIMIT 2 $q$);
-- the threads that keep their K best groups drop the others before the node sees them: not when a row of another group may raise
CREATE TABLE fthr (k int, v float8);
-- 200000 rows: fewer are folded by the node alone, with no compute threads
INSERT INTO fthr SELECT g % 2000, 1 FROM generate_series(1, 200000) g;
INSERT INTO fthr VALUES (1999, 1.7e308), (1999, 1.7e308);
CREATE INDEX fthr_col ON fthr USING sift_col (k, v);
-- a table that outgrows work_mem keeps its groups and sends the rows of the others to files, which it reads after its own groups leave; a generic aggregate with no combine function
-- cannot spill its states, and keeps its table so even with a float sum beside it
CREATE TABLE ffrz (k int, v float8, f float4);
-- under sift.agg_exact_float the rows of a group the table no longer holds sum in their order: six 1.0 then 1e16 and -1e16 (6), 1.7e308 then 1.6e308 and -1.7e308 (overflow)
INSERT INTO ffrz SELECT 90001 + g / 6, CASE g WHEN 6 THEN 1.7e308 ELSE 1 END, 1 FROM generate_series(1, 6) g;
-- 12000 groups of 5 rows: past the hash memory of work_mem 768kB for the scan, within it for PostgreSQL's aggregate, which raises
INSERT INTO ffrz SELECT g % 12000, 1, 1 FROM generate_series(1, 60000) g;
INSERT INTO ffrz VALUES (11999, 1.7e308, 3e38), (11999, 1.7e308, 3e38), (90001, 1, 1), (90001, 1e16, 1), (90001, -1e16, 1), (90002, 1.6e308, 1), (90002, -1.7e308, 1);
CREATE INDEX ffrz_col ON ffrz USING sift_col (k, v, f);
CREATE AGGREGATE sum_nocombine(float4) (sfunc = float4pl, stype = float4);
CREATE TABLE fgen (k int, f float4);
INSERT INTO fgen SELECT g % 100, 1 FROM generate_series(1, 1000) g;
CREATE INDEX fgen_col ON fgen USING sift_col (k, f);
-- a participant of a parallel run hands its states to the partitions of the groups, and two that only overflow merged are in two participants: the first and the last rows
CREATE TABLE fpar (k int, v float8, f float4, m money, iv interval);
INSERT INTO fpar VALUES (7, 1.7e308, 3e38, '90000000000000000', '170000000 years');
-- 40000 groups of 5 rows: the planner repartitions the groups by hash for this many
INSERT INTO fpar SELECT 7 + g % 40000, g % 7, 1, 1, '1 s' FROM generate_series(1, 200000) g;
INSERT INTO fpar VALUES (7, 1.6e308, 3e38, '90000000000000000', '170000000 years');
CREATE INDEX fpar_col ON fpar USING sift_col (k, v, f, m, iv);
-- a serial table past work_mem sends its states to the spill, and two that only overflow merged are in two flushes: the first and the last rows (the planner expects few groups)
CREATE TABLE fspl (k int, v float8, f float4, m money, iv interval, t text);
INSERT INTO fspl SELECT g % 100, 1, 1, 1, '1 s', 'x' FROM generate_series(1, 1000) g;
CREATE INDEX fspl_col ON fspl USING sift_col (k, v, f, m, iv, t);
VACUUM (FREEZE, ANALYZE) fthr, ffrz, fgen, fpar, fspl;
INSERT INTO fspl VALUES (7, 1.7e308, 3e38, '90000000000000000', '170000000 years', 'x');
-- 40000 groups of 5 rows: fewer rows fold the first and the last into one flush of the spill (they then raise as the table merges them, which the fix is not needed for)
INSERT INTO fspl SELECT 7 + g % 40000, g % 7, 1, 1, '1 s', 'x' FROM generate_series(1, 200000) g;
INSERT INTO fspl VALUES (7, 1.6e308, 3e38, '90000000000000000', '170000000 years', 'x');
-- the planner expects few groups of fgen
INSERT INTO fgen SELECT g % 6000, 1 FROM generate_series(1, 24000) g;
INSERT INTO fgen VALUES (5999, 3e38), (5999, 3e38);
VACUUM fgen;
SET max_parallel_workers_per_gather = 2;
SET work_mem = '64MB';
SELECT * FROM check_query('ORDER BY a key LIMIT of the threads'' best groups, a float sum overflowing', $q$ SELECT k, sum(v) FROM fthr GROUP BY 1 ORDER BY k LIMIT 1 $q$);
SELECT * FROM check_query('ORDER BY a key LIMIT of the threads'' best groups, a float average overflowing', $q$ SELECT k, avg(v) FROM fthr GROUP BY 1 ORDER BY k LIMIT 1 $q$);
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET sift.test_agg_par_min_rows = 0;
SELECT * FROM check_query('LIMIT of a parallel float sum of the distinct values', $q$ SELECT k, sum(DISTINCT v) FROM fpar GROUP BY 1 LIMIT 1 $q$);
SELECT * FROM check_query('LIMIT of a parallel float average of the distinct values', $q$ SELECT k, avg(DISTINCT v) FROM fpar GROUP BY 1 LIMIT 1 $q$);
SELECT c.* FROM unnest(ARRAY['sum(f)', 'sum(m)', 'sum(iv)', 'corr(v, v)']) a,
 check_query('MATERIALIZED CTE of parallel generic sums read by EXISTS: ' || a, format($q$ WITH s AS MATERIALIZED (SELECT k, %s a FROM fpar GROUP BY 1) SELECT EXISTS (SELECT a FROM s) $q$, a)) c;
SET max_parallel_workers_per_gather = 0;
SET work_mem = '768kB';
SELECT * FROM check_query('LIMIT of a table past work_mem, a float sum overflowing', $q$ SELECT k, sum(v) FROM ffrz GROUP BY 1 LIMIT 1 $q$);
SELECT * FROM check_query('MATERIALIZED CTE of a table past work_mem read by EXISTS', $q$ WITH s AS MATERIALIZED (SELECT k, sum(v) a FROM ffrz GROUP BY 1)
 SELECT EXISTS (SELECT 1 FROM s) $q$);
SELECT * FROM check_query('LIMIT of an aggregate with no combine function past work_mem', $q$ SELECT k, sum_nocombine(f) FROM fgen GROUP BY 1 LIMIT 1 $q$);
SELECT * FROM check_query('MATERIALIZED CTE of an aggregate with no combine function read by EXISTS', $q$ WITH s AS MATERIALIZED (SELECT k, sum_nocombine(f) a FROM fgen GROUP BY 1)
 SELECT EXISTS (SELECT 1 FROM s) $q$);
SELECT * FROM check_query('aggregate with no combine function past work_mem, every group', $q$ SELECT k, sum_nocombine(f), sum(f) FROM fgen WHERE k <> 5999 GROUP BY 1 $q$);
SELECT c.* FROM unnest(ARRAY['sum(f)', 'sum(m)', 'sum(iv)']) a,
 check_query('LIMIT of spilled generic sums past work_mem: ' || a, format($q$ SELECT k, %s FROM fspl GROUP BY 1 LIMIT 1 $q$, a)) c;
SELECT c.* FROM unnest(ARRAY['sum(f)', 'sum(m)', 'sum(iv)']) a,
 check_query('MATERIALIZED CTE of spilled generic sums read by EXISTS: ' || a, format($q$ WITH s AS MATERIALIZED (SELECT k, %s a FROM fspl GROUP BY 1)
 SELECT EXISTS (SELECT a FROM s) $q$, a)) c;
SELECT * FROM check_query('spilled generic sums past work_mem, every group', $q$ SELECT count(*), sum(f) sf, sum(m) sm, sum(iv) si FROM (SELECT k, sum(f) f, sum(m) m, sum(iv) iv FROM fspl WHERE k <> 7 GROUP BY 1) x $q$);
-- under sift.agg_exact_float a float sum raises as two partial sums merge: of a frozen table's rows, and of the spill
SET sift.agg_exact_float = on;
SELECT * FROM check_query('exact float LIMIT of a table past work_mem', $q$ SELECT k, sum(v) FROM ffrz GROUP BY 1 LIMIT 1 $q$);
SELECT * FROM check_query('exact float MATERIALIZED CTE of a table past work_mem read by EXISTS', $q$ WITH s AS MATERIALIZED (SELECT k, sum(v) a FROM ffrz GROUP BY 1)
 SELECT EXISTS (SELECT 1 FROM s) $q$);
SELECT * FROM check_query('exact float GROUPING SETS of a table past work_mem', $q$ SELECT k, sum(v) FROM ffrz GROUP BY GROUPING SETS ((k), ()) LIMIT 1 $q$);
SELECT * FROM check_query('exact float sum of a table past work_mem in the order of the rows', $q$ SELECT a FROM (SELECT k, sum(v) a FROM ffrz WHERE k NOT IN (11999, 90002) GROUP BY 1 OFFSET 0) x WHERE k = 90001 $q$);
SELECT * FROM check_query('exact float sum of a table past work_mem overflowing before it cancels', $q$ SELECT count(*) FROM (SELECT k, sum(v) a FROM ffrz WHERE k <> 11999 GROUP BY 1 OFFSET 0) x WHERE a > 0 $q$);
-- the pool of threads takes no float sum added in the order of the rows: the table still freezes
SET max_parallel_workers_per_gather = 2;
SELECT * FROM check_query('exact float sum past work_mem with a pool of threads, in the order of the rows', $q$ SELECT a FROM (SELECT k, sum(v) a FROM ffrz WHERE k NOT IN (11999, 90002) GROUP BY 1 OFFSET 0) x WHERE k = 90001 $q$);
SELECT * FROM check_query('exact float sum past work_mem with a pool of threads, overflowing before it cancels', $q$ SELECT count(*) FROM (SELECT k, sum(v) a FROM ffrz WHERE k <> 11999 GROUP BY 1 OFFSET 0) x WHERE a > 0 $q$);
SET max_parallel_workers_per_gather = 0;
SELECT c.* FROM unnest(ARRAY['sum(v)', 'avg(v)']) a,
 check_query('exact float MATERIALIZED CTE of a spilled float read by EXISTS: ' || a, format($q$ WITH s AS MATERIALIZED (SELECT k, %s a, min(t) b FROM fspl GROUP BY 1)
 SELECT EXISTS (SELECT a FROM s) $q$, a)) c;
SELECT * FROM check_query('exact float spilled sums, every group', $q$ SELECT count(*), sum(a) a, min(b) b FROM (SELECT k, sum(v) a, min(t) b FROM fspl WHERE k <> 7 GROUP BY 1) x $q$);
RESET sift.agg_exact_float;
RESET work_mem;
RESET sift.test_agg_par_min_rows;
RESET parallel_tuple_cost;
RESET parallel_setup_cost;
SELECT * FROM check_query('CTE of an overflowing sum read by its aggregate', $q$ WITH s AS (SELECT k, sum(v) a FROM fl GROUP BY 1)
 SELECT (SELECT max(a) FROM s), (SELECT count(*) FROM s WHERE a > 100) $q$);
SELECT * FROM check_query('CTE of an overflowing sum read by its key', $q$ WITH s AS (SELECT k, sum(v) a FROM fl GROUP BY 1)
 SELECT (SELECT max(a) FROM s WHERE k = 5), (SELECT count(*) FROM s WHERE k = 5) $q$);
SET sift.agg_force = on;
SELECT * FROM check_query('CTE reader condition folding to a key', $q$ WITH s AS (SELECT k, sum(v) a FROM fl GROUP BY 1)
 SELECT (SELECT count(*) FROM s WHERE CASE WHEN false THEN a > 0 ELSE k = 5 END), (SELECT count(*) FROM s WHERE CASE WHEN false THEN a > 0 ELSE k = 5 END) $q$);
SELECT * FROM check_query('CTE reader EXISTS of a key', $q$ WITH s AS (SELECT k, sum(v) a FROM fl GROUP BY 1)
 SELECT (SELECT count(*) FROM s WHERE EXISTS (SELECT 1 WHERE s.k = 5 AND s.a > 100)), (SELECT count(*) FROM s WHERE EXISTS (SELECT 1 WHERE s.k = 5 AND s.a > 100)) $q$);
SELECT * FROM check_query('CTE reader condition folding to true', $q$ WITH s AS (SELECT k, sum(v) a FROM fl GROUP BY 1)
 SELECT (SELECT count(*) FROM s WHERE true OR a > 100), (SELECT count(*) FROM s WHERE true OR a > 100) $q$);
SELECT * FROM check_query('CTE reader COALESCE folding to true', $q$ WITH s AS (SELECT k, sum(v) a FROM fl GROUP BY 1)
 SELECT (SELECT count(*) FROM s WHERE COALESCE(true, a > 100)), (SELECT count(*) FROM s WHERE COALESCE(true, a > 100)) $q$);
-- EXISTS drops the outputs of its sub-select and stops at its first row, ANY at the first match: a body column that raises while the body folds is not computed inline
SELECT * FROM check_query('CTE read by EXISTS', $q$ WITH s AS (SELECT k, sum(100 / (k - 3)) a FROM fl GROUP BY 1)
 SELECT EXISTS (SELECT a FROM s), EXISTS (SELECT a FROM s) $q$);
SELECT * FROM check_query('CTE read by NOT EXISTS', $q$ WITH s AS (SELECT k, sum(100 / (k - 3)) a FROM fl GROUP BY 1)
 SELECT NOT EXISTS (SELECT a FROM s), NOT EXISTS (SELECT a FROM s) $q$);
SELECT * FROM check_query('MATERIALIZED CTE read by EXISTS', $q$ WITH s AS MATERIALIZED (SELECT k, sum(100 / (k - 3)) a FROM fl GROUP BY 1)
 SELECT EXISTS (SELECT a FROM s) $q$);
SELECT * FROM check_query('CTE read by IN', $q$ WITH s AS (SELECT k, sum(100 / (k - 3)) a FROM fl GROUP BY 1)
 SELECT 1 IN (SELECT k FROM s), 1 IN (SELECT a FROM s) $q$);
SELECT * FROM check_query('CTE of a numeric sum read by EXISTS', $q$ WITH s AS (SELECT k, sum(v::numeric * 1e131060) a FROM fl GROUP BY 1)
 SELECT EXISTS (SELECT a FROM s), NOT EXISTS (SELECT a FROM s) $q$);
-- a reader in a branch PostgreSQL drops is not folded, an aggregate it drops is not computed, and a HAVING it folds to a key condition drops groups
SELECT * FROM check_query('CTE reader of a division by zero in a dead branch', $q$ WITH s AS (SELECT k, sum(v) a FROM fl GROUP BY 1)
 SELECT CASE WHEN false THEN (SELECT count(*) FROM s WHERE a > 1 / 0) END, (SELECT count(*) FROM s WHERE a > 0) $q$);
SELECT * FROM check_query('CTE reader of a body that does not parse in a dead branch', $q$ WITH s AS (SELECT k, sum(v) a FROM fl GROUP BY 1)
 SELECT CASE WHEN false THEN (SELECT count(*) FROM s WHERE a > bad_syntax()) END, (SELECT count(*) FROM s WHERE a > 0) $q$);
SELECT * FROM check_query('CTE reader aggregate in a dead branch', $q$ WITH s AS (SELECT k, sum(v) a FROM fl GROUP BY 1)
 SELECT (SELECT count(*) + CASE WHEN false THEN max(a) ELSE 0 END FROM s), (SELECT count(*) + CASE WHEN false THEN max(a) ELSE 0 END FROM s) $q$);
SELECT * FROM check_query('CTE reader of a condition and an aggregate in a dead branch', $q$ WITH s AS (SELECT k, sum(v) a, sum(k::float8) b FROM fl GROUP BY 1)
 SELECT (SELECT count(*) + CASE WHEN false THEN max(a) ELSE 0 END FROM s WHERE b > 0), (SELECT count(*) + CASE WHEN false THEN max(a) ELSE 0 END FROM s WHERE b > 0) $q$);
SELECT * FROM check_query('CTE reader HAVING folding to a key', $q$ WITH s AS (SELECT k, sum(v) a FROM fl GROUP BY 1)
 SELECT k, max(a) FROM s GROUP BY k HAVING CASE WHEN false THEN count(*) > 0 ELSE k = 5 END
 UNION ALL SELECT k, min(a) FROM s GROUP BY k HAVING CASE WHEN false THEN count(*) > 0 ELSE k = 6 END $q$);
-- readers grouped with HAVING on a key, run whole: the same error with the scan off and on
\set VERBOSITY sqlstate
SET sift.enable_agg = off;
WITH s AS (SELECT k, sum(v) a FROM fl GROUP BY 1) SELECT k, max(a) FROM s GROUP BY k HAVING k = 5 UNION ALL SELECT k, min(a) FROM s GROUP BY k HAVING k = 6;
SET sift.enable_agg = on;
SET enable_seqscan = off;
WITH s AS (SELECT k, sum(v) a FROM fl GROUP BY 1) SELECT k, max(a) FROM s GROUP BY k HAVING k = 5 UNION ALL SELECT k, min(a) FROM s GROUP BY k HAVING k = 6;
RESET enable_seqscan;
\set VERBOSITY default
RESET sift.agg_force;
DELETE FROM fl WHERE v > 1e300;
VACUUM (FREEZE, ANALYZE) fl;
SELECT * FROM check_query('CTE of a sum read by its aggregate', $q$ WITH s AS (SELECT k, sum(v) a FROM fl GROUP BY 1)
 SELECT (SELECT max(a) FROM s), (SELECT count(*) FROM s WHERE a > 100) $q$);

-- a text match of ANY of an array next to a dimension: the array is no constant query the planner parses
CREATE TABLE tdocs (id int, dim_id int, body text);
INSERT INTO tdocs SELECT i, 1 + i % 40, CASE WHEN i % 5 = 0 THEN 'hello world' ELSE 'other' END FROM generate_series(1, 3000) i;
CREATE INDEX tdocs_text ON tdocs USING sift (body);
CREATE INDEX tdocs_col ON tdocs USING sift_col (id, dim_id);
VACUUM (FREEZE, ANALYZE) tdocs;
SELECT * FROM check_query('text match of ANY of an array joined to a dimension', $q$ SELECT d.kind, count(*) FROM tdocs f JOIN dims d ON d.id = f.dim_id
 WHERE f.body @@> ANY (ARRAY['hello', 'world']) GROUP BY 1 $q$);

-- Reader predicates must preserve errors in materialized groups that neither reader selects.
CREATE TABLE builtin_facts (k int, input text, n int);
INSERT INTO builtin_facts SELECT g % 10, '1', 1 FROM generate_series(1, 1000) g;
INSERT INTO builtin_facts VALUES (99, 'a &', '-2147483648');
CREATE INDEX builtin_facts_col ON builtin_facts USING sift_col (k, input, n);
VACUUM (FREEZE, ANALYZE) builtin_facts;
SET sift.agg_force = on;
SELECT name, left(outcome(q, false), 5) AS native_state, outcome(q, false) = outcome(q, true) AS same
FROM (VALUES ('to_tsquery', $$sum(numnode(to_tsquery('simple', input)))$$),
             ('repeat', $$sum(length(repeat(input, CASE WHEN n < 0 THEN 2147483647 ELSE n END)))$$),
             ('pg_size_bytes', $$sum(pg_size_bytes(input))$$),
             ('lcm', $$sum(lcm(n, 1))$$)) f(name, expr)
CROSS JOIN LATERAL (SELECT format($q$
 WITH s AS (SELECT k, %s AS a FROM builtin_facts GROUP BY k)
 SELECT (SELECT max(a) FROM s WHERE k = 5), (SELECT min(a) FROM s WHERE k = 6)
$q$, expr) AS q) x ORDER BY name;
RESET sift.agg_force;

SET client_min_messages = warning;
DROP SCHEMA rsafe CASCADE;
DROP OWNED BY regress_rsafe_reader;
DROP ROLE regress_rsafe_reader;
RESET ALL;
