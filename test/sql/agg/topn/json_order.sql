-- ORDER BY a member of a jsonb document (or a cast of it) LIMIT n: Sift reads the member as a sort key (a leaf of a shredded path, else the document), on a sift_col index with shredded
-- paths, one that shreds none of the members sorted by (jo_u) and a sift_table. Every query runs twice, the plain plan as the reference (sift.enable_agg off) and the pushed one (forced), and the rows are compared in order:
-- asc and desc, NULLS FIRST and LAST, missing keys, JSON null, NaN and the infinities, -0 and 0, OFFSET, WITH TIES, tie-breakers, rows changed after the build and in the transaction.
-- A cast that raises for a row the WHERE keeps raises the same SQLSTATE on both: PostgreSQL computes the sort key of every row it sorts, and so does Sift.
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
CREATE EXTENSION pg_sift_helpers;
SET sift.async_maintenance = off;

CREATE TABLE jo_c (id int PRIMARY KEY, member_id int, deleted_at timestamptz, metrics jsonb);
INSERT INTO jo_c
SELECT i, i % 40, CASE WHEN i % 11 = 0 THEN TIMESTAMPTZ '2024-01-01 00:00:00+00' END,
	CASE
		WHEN i % 97 = 0 THEN jsonb_build_object('n', i % 50)
		WHEN i % 89 = 0 THEN '{"overall": null, "score": null}'::jsonb
		WHEN i % 83 = 0 THEN '{"overall": "NaN", "score": 1.5}'::jsonb
		WHEN i % 79 = 0 THEN '{"overall": "Infinity", "score": 2}'::jsonb
		WHEN i % 73 = 0 THEN '{"overall": "-Infinity", "score": -2}'::jsonb
		WHEN i % 71 = 0 THEN '{"overall": -0.0, "score": -0.0}'::jsonb
		WHEN i % 67 = 0 THEN '{"overall": 0, "score": 0}'::jsonb
		WHEN i % 61 = 0 THEN '{"overall": "12.5"}'::jsonb
		ELSE jsonb_build_object('overall', (i * 37 % 500) / 4.0, 'score', (i * 13 % 300) / 2.0, 'n', i % 50, 'label', 'L' || (i % 23), 'sub', jsonb_build_object('x', i % 17))
	END
FROM generate_series(1, 20000) i;
-- rows whose casts raise, of members no query below keeps unless it asks for the error
INSERT INTO jo_c VALUES
	(20001, 1000, NULL, '{"overall": "bad", "n": 1}'),
	(20002, 1001, NULL, '{"overall": {"a": 1}}'),
	(20003, 1002, NULL, '{"n": 1.5}'),
	(20004, 1003, NULL, '{"score": "x"}');
CREATE TABLE jo_u (LIKE jo_c INCLUDING ALL);
INSERT INTO jo_u SELECT * FROM jo_c;
CREATE TABLE jo_t (id int, member_id int, deleted_at timestamptz, metrics jsonb) USING sift_table;
INSERT INTO jo_t SELECT * FROM jo_c;
SET client_min_messages = warning;
CREATE INDEX jo_c_col ON jo_c USING sift_col (id, member_id, deleted_at, metrics);
CREATE INDEX jo_u_col ON jo_u USING sift_col (id, member_id, deleted_at, metrics) WITH (paths = 'metrics.label text');
RESET client_min_messages;
VACUUM ANALYZE jo_c, jo_u, jo_t;
-- rows changed after the build
UPDATE jo_c SET metrics = metrics || '{"overall": 400}' WHERE id IN (5, 6, 7);
UPDATE jo_u SET metrics = metrics || '{"overall": 400}' WHERE id IN (5, 6, 7);
UPDATE jo_t SET metrics = metrics || '{"overall": 400}' WHERE id IN (5, 6, 7);
DELETE FROM jo_c WHERE id = 1801;
DELETE FROM jo_u WHERE id = 1801;
DELETE FROM jo_t WHERE id = 1801;

-- the rows of q as one text in order, or the SQLSTATE it raised, with sift.enable_agg on (forced) or off; PostgreSQL keeps the same paths in both, so that it raises where its own plan does
CREATE FUNCTION jo_run(q text, pushed bool, OUT rows text, OUT state text) LANGUAGE plpgsql AS $$
BEGIN
	PERFORM sift_helpers.set_arm(pushed, pushed);
	PERFORM set_config('max_parallel_workers_per_gather', '0', true);
	EXECUTE 'SELECT coalesce(string_agg(row_to_json(x)::text, '';''), '''') FROM (' || q || ') x' INTO rows;
EXCEPTION WHEN OTHERS THEN
	state := SQLSTATE;
END $$;

-- 'same' / 'DIFFERENT' (the rows in order, or the SQLSTATE both raised), '+sift' when the pushed plan reads a Sift node, and the number of rows
CREATE FUNCTION jo_check(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE a record; b record; plan text := ''; line text;
BEGIN
	PERFORM sift_helpers.set_arm(true, true);
	PERFORM set_config('max_parallel_workers_per_gather', '0', true);
	FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP plan := plan || line || E'\n'; END LOOP;
	SELECT * INTO a FROM jo_run(q, true);
	SELECT * INTO b FROM jo_run(q, false);
	RETURN CASE WHEN a.state IS DISTINCT FROM b.state THEN 'DIFFERENT ' || coalesce(a.state, 'rows') || ' vs ' || coalesce(b.state, 'rows')
		WHEN a.state IS NOT NULL THEN 'same error ' || a.state WHEN a.rows IS DISTINCT FROM b.rows THEN 'DIFFERENT' ELSE 'same' END ||
		CASE WHEN plan ~ 'Custom Scan \(Sift' THEN '+sift' ELSE '' END || ' ' ||
		CASE WHEN a.state IS NULL THEN array_length(string_to_array(b.rows, ';'), 1)::text ELSE '' END;
END $$;

CREATE TABLE jo_q (tag text PRIMARY KEY, q text NOT NULL);
INSERT INTO jo_q VALUES
	('desc_nulls_last',  $q$SELECT id, (metrics->>'overall')::float8 AS sc FROM @T WHERE deleted_at IS NULL AND member_id IN (1, 2, 3) ORDER BY (metrics->>'overall')::float8 DESC NULLS LAST, id DESC LIMIT 10$q$),
	('desc_nulls_first', $q$SELECT id, (metrics->>'overall')::float8 AS sc FROM @T WHERE member_id < 40 ORDER BY (metrics->>'overall')::float8 DESC, id LIMIT 40$q$),
	('asc_nulls_last',   $q$SELECT id, (metrics->>'overall')::float8 AS sc FROM @T WHERE member_id < 40 ORDER BY (metrics->>'overall')::float8, id LIMIT 40$q$),
	('asc_nulls_first',  $q$SELECT id, (metrics->>'overall')::float8 AS sc FROM @T WHERE member_id < 40 ORDER BY (metrics->>'overall')::float8 NULLS FIRST, id DESC LIMIT 400$q$),
	('zeros',            $q$SELECT id, (metrics->>'overall')::float8 AS sc FROM @T WHERE member_id < 40 ORDER BY (metrics->>'overall')::float8, id LIMIT 80 OFFSET 250$q$),
	('offset',           $q$SELECT id, (metrics->>'overall')::float8 AS sc FROM @T WHERE member_id < 40 ORDER BY (metrics->>'overall')::float8 DESC NULLS LAST, id DESC LIMIT 10 OFFSET 333$q$),
	('ties',             $q$SELECT * FROM (SELECT id, (metrics->>'overall')::float8 AS sc FROM @T WHERE member_id IN (4, 5)
		ORDER BY (metrics->>'overall')::float8 DESC NULLS LAST FETCH FIRST 7 ROWS WITH TIES) x ORDER BY sc DESC NULLS LAST, id$q$),
	('key_only',         $q$SELECT id FROM @T WHERE member_id < 40 ORDER BY (metrics->>'overall')::float8 DESC NULLS LAST, id LIMIT 25$q$),
	('jsonb_cast',       $q$SELECT id, (metrics->'score')::float8 AS sc FROM @T WHERE member_id < 40 ORDER BY (metrics->'score')::float8 DESC NULLS LAST, id LIMIT 30$q$),
	('int8',             $q$SELECT id, (metrics->>'n')::int8 AS n FROM @T WHERE member_id < 40 ORDER BY (metrics->>'n')::int8 DESC NULLS LAST, id LIMIT 30$q$),
	('numeric',          $q$SELECT id, (metrics->>'overall')::numeric AS sc FROM @T WHERE member_id < 40 ORDER BY (metrics->>'overall')::numeric DESC NULLS LAST, id LIMIT 30$q$),
	('text',             $q$SELECT id, metrics->>'label' AS l FROM @T WHERE member_id < 40 ORDER BY metrics->>'label' DESC, id LIMIT 30$q$),
	('nested',           $q$SELECT id FROM @T WHERE member_id < 40 ORDER BY (metrics->'sub'->>'x')::int4 DESC NULLS LAST, id DESC LIMIT 30$q$),
	('two_members',      $q$SELECT id FROM @T WHERE member_id < 40 ORDER BY (metrics->>'n')::int8 NULLS FIRST, (metrics->>'score')::float8 DESC, id LIMIT 30$q$),
	('raise_bad',        $q$SELECT id FROM @T WHERE member_id IN (1, 1000) ORDER BY (metrics->>'overall')::float8 DESC NULLS LAST, id DESC LIMIT 10$q$),
	('raise_object',     $q$SELECT id FROM @T WHERE member_id IN (1, 1001) ORDER BY (metrics->>'overall')::float8, id LIMIT 10$q$),
	('raise_int8',       $q$SELECT id FROM @T WHERE member_id IN (1, 1002) ORDER BY (metrics->>'n')::int8, id LIMIT 10$q$),
	('raise_numeric',    $q$SELECT id FROM @T WHERE member_id IN (1, 1000) ORDER BY (metrics->>'overall')::numeric, id LIMIT 10$q$),
	('raise_jsonb_cast', $q$SELECT id FROM @T WHERE member_id IN (1, 1003) ORDER BY (metrics->'score')::float8, id LIMIT 10$q$),
	('raise_offset',     $q$SELECT id FROM @T WHERE member_id IN (1, 1000) ORDER BY (metrics->>'overall')::float8, id LIMIT 1 OFFSET 2$q$),
	('raise_second_key', $q$SELECT id FROM @T WHERE member_id IN (1, 1002) ORDER BY id, (metrics->>'n')::int8 LIMIT 3$q$);

SELECT tag, t, jo_check(replace(q, '@T', t)) AS verdict FROM jo_q, unnest(ARRAY['jo_c', 'jo_u', 'jo_t']) t ORDER BY tag, t;

-- the rows a transaction changed and has not committed
BEGIN;
UPDATE jo_c SET metrics = metrics || '{"overall": 450}' WHERE id IN (8, 9);
UPDATE jo_t SET metrics = metrics || '{"overall": 450}' WHERE id IN (8, 9);
DELETE FROM jo_c WHERE id = 3961;
DELETE FROM jo_t WHERE id = 3961;
SELECT t, jo_check(replace(q, '@T', t)) AS verdict FROM jo_q, unnest(ARRAY['jo_c', 'jo_t']) t WHERE tag IN ('desc_nulls_last', 'asc_nulls_first') ORDER BY tag, t;
ROLLBACK;

-- the headline query reads the member in Sift at its own cost (no forcing), with no sort of every row above it
SELECT sift_helpers.plan_pushed(p) AS sift, p ~ 'Custom Scan \(Sift Ordered Scan\)' AS ordered_scan, p !~ '->  Sort' AS no_sort
FROM sift_helpers.plan_text($q$SELECT id, (metrics->>'overall')::float8 AS sc FROM jo_c WHERE deleted_at IS NULL AND member_id < 40
	ORDER BY (metrics->>'overall')::float8 DESC NULLS LAST, id DESC LIMIT 10$q$) p;

-- short-circuiting CASE/COALESCE/OR, unmatched INNER JOIN rows, and multi-key raising SQLSTATE ordering on both F2 and F1
CREATE TABLE jo_dim (id int PRIMARY KEY, label text);
INSERT INTO jo_dim SELECT g, 'd' || g FROM generate_series(1, 20) g;
CREATE TABLE jo_repro_f2 (id int, grp int, dim_id int, doc jsonb);
INSERT INTO jo_repro_f2 SELECT i, i % 10, 1 + i % 20, jsonb_build_object('a', i % 5, 'b', (i % 7) + 0.5) FROM generate_series(1, 5000) i;
INSERT INTO jo_repro_f2 VALUES
	(20001, 99, 999, '{"a": "bad_a", "b": "1e400"}'),
	(20002, 100, 999, '{"a": 1, "b": "bad_unmatched"}'),
	(20003, 98, 999, '{"a": "1e400", "b": 1}');
CREATE TABLE jo_repro_f1 (LIKE jo_repro_f2);
INSERT INTO jo_repro_f1 SELECT * FROM jo_repro_f2;
SET client_min_messages = warning;
SET sift.test_create_format1 = off;
CREATE TABLE jo_repro_tbl_f2 (LIKE jo_repro_f2) USING sift_table;
INSERT INTO jo_repro_tbl_f2 SELECT * FROM jo_repro_f2;
CREATE INDEX jo_repro_f2_col ON jo_repro_f2 USING sift_col (id, grp, dim_id, doc) WITH (paths = 'doc.a int8, doc.b float8');
SET sift.test_create_format1 = on;
CREATE TABLE jo_repro_tbl_f1 (LIKE jo_repro_f2) USING sift_table;
INSERT INTO jo_repro_tbl_f1 SELECT * FROM jo_repro_f2;
CREATE INDEX jo_repro_f1_col ON jo_repro_f1 USING sift_col (id, grp, dim_id, doc) WITH (paths = 'doc.a int8, doc.b float8');
RESET sift.test_create_format1;
RESET client_min_messages;
VACUUM ANALYZE jo_dim, jo_repro_f2, jo_repro_f1, jo_repro_tbl_f2, jo_repro_tbl_f1;

SELECT tag, t, jo_check(replace(q, '@T', t)) AS verdict
FROM (VALUES
	('case_order',     $q$SELECT id FROM @T WHERE grp IN (1, 99) ORDER BY CASE WHEN grp = 1 THEN (doc->>'b')::float8 ELSE 0 END DESC, id DESC LIMIT 5$q$),
	('coalesce_order', $q$SELECT id FROM @T WHERE grp IN (1, 99) ORDER BY COALESCE(NULLIF(grp, 1)::float8, (doc->>'b')::float8) DESC, id DESC LIMIT 5$q$),
	('or_where',       $q$SELECT id FROM @T WHERE grp IN (1, 99) AND (grp = 99 OR (doc->>'b')::float8 > 0) ORDER BY id DESC LIMIT 5$q$),
	('inner_join',     $q$SELECT f.id, d.label FROM @T f JOIN jo_dim d ON f.dim_id = d.id ORDER BY (f.doc->>'b')::float8 DESC, f.id DESC LIMIT 5$q$),
	('multi_div',      $q$SELECT id FROM @T WHERE grp IN (1, 99) ORDER BY (1 / (id - 20001)), (doc->>'a')::int8 LIMIT 5$q$),
	('multi_div_b',    $q$SELECT id FROM @T WHERE grp IN (1, 99) ORDER BY (1 / (id - 20001)), (doc->>'b')::float8 LIMIT 5$q$),
	('multi_ab',       $q$SELECT id FROM @T WHERE grp IN (1, 99) ORDER BY (doc->>'a')::int8, (doc->>'b')::float8 LIMIT 5$q$)) v(tag, q),
	unnest(ARRAY['jo_repro_f2', 'jo_repro_f1']) t
ORDER BY tag, t;

-- raising WindowFunc in the targetlist alongside a raising ORDER BY key must preserve PG SQLSTATE ordering on both sift_col and sift_table (F2 and F1)
SELECT tag, t, jo_check(replace(q, '@T', t)) AS verdict
FROM (VALUES
	('win_json_a',     $q$SELECT id, sum((doc->>'a')::int8) OVER () FROM @T WHERE grp IN (1, 98) ORDER BY (doc->>'a')::float8 LIMIT 5$q$),
	('win_div_ln',     $q$SELECT id, sum(1 / (id - 20001)) OVER () FROM @T WHERE grp IN (1, 99) ORDER BY ln(20001 - id) LIMIT 5$q$),
	('win_cnt_div_b',  $q$SELECT id, 1 / (count(*) OVER () - 501) FROM @T WHERE grp IN (1, 99) ORDER BY (doc->>'b')::float8 LIMIT 5$q$),
	('win_cnt_div_ln', $q$SELECT id, 1 / (count(*) OVER () - 501) FROM @T WHERE grp IN (1, 99) ORDER BY ln(20001 - id) LIMIT 5$q$),
	('win_cnt_ok',     $q$SELECT id, count(*) OVER () FROM @T WHERE grp IN (1, 99) ORDER BY ln(20002 - id) LIMIT 5$q$)) v(tag, q),
	unnest(ARRAY['jo_repro_f2', 'jo_repro_f1', 'jo_repro_tbl_f2', 'jo_repro_tbl_f1']) t
ORDER BY tag, t;

\pset format unaligned
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET sift.agg_force = on;
CREATE TABLE events (id int, doc jsonb);
INSERT INTO events
SELECT i, jsonb_build_object('k', v, 'metrics', CASE WHEN i BETWEEN 16385 AND 16389
	THEN jsonb_build_object('other', 2000) ELSE jsonb_build_object('score', v, 'other', v) END)
FROM generate_series(1, 20000) i
CROSS JOIN LATERAL (SELECT CASE WHEN i <= 8192 THEN 1000 WHEN i <= 8197 THEN i - 8192 ELSE 2000 END) s(v);
SET sift.test_create_format1 = off;
CREATE INDEX events_idx ON events USING sift_col (id, doc)
	WITH (key_order = 'id', paths = 'doc.k float8, doc.metrics.* float8');
RESET sift.test_create_format1;
VACUUM (FREEZE, ANALYZE) events;

\set float_leaf 'SELECT id, (doc -> ''k'')::int4 AS score FROM events ORDER BY 2 LIMIT 5'
\set map_member 'SELECT id, (doc -> ''metrics'' -> ''score'')::int4 AS score FROM events ORDER BY 2 LIMIT 5'
\set map_missing 'SELECT id, (doc -> ''metrics'' -> ''score'')::int4 AS score FROM events ORDER BY 2 NULLS FIRST, 1 LIMIT 5'
SELECT jo_check(:'float_leaf') AS float_leaf, jo_check(:'map_member') AS map_member, jo_check(:'map_missing') AS map_missing;
:float_leaf;
:map_member;
:map_missing;
DROP TABLE events;

DROP TABLE jo_c, jo_u, jo_t, jo_q, jo_dim, jo_repro_f2, jo_repro_f1, jo_repro_tbl_f2, jo_repro_tbl_f1;
DROP FUNCTION jo_check(text), jo_run(text, bool);
DROP EXTENSION pg_sift_helpers;
DROP EXTENSION pg_sift_test, pg_sift;
