-- PostgreSQL 17 raises when casting a JSON null to a number or boolean. A direct leaf cast keeps the native plan there. The map scan evaluates a JSON null
-- member in PostgreSQL, and the text extraction `->>` yields SQL NULL on both versions.
-- Every result below is the same with the scan off and on; the columns say what differs by version: `scan` (pushed as the version allows) and `raises`.
CREATE EXTENSION pg_sift;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE docs (id int, doc jsonb);
INSERT INTO docs
SELECT i, CASE i % 5 WHEN 0 THEN '{"k": null, "c": 1}'::jsonb WHEN 1 THEN '{"k": 2.5, "c": 2}'::jsonb WHEN 2 THEN '{"c": 3}'::jsonb ELSE jsonb_build_object('k', i % 7, 'c', i % 4) END
FROM generate_series(1, 20000) i;
CREATE INDEX docs_col ON docs USING sift_col (id, doc) WITH (paths = 'doc.k float8, doc.c float8');
CREATE TABLE dim_b AS TABLE docs;
CREATE INDEX members_col ON dim_b USING sift_col (id, doc) WITH (paths = 'doc.* float8');
VACUUM (FREEZE, ANALYZE) docs;
VACUUM (FREEZE, ANALYZE) dim_b;
-- The result, or the SQLSTATE, with the scan off and on. on: the table scans are off, so a Custom Scan (SiftAgg) runs when the query is one it can run.
CREATE FUNCTION outcome(q text, enabled bool) RETURNS text LANGUAGE plpgsql AS $$
DECLARE result text;
BEGIN
  PERFORM set_config('sift.enable_agg', enabled::text, true);
  PERFORM set_config(s, (NOT enabled)::text, true) FROM unnest(ARRAY['enable_seqscan', 'enable_indexscan', 'enable_bitmapscan', 'enable_indexonlyscan']) s;
  EXECUTE 'SELECT coalesce(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text)::text, ''no rows'') FROM (' || q || ') t' INTO result;
  RETURN result;
EXCEPTION WHEN OTHERS THEN RETURN 'error ' || SQLSTATE;
END $$;
CREATE FUNCTION runs_in_scan(q text) RETURNS bool LANGUAGE plpgsql AS $$
DECLARE line text; found bool := false;
BEGIN
  PERFORM set_config(s, 'false', true) FROM unnest(ARRAY['enable_seqscan', 'enable_indexscan', 'enable_bitmapscan', 'enable_indexonlyscan']) s;
  FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP found := found OR line ~ 'Custom Scan \(Sift (Aggregate|Ordered Scan|Streaming Aggregate|Two-Level Aggregate|Top-N|Window|Distinct On|Join Filter|Hash Join|As-Of Join|Join Key Aggregate|Scope Scan|Scope Summary)\)'; END LOOP;
  RETURN found;
END $$;
-- jnull marks a cast that reaches a JSON null. pg17_native marks a cast that stays in the native plan on PostgreSQL 17.
CREATE FUNCTION check_query(name text, q text, jnull bool, pg17_native bool DEFAULT true) RETURNS TABLE (label text, scan bool, same bool, raises bool) LANGUAGE plpgsql AS $$
DECLARE old bool := current_setting('server_version_num')::int < 180000;
BEGIN
  RETURN QUERY SELECT name, runs_in_scan(q) = NOT (pg17_native AND old), outcome(q, false) = outcome(q, true), (outcome(q, true) = 'error 22023') = (jnull AND old);
END $$;
SELECT * FROM check_query('cast of a path', $q$SELECT id % 3 AS g, count(*) AS n, sum((doc -> 'k')::float8) AS total FROM docs GROUP BY 1$q$, true);
SELECT * FROM check_query('cast of a member', $q$SELECT r.key, count(*) AS n, sum(CAST(r.value AS float)) AS total FROM dim_b, jsonb_each(doc) r GROUP BY 1$q$, true, false);
SELECT * FROM check_query('integer cast of a member', $q$SELECT r.key, sum(r.value::int) AS total FROM dim_b LEFT JOIN LATERAL jsonb_each(doc) r ON r.key = 'k' GROUP BY 1$q$, true, false);
SELECT * FROM check_query('integer cast of an absent member', $q$SELECT r.key, sum(r.value::int) AS total FROM dim_b LEFT JOIN LATERAL jsonb_each(doc) r ON r.key = 'missing' GROUP BY 1$q$, false, false);
SELECT * FROM check_query('integer cast of a path', $q$SELECT id % 3 AS g, sum((doc -> 'k')::int) AS total FROM docs GROUP BY 1$q$, true);
-- the text of the value is NULL for a JSON null in every version
SELECT * FROM check_query('text cast of a path', $q$SELECT count(*) AS n, sum((doc ->> 'k')::float8) AS total FROM docs$q$, false, false);
-- a leaf without a JSON null (a missing key is a NULL that raises nowhere) gives the rows of the normal plan
SELECT * FROM check_query('cast of a leaf without one', $q$SELECT id % 3 AS g, count(*) AS n, sum((doc -> 'c')::float8) AS total FROM docs GROUP BY 1$q$, false);
SELECT * FROM check_query('integer cast, leaf without one', $q$SELECT id % 3 AS g, sum((doc -> 'c')::int) AS total FROM docs GROUP BY 1$q$, false);
-- a write buffer of rows with and without a JSON null: a cast that raises before 18 for the rows with one
CREATE TABLE late (id int, doc jsonb);
INSERT INTO late SELECT i, jsonb_build_object('c', i % 4) FROM generate_series(1, 20000) i;
CREATE INDEX late_col ON late USING sift_col (id, doc) WITH (paths = 'doc.c float8');
VACUUM (FREEZE, ANALYZE) late;
SELECT * FROM check_query('segments only', $q$SELECT count(*) AS n, sum((doc -> 'c')::float8) AS total FROM late$q$, false);
INSERT INTO late VALUES (20001, '{"c": 5}');
SELECT * FROM check_query('clean write buffer', $q$SELECT count(*) AS n, sum((doc -> 'c')::float8) AS total FROM late$q$, false);
INSERT INTO late VALUES (20002, '{"c": null}');
SELECT * FROM check_query('write buffer', $q$SELECT count(*) AS n, sum((doc -> 'c')::float8) AS total FROM late$q$, true);
SELECT sift.col_promote('late_col');
SELECT * FROM check_query('promoted', $q$SELECT count(*) AS n, sum((doc -> 'c')::float8) AS total FROM late$q$, true);
-- the zones the flag is in are the chunks' own
SELECT sift.col_verify('docs_col'), sift.col_verify('late_col');
-- a sift_table: the same, its write buffer included
CREATE TABLE tdocs (id int, doc jsonb) USING sift_table;
SELECT sift.table_set_paths('tdocs', 'doc', 'doc.k float8');
INSERT INTO tdocs SELECT id, doc FROM docs;
VACUUM tdocs;
SELECT * FROM check_query('table', $q$SELECT id % 3 AS g, count(*) AS n, sum((doc -> 'k')::float8) AS total FROM tdocs GROUP BY 1$q$, true);
-- a string is no number: the scan raises as the cast does, from the write buffer and from the chunks
INSERT INTO tdocs VALUES (0, '{"k": "7"}');
SELECT runs_in_scan(q) = (current_setting('server_version_num')::int >= 180000) AS scan, outcome(q, true) AS raised, outcome(q, false) = outcome(q, true) AS same
FROM (VALUES ($q$SELECT id % 3 AS g, sum((doc -> 'k')::float8) AS total FROM tdocs GROUP BY 1$q$)) v(q);
VACUUM tdocs;
SELECT runs_in_scan(q) = (current_setting('server_version_num')::int >= 180000) AS scan, outcome(q, true) AS raised, outcome(q, false) = outcome(q, true) AS same
FROM (VALUES ($q$SELECT sum((doc -> 'k')::float8) AS total FROM tdocs$q$)) v(q);
-- an integer path: its leaf holds the integers, the cast converts the values it keeps aside (2.5 rounds, a JSON null) as PostgreSQL's does, and raises for a string
CREATE TABLE idocs (id int, doc jsonb);
INSERT INTO idocs SELECT id, doc FROM docs;
INSERT INTO idocs VALUES (-1, '{"k": 3.0}'), (-2, '{"k": 99999999999}');
CREATE INDEX idocs_col ON idocs USING sift_col (id, doc) WITH (paths = 'doc.k int4');
VACUUM (FREEZE, ANALYZE) idocs;
SELECT * FROM check_query('integer path', $q$SELECT (doc -> 'k')::int AS k, count(*) AS n FROM idocs WHERE id <> -2 GROUP BY 1$q$, true);
SELECT * FROM check_query('integer path, wider cast', $q$SELECT (doc -> 'k')::int8 AS k, count(*) AS n FROM idocs GROUP BY 1$q$, true);
SELECT * FROM check_query('integer path, out of range', $q$SELECT (doc -> 'k')::int AS k, count(*) AS n FROM idocs GROUP BY 1$q$, true);
INSERT INTO idocs VALUES (-3, '{"k": "7"}');
SELECT runs_in_scan(q) = (current_setting('server_version_num')::int >= 180000) AS scan, outcome(q, true) AS raised, outcome(q, false) = outcome(q, true) AS same
FROM (VALUES ($q$SELECT (doc -> 'k')::int8 AS k, count(*) AS n FROM idocs WHERE id <> -2 GROUP BY 1$q$)) v(q);
-- a bool path: its leaf holds the booleans, a JSON null casts as PostgreSQL's does, and a value of another JSON type raises. The leaf's values are read with
-- the exceptions of their rows, which a Format 2 store keeps
DO $$ BEGIN
	IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN
		PERFORM set_config('sift.test_create_format1', 'off', false);
	END IF;
END $$;
CREATE TABLE bdocs (id int, doc jsonb);
INSERT INTO bdocs SELECT i, CASE i % 4 WHEN 0 THEN '{"ok": null}'::jsonb WHEN 1 THEN '{}'::jsonb ELSE jsonb_build_object('ok', i % 3 = 0) END FROM generate_series(1, 20000) i;
CREATE INDEX bdocs_col ON bdocs USING sift_col (id, doc) WITH (paths = 'doc.ok bool');
VACUUM (FREEZE, ANALYZE) bdocs;
SELECT * FROM check_query('bool path', $q$SELECT count(*) AS n, sum(id) AS s FROM bdocs WHERE (doc -> 'ok')::bool$q$, true);
SELECT * FROM check_query('bool path, grouped', $q$SELECT (doc -> 'ok')::bool AS ok, count(*) AS n FROM bdocs GROUP BY 1$q$, true);
INSERT INTO bdocs VALUES (-1, '{"ok": "yes"}');
SELECT runs_in_scan(q) = (current_setting('server_version_num')::int >= 180000) AS scan, outcome(q, true) AS raised, outcome(q, false) = outcome(q, true) AS same
FROM (VALUES ($q$SELECT count(*) AS n FROM bdocs WHERE (doc -> 'ok')::bool$q$)) v(q);
DROP FUNCTION check_query(text, text, bool, bool), outcome(text, bool), runs_in_scan(text);
DROP TABLE docs, dim_b, late, tdocs, idocs, bdocs;
DROP EXTENSION pg_sift;
