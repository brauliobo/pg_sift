-- Edges of the vectorized expressions, the streaming aggregate and the JSONB members of an unnest, each compared with the normal plan (sift.enable_agg = off), errors included:
-- the FILTER programs of a Sift Streaming Aggregate outlive the call that compiled them; count, min and max of float8 values whose sum overflows do not raise, sum and avg do;
-- date_trunc in a zone named by a fixed-offset abbreviation (CET is +01:00 all year); a LIKE whose pattern is a NULL parameter still evaluates its text; a date cast to timestamptz
-- out of range in the session zone; date_bin strides whose microseconds overflow; integer and boolean casts of declared JSONB paths read beside an unnest.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET sift.agg_force = on;
SET extra_float_digits = 0;
SELECT current_setting('sift.test_create_format1', true) IS NOT NULL AS testing \gset
\if :testing
SET sift.test_create_format1 = off;
\endif

CREATE FUNCTION answer(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE r text;
BEGIN
	EXECUTE 'SELECT string_agg(r::text, '' | '' ORDER BY r::text) FROM (' || q || ') r' INTO r;
	RETURN r;
EXCEPTION WHEN OTHERS THEN
	RETURN 'error: ' || SQLERRM;
END $$;

CREATE FUNCTION node_of(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'Custom Scan \(Sift' THEN RETURN substring(l from 'Custom Scan \((Sift [A-Za-z -]+)\)'); END IF;
	END LOOP;
	RETURN 'none';
END $$;

-- the answer of the node, whether the normal plan gives the same, and the node
CREATE FUNCTION check_q(q text, OUT node text, OUT same bool, OUT got text) LANGUAGE plpgsql AS $$
DECLARE want text;
BEGIN
	node := node_of(q);
	got := answer(q);
	SET LOCAL sift.enable_agg = off;
	want := answer(q);
	SET LOCAL sift.enable_agg = on;
	same := got IS NOT DISTINCT FROM want;
END $$;

-- a Sift Streaming Aggregate over a table sorted by its group key; a recursive call between the groups it returns takes the stack its FILTER programs were compiled on
CREATE TABLE st (g int, id int, v int, x float8, PRIMARY KEY (g, id)) USING sift_table;
INSERT INTO st SELECT i / 1000, i, i % 7 - 3, CASE WHEN i % 1000 < 2 THEN 1e308 ELSE 1 END FROM generate_series(1, 6000) i;
VACUUM ANALYZE st;
SET work_mem = '64kB';
CREATE FUNCTION deep(n int) RETURNS int LANGUAGE plpgsql AS $$
DECLARE a text := repeat('x', 100);
BEGIN
	IF n <= 0 THEN RETURN 0; END IF;
	RETURN deep(n - 1) + length(a) - 100;
END $$;
SELECT q, (check_q(q)).* FROM (VALUES
	('SELECT g, c, s, deep(30) FROM (SELECT g, count(*) FILTER (WHERE v > 0) c, sum(v) FILTER (WHERE v < 2) s FROM st GROUP BY g ORDER BY g OFFSET 0) q'),
	('SELECT g, count(x), min(x), max(x) FROM st GROUP BY g ORDER BY g'),
	('SELECT g, sum(x) FROM st GROUP BY g ORDER BY g'),
	('SELECT g, avg(x) FROM st GROUP BY g ORDER BY g')
) v(q);
RESET work_mem;

-- date_trunc in a zone: CET, EET, WET and MET are fixed-offset abbreviations, which PostgreSQL reads before the zones of the same names (they keep summer time)
CREATE TABLE tzc (id int, ts timestamptz, d date, den int, s text) WITH (autovacuum_enabled = false);
INSERT INTO tzc SELECT i, timestamptz '2025-06-30 20:00+00' + i * interval '7 minutes', date '2000-01-01' + i, i % 3, 'a' || i FROM generate_series(1, 1500) i;
INSERT INTO tzc VALUES (5000, '2025-01-01', '4714-11-24 BC', 1, 'b'), (5001, '2025-01-01', '294276-12-31', 1, 'c');
CREATE INDEX tzc_col ON tzc USING sift_col (id, ts, d, den, s);
VACUUM ANALYZE tzc;
SET TIME ZONE 'UTC';
SELECT q, (check_q(q)).* FROM (VALUES
	($$SELECT count(*) FROM tzc WHERE date_trunc('day', ts, 'CET') = '2025-07-01 00:00+01'$$),
	($$SELECT count(*) FROM tzc WHERE date_trunc('day', ts, 'EET') = '2025-07-01 00:00+02'$$),
	($$SELECT count(*) FROM tzc WHERE date_trunc('day', ts, 'WET') = '2025-07-01 00:00+00'$$),
	($$SELECT count(*) FROM tzc WHERE date_trunc('day', ts, 'met') = '2025-07-01 00:00+01'$$),
	($$SELECT count(*) FROM tzc WHERE date_trunc('day', ts, 'Europe/Paris') = '2025-07-01 00:00+02'$$),
	($$SELECT count(*) FROM tzc WHERE date_trunc('day', ts, 'UTC') = '2025-07-01 00:00+00'$$)
) v(q);

-- a NULL pattern bound to a generic plan: the text is evaluated first, and its division by zero raises
SET plan_cache_mode = force_generic_plan;
\set VERBOSITY terse
PREPARE like_null(text) AS SELECT count(*) FROM tzc WHERE id < 100 AND (1 / den)::text LIKE $1;
SELECT node_of('EXECUTE like_null(NULL)') AS like_null_node;
EXECUTE like_null(NULL);
EXECUTE like_null('1');
SET sift.enable_agg = off;
PREPARE like_null_pg(text) AS SELECT count(*) FROM tzc WHERE id < 100 AND (1 / den)::text LIKE $1;
EXECUTE like_null_pg(NULL);
RESET sift.enable_agg;
DEALLOCATE like_null;
DEALLOCATE like_null_pg;
RESET plan_cache_mode;
\set VERBOSITY default

-- a date cast to timestamptz: the first day is out of range east of Greenwich, the last one is not west of it
SET TIME ZONE 'Asia/Tokyo';
SELECT q, (check_q(q)).* FROM (VALUES
	($$SELECT count(*) FILTER (WHERE date_trunc('day', d::timestamptz) IS NOT NULL) FROM tzc WHERE id = 5000$$),
	($$SELECT count(*) FILTER (WHERE date_trunc('day', d::timestamptz) IS NOT NULL) FROM tzc WHERE id < 5000$$)
) v(q);
SET TIME ZONE 'America/Los_Angeles';
SELECT q, (check_q(q)).* FROM (VALUES
	($$SELECT count(*) FILTER (WHERE date_trunc('day', d::timestamptz) IS NOT NULL) FROM tzc WHERE id = 5001$$)
) v(q);
SET TIME ZONE 'UTC';

-- date_bin strides whose microseconds overflow raise as in PostgreSQL
SELECT q, (check_q(q)).* FROM (VALUES
	($$SELECT date_bin('214000000 days', ts, timestamptz '2000-01-01'), count(*) FROM tzc GROUP BY 1$$),
	($$SELECT date_bin('106751991 days 20 hours', ts, timestamptz '2000-01-01'), count(*) FROM tzc GROUP BY 1$$)
) v(q);

-- integer and boolean casts of declared paths beside an unnest: their leaves hold integers
CREATE TABLE ju (id int, doc jsonb, tags text[]) WITH (autovacuum_enabled = false);
INSERT INTO ju SELECT i, jsonb_build_object('n', i % 9, 'big', (i % 4) * 3000000000::int8, 'flag', i % 3 = 0, 'b', i % 5 = 0), ARRAY['t' || (i % 3), 'u'] FROM generate_series(1, 300) i;
INSERT INTO ju VALUES (1000, '{"n": "x", "flag": null}', ARRAY['t0']), (1001, '{"n": null, "flag": null}', ARRAY['t1']), (1002, NULL, ARRAY['t2']);
CREATE INDEX ju_col ON ju USING sift_col (id, doc, tags) WITH (paths = 'doc.n int4, doc.big int8, doc.flag bool, doc.b bool');
VACUUM ANALYZE ju;
SELECT q, (check_q(q)).* FROM (VALUES
	($$SELECT tag, sum((doc->'n')::int4), sum((doc->'big')::int8) FROM ju, LATERAL unnest(ju.tags) AS tag WHERE id < 1000 GROUP BY tag$$),
	($$SELECT tag, sum((doc->'n')::int4) FROM ju, LATERAL unnest(ju.tags) AS tag GROUP BY tag$$),
	($$SELECT tag, count(*) FROM ju, LATERAL unnest(ju.tags) AS tag WHERE (doc->'flag')::bool GROUP BY tag$$)
) v(q);

DROP TABLE st, tzc, ju;
DROP FUNCTION answer(text), node_of(text), check_q(text), deep(int);
