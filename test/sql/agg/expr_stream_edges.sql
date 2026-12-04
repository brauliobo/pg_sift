-- Edges of the vectorized expressions, the streaming aggregate and the JSONB members of an unnest, each compared with the normal plan (sift.enable_agg = off), errors included:
-- the FILTER programs of a Sift Streaming Aggregate outlive the call that compiled them; count, min and max of float8 values whose sum overflows do not raise, sum and avg do;
-- date_trunc in a zone named by a fixed-offset abbreviation (CET is +01:00 all year); a LIKE whose pattern is a NULL parameter still evaluates its text; a date cast to timestamptz
-- out of range in the session zone; date_bin strides whose microseconds overflow, or whose origin past them would; integer and boolean casts of declared JSONB paths read beside an unnest;
-- constants of a two-level FILTER a double cannot hold, or holds only as an infinity; the ->> text of the members of a float8 map whose values are of every JSON type; members of an element whose cast raises.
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
	($$SELECT date_bin('106751991 days 20 hours', ts, timestamptz '2000-01-01'), count(*) FROM tzc GROUP BY 1$$),
	($$SELECT date_bin('106751991 days', ts, timestamptz '2000-01-02'), count(*) FROM tzc GROUP BY 1$$),
	($$SELECT date_bin('106751991 days', ts, timestamptz '1999-12-31'), count(*) FROM tzc GROUP BY 1$$)
) v(q);
-- the step of such a bin, from an origin after the epoch as from one before it: a day
CREATE FUNCTION group_key(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'Group Key:' THEN RETURN substring(l from '(\(per [a-z]+\))$'); END IF;
	END LOOP;
	RETURN NULL;
END $$;
SELECT o, group_key(format($$SELECT date_bin('106751991 days', ts, timestamptz %L), count(*) FROM tzc GROUP BY 1$$, o)) AS step FROM unnest(ARRAY['2000-01-02', '1999-12-31']) o;

-- integer and boolean casts of declared paths beside an unnest: their leaves hold integers
CREATE TABLE ju (id int, doc jsonb, tags text[]) WITH (autovacuum_enabled = false);
INSERT INTO ju SELECT i, jsonb_build_object('n', i % 9, 'big', (i % 4) * 3000000000::int8, 'flag', i % 3 = 0, 'b', i % 5 = 0), ARRAY['t' || (i % 3), 'u'] FROM generate_series(1, 300) i;
INSERT INTO ju VALUES (1000, '{"n": "x", "flag": null}', ARRAY['t0']), (1001, '{"n": null, "flag": null}', ARRAY['t1']), (1002, NULL, ARRAY['t2']);
CREATE INDEX ju_col ON ju USING sift_col (id, doc, tags) WITH (paths = 'doc.n int4, doc.big int8, doc.flag bool, doc.b bool');
VACUUM ANALYZE ju;
-- before PostgreSQL 18 the casts stay on the normal plan, and the cast of a JSON null to bool raises: its answer is the one line that differs between majors
SELECT q, node = CASE WHEN current_setting('server_version_num')::int >= 180000 THEN 'Sift Aggregate' ELSE 'none' END AS planned, same, CASE WHEN q ~ '::bool' THEN '-' ELSE got END AS got
FROM (VALUES
	($$SELECT tag, sum((doc->'n')::int4), sum((doc->'big')::int8) FROM ju, LATERAL unnest(ju.tags) AS tag WHERE id < 1000 GROUP BY tag$$),
	($$SELECT tag, sum((doc->'n')::int4) FROM ju, LATERAL unnest(ju.tags) AS tag GROUP BY tag$$),
	($$SELECT tag, count(*) FROM ju, LATERAL unnest(ju.tags) AS tag WHERE (doc->'flag')::bool GROUP BY tag$$)
) v(q), LATERAL check_q(q);

-- a FILTER of a two-level aggregate over the elements: a numeric constant out of the range of a double, or one it cannot hold exactly, an int8 past 2^53, NaN and the infinities
CREATE TABLE fl (id int PRIMARY KEY, items jsonb) WITH (autovacuum_enabled = false);
INSERT INTO fl SELECT i, jsonb_build_array(jsonb_build_object('kind', 'k' || (i % 3), 'n', i % 10), jsonb_build_object('kind', 'k' || ((i + 1) % 3), 'n', CASE WHEN i % 500 = 0 THEN 9007199254740993 ELSE (i + 2) % 10 END))
	FROM generate_series(1, 3000) i;
CREATE INDEX fl_col ON fl USING sift_col (id, items) WITH (paths = 'items[]{kind text, n int8}');
VACUUM ANALYZE fl;
SET sift.agg_force = off;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;
SELECT c, (check_q(format($$SELECT kind, count(*) FILTER (WHERE fs >= %s), count(*) FILTER (WHERE fm >= %s) FROM (SELECT f.id, it.kind, sum(it.n) AS fs, min(it.n) AS fm
	FROM fl f, jsonb_to_recordset(f.items) it(kind text, n int8) GROUP BY f.id, it.kind) s GROUP BY kind$$, c, c))).*
FROM unnest(ARRAY['3.00000000000000000001', '1e400', '1e-400', '-1e400', '9007199254740993', $$'NaN'::numeric$$, $$'Infinity'::numeric$$, $$'-Infinity'::numeric$$]) c;
RESET seq_page_cost;
RESET random_page_cost;
SET sift.agg_force = on;

-- constants against the cut points of a buckets cube (an integer leaf takes cuts up to 2^52), every answer the normal plan's. The avg of a list element is a numeric: a numeric
-- constant that is the cut (3) is answered from the stored bins, one a double rounds onto it (3.00000000000000000001) is not. The max of a map member is an int8: an int8
-- constant that is the cut (2^52) is answered from the bins, one past 2^53 is not (a double does not hold it), nor is a numeric one that a double rounds (2^52 + 0.5)
CREATE TABLE fb (id int PRIMARY KEY, items jsonb) WITH (autovacuum_enabled = false);
INSERT INTO fb SELECT i, jsonb_build_array(jsonb_build_object('kind', 'k' || (i % 3), 'n', CASE WHEN i % 7 = 0 THEN 4503599627370496 WHEN i % 11 = 0 THEN 9007199254740992 ELSE i % 6 END)) FROM generate_series(1, 3000) i;
CREATE INDEX fb_col ON fb USING sift_col (id, items) WITH (paths = 'items[]{kind text, n int8}', buckets = 'items[].n: [3, 4503599627370496]');
CREATE TABLE fbm (id int PRIMARY KEY, m jsonb) WITH (autovacuum_enabled = false);
INSERT INTO fbm SELECT i, jsonb_build_object('k' || (i % 3), CASE WHEN i % 7 = 0 THEN 4503599627370496 WHEN i % 11 = 0 THEN 9007199254740992 ELSE i % 6 END) FROM generate_series(1, 3000) i;
CREATE INDEX fbm_col ON fbm USING sift_col (id, m) WITH (paths = 'm.* int8', buckets = 'm.*: [3, 4503599627370496]');
VACUUM ANALYZE fb, fbm;
CREATE FUNCTION from_bins(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	FOR l IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) ' || q LOOP
		IF l ~ 'Pre-Aggregated Granules: [1-9]' THEN RETURN true; END IF;
	END LOOP;
	RETURN false;
END $$;
SET seq_page_cost = 10000;
SET random_page_cost = 10000;
SELECT src, c, from_bins(x.q) AS from_bins, (check_q(x.q)).same
FROM (VALUES ('list avg', '3'), ('list avg', '3.00000000000000000001'), ('map max', '4503599627370496'), ('map max', '9007199254740993::int8'),
		('map max', '4503599627370496.5')) v(src, c),
	LATERAL (SELECT CASE WHEN src = 'list avg' THEN
		format($$SELECT kind, count(*) FILTER (WHERE fm = %s), count(*) FILTER (WHERE fm > %s), count(*) FILTER (WHERE fm <= %s)
			FROM (SELECT f.id, it.kind, avg(it.n) AS fm FROM fb f, jsonb_to_recordset(f.items) it(kind text, n int8) GROUP BY f.id, it.kind) s GROUP BY kind$$, c, c, c)
		ELSE format($$SELECT key, count(*) FILTER (WHERE fm = %s), count(*) FILTER (WHERE fm > %s), count(*) FILTER (WHERE fm <= %s)
			FROM (SELECT f.id, e.key, max(e.value::int8) AS fm FROM fbm f, jsonb_each_text(f.m) e GROUP BY f.id, e.key) s GROUP BY key$$, c, c, c) END AS q) x;
RESET seq_page_cost;
RESET random_page_cost;

-- the ->> text of a member of a float8 map: the values the leaf holds and those it does not (an integer, a boolean, a numeric, a string, a JSON null, an object, a key some rows lack)
CREATE TABLE jt (id int, m jsonb) WITH (autovacuum_enabled = false);
INSERT INTO jt SELECT i, jsonb_build_object('i', i % 4, 'b', i % 2 = 0, 'x', (i % 3) + 0.25, 's', 's' || (i % 3), 'z', NULL::int, 'o', jsonb_build_object('a', i % 2))
	|| CASE WHEN i % 5 = 0 THEN '{}'::jsonb ELSE '{"q": 1}' END FROM generate_series(1, 3000) i;
CREATE INDEX jt_col ON jt USING sift_col (id, m) WITH (paths = 'm.* float8');
VACUUM ANALYZE jt;
SELECT k, (check_q(format($$SELECT m->>%L, count(*) FROM jt GROUP BY 1$$, k))).* FROM unnest(ARRAY['i', 'b', 'x', 's', 'z', 'o', 'q', 'nope']) k;

-- a member of an element whose cast raises ("x" as an integer): the statement raises only where PostgreSQL evaluates the cast, an aggregate that reads no member of the element
-- does not raise it, a lookup join of groups that share entities (each pair weighted by its groups) keeps the elements apart, and the error the statement raises reaches the client
CREATE TABLE eg (entity_id int NOT NULL, group_id int NOT NULL, deleted_at timestamptz) WITH (autovacuum_enabled = false);
CREATE UNIQUE INDEX eg_live ON eg (entity_id, group_id) WHERE deleted_at IS NULL;
INSERT INTO eg SELECT e, 1, NULL FROM generate_series(1, 20) e;
INSERT INTO eg SELECT e, 2, NULL FROM generate_series(11, 32) e;
INSERT INTO eg SELECT e, 4 + (e - 41) / 20, NULL FROM generate_series(33, 180) e;
CREATE TABLE fx (id int PRIMARY KEY, entity_id int NOT NULL, items jsonb) WITH (autovacuum_enabled = false);
INSERT INTO fx SELECT i, 1 + i % 180, jsonb_build_array(jsonb_build_object('kind', 'a', 'q', i % 7),
	jsonb_build_object('kind', 'b', 'q', CASE WHEN i % 50 = 0 THEN to_jsonb('x'::text) ELSE to_jsonb(i % 5) END)) FROM generate_series(1, 12000) i;
CREATE INDEX fx_col ON fx USING sift_col (id, entity_id, items) WITH (paths = 'items[]{kind text, q int4}');
VACUUM ANALYZE fx;
ANALYZE eg;
SET seq_page_cost = 1000;
SET random_page_cost = 1000;
SELECT q, (check_q(q)).* FROM (VALUES
	($$SELECT count(*), count(*) FILTER (WHERE e->>'kind' = 'b'), sum((e->>'q')::int) FILTER (WHERE e->>'kind' = 'a') FROM fx f CROSS JOIN LATERAL jsonb_array_elements(f.items) e$$),
	($$SELECT count(*), sum((e->>'q')::int) FILTER (WHERE e->>'kind' = 'a') FROM fx f JOIN eg g ON g.entity_id = f.entity_id CROSS JOIN LATERAL jsonb_array_elements(f.items) e
		WHERE g.group_id IN (1, 2) AND g.deleted_at IS NULL$$),
	($$SELECT count(*), sum((e->>'q')::int) FILTER (WHERE e->>'kind' = 'b') FROM fx f JOIN eg g ON g.entity_id = f.entity_id CROSS JOIN LATERAL jsonb_array_elements(f.items) e
		WHERE g.group_id IN (1, 2) AND g.deleted_at IS NULL$$)
) v(q);
\set VERBOSITY terse
SELECT count(*), sum((e->>'q')::int) FILTER (WHERE e->>'kind' = 'b') FROM fx f JOIN eg g ON g.entity_id = f.entity_id CROSS JOIN LATERAL jsonb_array_elements(f.items) e
	WHERE g.group_id IN (1, 2) AND g.deleted_at IS NULL;
SELECT count(*) FILTER (WHERE e->>'kind' = 'b'), sum((e->>'q')::int) FROM fx f CROSS JOIN LATERAL jsonb_array_elements(f.items) e;
\set VERBOSITY default
RESET seq_page_cost;
RESET random_page_cost;

DROP TABLE st, tzc, ju, fl, fb, fbm, jt, fx, eg;
DROP FUNCTION answer(text), node_of(text), check_q(text), deep(int), group_key(text), from_bins(text);
