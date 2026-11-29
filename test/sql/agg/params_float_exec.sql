-- Sift Aggregate against the heap, for the operands a plan reads when the scan starts: float parameters and constants (NaN and the infinities are values of the order of PostgreSQL, so the
-- scan decides them as the heap does), and the PARAM_EXEC of a correlated scan (a lateral join, which rescans it with the value of each outer row) and of a sub-select that runs first.
-- Every statement is run with the node (sift.enable_agg), without it, and through the index scan of the same index; the first word says the answers agree, the second the plan the node's.
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET sift.test_create_format1 = off;
SET sift.agg_force = on;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET jit = off;
SET timezone = 'UTC';

CREATE TABLE fp (id int PRIMARY KEY, g int, f float8, h float4, n int, v bigint) WITH (autovacuum_enabled = false);
INSERT INTO fp SELECT i, i % 5, CASE WHEN i % 997 = 0 THEN 'NaN' WHEN i % 991 = 0 THEN 'Infinity' WHEN i % 983 = 0 THEN '-Infinity' WHEN i % 89 = 0 THEN NULL ELSE (i % 500) * 0.25 - 40 END,
	(i % 100) * 0.5, i % 100, i * 3 FROM generate_series(1, 20000) i;
CREATE INDEX fp_col ON fp USING sift_col (g, f, h, n, id, v);
CREATE TABLE fd (k int PRIMARY KEY, label text, region int);
INSERT INTO fd SELECT i, 'name' || i, i % 4 FROM generate_series(0, 99) i;
VACUUM ANALYZE fp;
ANALYZE fd;

CREATE FUNCTION answer(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	IF q ~* '^execute' THEN
		EXECUTE 'CREATE TEMP TABLE same_r AS ' || q;
		q := 'SELECT * FROM same_r';
	END IF;
	EXECUTE 'SELECT md5(coalesce(string_agg(r::text, ''|'' ORDER BY r::text), '''')) FROM (' || q || ') r' INTO r;
	DROP TABLE IF EXISTS pg_temp.same_r;
	RETURN r;
END $$;

CREATE FUNCTION same(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE a text; b text; c text; l text; plan text := '';
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP plan := plan || l; END LOOP;
	a := answer(q);
	PERFORM set_config('sift.enable_agg', 'off', true);
	b := answer(q);
	PERFORM set_config('enable_seqscan', 'off', true);
	c := answer(q);
	PERFORM set_config('enable_seqscan', 'on', true);
	RETURN (CASE WHEN a = b AND b = c THEN 'same' ELSE 'DIFFERENT' END) || ' ' ||
		(CASE WHEN plan LIKE '%Sift Join Filter%' THEN 'sip' WHEN plan ~ 'Custom Scan \(Sift (Aggregate|Ordered Scan|Streaming Aggregate|Two-Level Aggregate|Top-N|Window|Distinct On|Join Filter|Hash Join|As-Of Join|Join Key Aggregate|Scope Scan|Scope Summary)\)' THEN 'node' ELSE 'normal' END) || ' ' || q;
END $$;

-- a float constant or parameter against a float8 and a float4 column: NaN, the infinities, NULL, a value the column holds and one it does not
SELECT same(format('SELECT count(*), min(id), max(id) FROM fp WHERE %s %s %L::%s', col, o, v, ty))
FROM (VALUES ('f', 'float8'), ('h', 'float4')) c(col, ty), unnest(ARRAY['=', '<', '<=', '>', '>=']) o, unnest(ARRAY['NaN', 'Infinity', '-Infinity', '0', '12.5', '-39.75']) v;
SET plan_cache_mode = force_generic_plan;
PREPARE f1(float8) AS SELECT g, count(*), sum(id) FROM fp WHERE f > $1 GROUP BY g;
PREPARE f2(float8, float8) AS SELECT count(*), min(id), max(id) FROM fp WHERE f >= $1 AND f <= $2;
PREPARE f3(float4) AS SELECT count(*) FROM fp WHERE h < $1;
PREPARE f4(float8) AS SELECT count(*) FROM fp WHERE f = $1;
SELECT same(q) FROM unnest(ARRAY['EXECUTE f1(0)', 'EXECUTE f1(''NaN'')', 'EXECUTE f1(''Infinity'')', 'EXECUTE f1(''-Infinity'')', 'EXECUTE f1(-1000)', 'EXECUTE f1(NULL)',
	'EXECUTE f2(-5, 5)', 'EXECUTE f2(''-Infinity'', ''Infinity'')', 'EXECUTE f2(''NaN'', ''NaN'')', 'EXECUTE f2(0, ''NaN'')', 'EXECUTE f3(10)', 'EXECUTE f3(''NaN'')',
	'EXECUTE f4(0)', 'EXECUTE f4(''NaN'')', 'EXECUTE f4(''Infinity'')']) q;
RESET plan_cache_mode;

-- parameters of a generic plan in a clause the scan runs over its batches (a numeric, an IN list that is an array, an expression of a column) and in a FILTER: the node takes the values
-- of the execution when it starts, NULL, NaN and the infinities included
CREATE TABLE fn (id int PRIMARY KEY, g int, n numeric(12, 2), v bigint) WITH (autovacuum_enabled = false);
INSERT INTO fn SELECT i, i % 5, CASE WHEN i % 499 = 0 THEN 'NaN' WHEN i % 97 = 0 THEN NULL ELSE (i % 300) * 0.25 - 20 END, i * 3 FROM generate_series(1, 6000) i;
CREATE INDEX fn_col ON fn USING sift_col (g, n, id, v);
VACUUM ANALYZE fn;
SET plan_cache_mode = force_generic_plan;
PREPARE b1(numeric) AS SELECT g, count(*), sum(v) FROM fn WHERE n > $1 GROUP BY g;
PREPARE b2(numeric[]) AS SELECT g, count(*) FROM fn WHERE n = ANY ($1) GROUP BY g;
PREPARE b3(numeric) AS SELECT g, count(*) FILTER (WHERE n < $1), sum(v) FILTER (WHERE n >= $1) FROM fn GROUP BY g;
PREPARE b4(bigint) AS SELECT g, count(*) FROM fn WHERE v + $1 > id * 4 GROUP BY g;
SELECT same(q) FROM unnest(ARRAY['EXECUTE b1(10.5)', 'EXECUTE b1(''NaN'')', 'EXECUTE b1(NULL)', 'EXECUTE b1(-1e20)', 'EXECUTE b2(ARRAY[0.25, 7, NULL, ''NaN''])',
	'EXECUTE b2(NULL)', 'EXECUTE b3(3)', 'EXECUTE b3(''NaN'')', 'EXECUTE b3(NULL)', 'EXECUTE b4(3000)', 'EXECUTE b4(NULL)']) q;
RESET plan_cache_mode;
DROP TABLE fn;

-- PARAM_EXEC of a lateral join: each outer row rescans the aggregate with its own value
SELECT same(q) FROM unnest(ARRAY[
	'SELECT l.k, x.g, x.c FROM generate_series(10, 90, 40) l(k), LATERAL (SELECT g, count(*) c FROM fp WHERE n > l.k GROUP BY g) x',
	'SELECT l.k, x.g, x.c FROM generate_series(10, 90, 40) l(k), LATERAL (SELECT g, count(*) c FROM fp WHERE f > l.k::float8 / 3 GROUP BY g) x',
	'SELECT l.k, x.g, x.c FROM generate_series(10, 90, 40) l(k), LATERAL (SELECT g, count(*) c FROM fp WHERE f > l.k::float8 / 3 GROUP BY g ORDER BY c DESC, g LIMIT 2) x',
	'SELECT l.k, x.* FROM generate_series(10, 90, 40) l(k), LATERAL (SELECT g, sum(v), rank() OVER (ORDER BY sum(v)) FROM fp WHERE n > l.k GROUP BY g) x',
	'SELECT l.k, x.label, x.c FROM generate_series(1000, 60000, 20000) l(k), LATERAL (SELECT d.label, count(*) c FROM fp f JOIN fd d ON d.k = f.n WHERE d.region = 1 AND f.v > l.k GROUP BY d.label) x',
	'SELECT l.k, x.label, x.c FROM generate_series(1, 5) l(k), LATERAL (SELECT d.label, count(*) c FROM fp f JOIN fd d ON d.k = f.n WHERE d.region = 1 AND f.f > l.k * 10 GROUP BY d.label) x'
]) q;

-- PARAM_EXEC of a sub-select that runs before the scan
SELECT same(q) FROM unnest(ARRAY[
	'SELECT g, count(*) FROM fp WHERE f > (SELECT avg(f) FROM fp WHERE f < ''Infinity'') GROUP BY g',
	'SELECT g, count(*) FROM fp WHERE n > (SELECT max(n) / 2 FROM fp) GROUP BY g ORDER BY 2 DESC, 1 LIMIT 3',
	'SELECT d.label, count(*) FROM fp f JOIN fd d ON d.k = f.n WHERE d.region = 1 AND f.v > (SELECT max(v) / 2 FROM fp) GROUP BY d.label',
	'SELECT d.label, count(*) FROM fp f JOIN fd d ON d.k = f.n WHERE d.region = 1 AND f.f > (SELECT avg(f) FROM fp WHERE f < ''Infinity'') GROUP BY d.label',
	'SELECT g, count(*) FROM fp WHERE f > (SELECT f FROM fp WHERE id = 0) GROUP BY g'
]) q;

DROP TABLE fp, fd;
DROP FUNCTION same(text);
DROP FUNCTION answer(text);
DROP EXTENSION pg_sift;
