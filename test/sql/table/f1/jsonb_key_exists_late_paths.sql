-- Format 1 sift_table JSONB key-exists FILTER (S113-14) and late-declared JSONB
-- paths over segments written before the declaration (T35): answers match stock
-- PostgreSQL across object, array, string, JSON null, type-mismatch and SQL NULL
-- rows, and plans use Sift Aggregate on both F1 and F2 tables.
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
SET cpu_tuple_cost = 0.5;

CREATE FUNCTION jf_plan(q text) RETURNS text LANGUAGE plpgsql AS $$
DECLARE l text;
BEGIN
	PERFORM set_config('sift.enable_agg', 'on', true);
	FOR l IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
		IF l ~ 'Custom Scan \(Sift (Aggregate|Ordered Scan|Streaming Aggregate|Two-Level Aggregate|Top-N|Window|Distinct On|Join Filter|Hash Join|As-Of Join|Join Key Aggregate|Scope Scan|Scope Summary)\)' THEN
			RETURN 'SiftAgg';
		END IF;
	END LOOP;
	RETURN 'normal';
END $$;

-- Part 1: FILTER (WHERE doc ? 'flag') and WHERE doc ? 'flag' on F1 sift_table
-- covering object with key, JSON null, missing key, array holding key, string
-- root holding key, type mismatch, and SQL NULL.
CREATE TABLE jf_src AS
SELECT i AS id,
       CASE i % 7
           WHEN 0 THEN NULL
           WHEN 1 THEN '{"score": 10.5}'
           WHEN 2 THEN '["flag", "other"]'
           WHEN 3 THEN '"flag"'
           WHEN 4 THEN '{"score": 2.5, "flag": null}'
           WHEN 5 THEN '{"score": "bad", "flag": 123}'
           ELSE jsonb_build_object('score', (i % 100)::float8, 'flag', 'y')
       END::jsonb AS doc
FROM generate_series(1, 3000) i;

SET sift.test_create_format1 = on;
CREATE TABLE jf_t1 (id int, doc jsonb) USING sift_table;
SELECT sift.table_set_paths('jf_t1', 'doc', 'doc.score float8, doc.flag text') IS NOT NULL AS set_t1;
INSERT INTO jf_t1 SELECT * FROM jf_src;
VACUUM FULL jf_t1;
ANALYZE jf_t1;

-- Also verify F2 parity on the exact same table and queries.
RESET sift.test_create_format1;
CREATE TABLE jf_t2 (id int, doc jsonb) USING sift_table;
SELECT sift.table_set_paths('jf_t2', 'doc', 'doc.score float8, doc.flag text') IS NOT NULL AS set_t2;
INSERT INTO jf_t2 SELECT * FROM jf_src;
VACUUM FULL jf_t2;
ANALYZE jf_t2;

CREATE TEMP TABLE jf_q (ord serial, label text, q text);
INSERT INTO jf_q (label, q) VALUES
	('filter_key_exists',
	 'SELECT sum((doc ->> ''score'')::float8) FILTER (WHERE doc ? ''flag'') AS total, count(*) FILTER (WHERE doc ? ''flag'') AS n FROM @T WHERE id % 7 <> 5'),
	('filter_key_exists_all_shapes',
	 'SELECT count(*) FILTER (WHERE doc ? ''flag'') AS n_has, count(*) FILTER (WHERE NOT (doc ? ''flag'')) AS n_not FROM @T'),
	('filter_key_exists_any_all',
	 'SELECT count(*) FILTER (WHERE doc ?| ARRAY[''flag'', ''missing'']) AS n_any, count(*) FILTER (WHERE doc ?& ARRAY[''flag'', ''score'']) AS n_all FROM @T'),
	('where_key_exists_count',
	 'SELECT count(*) FROM @T WHERE doc ? ''flag''');

SELECT ord, label,
       jf_plan(replace(q, '@T', 'jf_t1')) AS f1_plan,
       jf_plan(replace(q, '@T', 'jf_t2')) AS f2_plan,
       sift_helpers.rows_agg(replace(q, '@T', 'jf_t1'), true) IS NOT DISTINCT FROM sift_helpers.rows_agg(replace(q, '@T', 'jf_src'), false) AS f1_same,
       sift_helpers.rows_agg(replace(q, '@T', 'jf_t2'), true) IS NOT DISTINCT FROM sift_helpers.rows_agg(replace(q, '@T', 'jf_src'), false) AS f2_same
FROM jf_q ORDER BY ord;

-- Part 2: Late-declared JSONB paths on F1 sift_table (rows written and vacuumed
-- BEFORE sift.table_set_paths, plus mixed old + new segments + write buffer).
SET sift.test_create_format1 = on;
CREATE TABLE jf_late (id int, grp int, doc jsonb) USING sift_table;
INSERT INTO jf_late
SELECT i, i % 5,
       CASE i % 6
           WHEN 0 THEN NULL
           WHEN 1 THEN '{"a": null, "m": 1.5}'
           WHEN 2 THEN '["a"]'
           WHEN 3 THEN '"a"'
           WHEN 4 THEN '{"a": 42, "m": 2.5}'
           ELSE jsonb_build_object('a', 'v' || (i % 4), 'm', (i % 10)::float8)
       END::jsonb
FROM generate_series(1, 3000) i;
VACUUM jf_late;
ANALYZE jf_late;

-- Declare paths AFTER segments already exist on disk.
SELECT sift.table_set_paths('jf_late', 'doc', 'doc->a text, doc->m float8') IS NOT NULL AS late_declared;

-- Query on purely pre-declaration segments.
SELECT 'pre_decl_group' AS phase,
       jf_plan('SELECT doc->>''a'', count(*) FROM jf_late GROUP BY 1') AS plan,
       sift_helpers.rows_agg('SELECT doc->>''a'', count(*) FROM jf_late GROUP BY 1', true)
           IS NOT DISTINCT FROM
       sift_helpers.rows_agg('SELECT doc->>''a'', count(*) FROM jf_late GROUP BY 1', false) AS same;

SELECT 'pre_decl_where_text' AS phase,
       jf_plan('SELECT doc->>''a'', count(*), sum((doc->>''m'')::float8) FROM jf_late WHERE doc->>''a'' = ''v1'' GROUP BY 1') AS plan,
       sift_helpers.rows_agg('SELECT doc->>''a'', count(*), sum((doc->>''m'')::float8) FROM jf_late WHERE doc->>''a'' = ''v1'' GROUP BY 1', true)
           IS NOT DISTINCT FROM
       sift_helpers.rows_agg('SELECT doc->>''a'', count(*), sum((doc->>''m'')::float8) FROM jf_late WHERE doc->>''a'' = ''v1'' GROUP BY 1', false) AS same;

SELECT 'pre_decl_typeof' AS phase,
       jf_plan('SELECT jsonb_typeof(doc->''a''), count(*) FROM jf_late GROUP BY 1') AS plan,
       sift_helpers.rows_agg('SELECT jsonb_typeof(doc->''a''), count(*) FROM jf_late GROUP BY 1', true)
           IS NOT DISTINCT FROM
       sift_helpers.rows_agg('SELECT jsonb_typeof(doc->''a''), count(*) FROM jf_late GROUP BY 1', false) AS same;

SELECT 'pre_decl_key_exists' AS phase,
       jf_plan('SELECT count(*) FILTER (WHERE doc ? ''a'') FROM jf_late') AS plan,
       sift_helpers.rows_agg('SELECT count(*) FILTER (WHERE doc ? ''a'') FROM jf_late', true)
           IS NOT DISTINCT FROM
       sift_helpers.rows_agg('SELECT count(*) FILTER (WHERE doc ? ''a'') FROM jf_late', false) AS same;

-- Add a new segment + write buffer rows AFTER declaration (mixed old + new).
INSERT INTO jf_late
SELECT 10000 + i, i % 5,
       jsonb_build_object('a', 'v' || (i % 4), 'm', (i % 7)::float8)
FROM generate_series(1, 500) i;
VACUUM jf_late;
INSERT INTO jf_late VALUES (20001, 1, '{"a": "wb", "m": 9.5}'), (20002, 2, '{"a": 99, "m": 1.0}');
ANALYZE jf_late;

SELECT 'mixed_group' AS phase,
       jf_plan('SELECT doc->>''a'', count(*), sum((doc->>''m'')::float8) FROM jf_late GROUP BY 1') AS plan,
       sift_helpers.rows_agg('SELECT doc->>''a'', count(*), sum((doc->>''m'')::float8) FROM jf_late GROUP BY 1', true)
           IS NOT DISTINCT FROM
       sift_helpers.rows_agg('SELECT doc->>''a'', count(*), sum((doc->>''m'')::float8) FROM jf_late GROUP BY 1', false) AS same;

SELECT 'mixed_where_range' AS phase,
       jf_plan('SELECT count(*), sum((doc->>''m'')::float8) FROM jf_late WHERE (doc->>''m'')::float8 >= 2.0') AS plan,
       sift_helpers.rows_agg('SELECT count(*), sum((doc->>''m'')::float8) FROM jf_late WHERE (doc->>''m'')::float8 >= 2.0', true)
           IS NOT DISTINCT FROM
       sift_helpers.rows_agg('SELECT count(*), sum((doc->>''m'')::float8) FROM jf_late WHERE (doc->>''m'')::float8 >= 2.0', false) AS same;

SELECT 'mixed_key_exists' AS phase,
       jf_plan('SELECT count(*) FILTER (WHERE doc ? ''a''), sum((doc->>''m'')::float8) FILTER (WHERE doc ? ''a'') FROM jf_late') AS plan,
       sift_helpers.rows_agg('SELECT count(*) FILTER (WHERE doc ? ''a''), sum((doc->>''m'')::float8) FILTER (WHERE doc ? ''a'') FROM jf_late', true)
           IS NOT DISTINCT FROM
       sift_helpers.rows_agg('SELECT count(*) FILTER (WHERE doc ? ''a''), sum((doc->>''m'')::float8) FILTER (WHERE doc ? ''a'') FROM jf_late', false) AS same;

-- After VACUUM FULL, all segments have the path leaves materialized.
VACUUM FULL jf_late;
ANALYZE jf_late;

SELECT 'after_vacfull_group' AS phase,
       jf_plan('SELECT doc->>''a'', count(*), sum((doc->>''m'')::float8) FROM jf_late GROUP BY 1') AS plan,
       sift_helpers.rows_agg('SELECT doc->>''a'', count(*), sum((doc->>''m'')::float8) FROM jf_late GROUP BY 1', true)
           IS NOT DISTINCT FROM
       sift_helpers.rows_agg('SELECT doc->>''a'', count(*), sum((doc->>''m'')::float8) FROM jf_late GROUP BY 1', false) AS same;

RESET sift.test_create_format1;
DROP TABLE jf_late, jf_t2, jf_t1, jf_src, jf_q;
DROP FUNCTION jf_plan(text);
DROP EXTENSION pg_sift_helpers;
