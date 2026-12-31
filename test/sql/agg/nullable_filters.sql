-- Conditions of the nullable input of an outer join (a calendar LEFT JOIN a derived table) that are tests of the rows' arrays: an EXISTS
-- over the elements, written with a sub-select that PostgreSQL pulls up, a jsonpath test, and the aggregate filters that read them.
-- Verified across all 4 format/AM flavors (F2/F1 x sift_col/sift_table).
CREATE EXTENSION pg_sift_helpers;
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;

CREATE TABLE dates (day date PRIMARY KEY);
INSERT INTO dates SELECT d::date FROM generate_series('2026-01-01'::date, '2026-01-20', '1 day') d;
CREATE TABLE dim_a (id int PRIMARY KEY, kind text);
INSERT INTO dim_a SELECT i, CASE WHEN i % 2 = 0 THEN 'a' ELSE 'b' END FROM generate_series(1, 50) i;
CREATE TABLE facts_src (id int, day date, dim_a_id int, deleted_at timestamp, doc jsonb, notes jsonb);
INSERT INTO facts_src
SELECT i, '2026-01-01'::date + (i % 15), 1 + i % 60, CASE WHEN i % 17 = 0 THEN now() END,
       CASE WHEN i % 19 = 0 THEN NULL WHEN i % 13 = 0 THEN '{"items": []}'::jsonb WHEN i % 29 = 0 THEN '{}'::jsonb
            ELSE jsonb_build_object('items', jsonb_build_array(
                   jsonb_build_object('name', 'x', 'tag', (ARRAY['hot', 'cold', 'dry'])[1 + i % 3], 'score', CASE WHEN i % 7 = 0 THEN NULL ELSE i % 10 END),
                   jsonb_build_object('name', 'y', 'tag', (ARRAY['hot', 'cold', 'dry'])[1 + (i / 3) % 3], 'score', i % 5))) END,
       CASE WHEN i % 5 = 0 THEN NULL WHEN i % 5 = 1 THEN '[]'::jsonb
            WHEN i % 5 = 2 THEN '[{"type": "type_a"}]'::jsonb ELSE '[{"type": "actor"}, {"type": "type_a"}]'::jsonb END
FROM generate_series(1, 6000) i;

SELECT flavor, rel FROM sift_helpers.make_twins(
	'facts_src', 'id, day, dim_a_id, deleted_at, doc, notes',
	'{"paths": "doc.items[]{name text, tag text, score float8}, notes[]{type text}"}',
	prefix => 'facts'
) ORDER BY flavor;
ANALYZE dates, dim_a;

-- An EXISTS over the elements that PostgreSQL pulls up from a sub-select of its own (the sub-plan keeps the function with the dead entry of the sub-select before it).
SELECT sift_helpers.assert_parity(
	'pulled-up lateral exists',
	$q$SELECT e.kind, count(*) AS n
	   FROM @T f JOIN dim_a e ON e.id = f.dim_a_id
	   WHERE EXISTS (SELECT * FROM LATERAL (SELECT tag AS t, score FROM jsonb_to_recordset(f.doc -> 'items') AS o(name text, tag text, score float8) WHERE o.score IS NOT NULL) o WHERE o.t IN ('hot'))
	   GROUP BY 1$q$,
	ARRAY['f2_col', 'f1_col', 'f2_tbl', 'f1_tbl'],
	'pushed'
);
-- The same test as the condition of the derived table of a calendar join, with a jsonpath test of its rows computed inside it and read by aggregate filters.
SELECT sift_helpers.assert_parity(
	'calendar derived exists and jsonpath',
	$q$SELECT d.day, count(DISTINCT f.id) AS n, count(DISTINCT f.id) FILTER (WHERE f.type_a IS TRUE) AS type_a
	   FROM dates d LEFT JOIN (
	     SELECT f.id, f.day, jsonb_path_exists(f.notes, '$[*] ? (@.type == "type_a")') AS type_a
	     FROM @T f JOIN dim_a e ON e.id = f.dim_a_id
	     WHERE f.deleted_at IS NULL
	       AND EXISTS (SELECT * FROM LATERAL (SELECT tag AS t, score FROM jsonb_to_recordset(f.doc -> 'items') AS o(name text, tag text, score float8) WHERE o.score IS NOT NULL) o WHERE o.t IN ('hot'))
	   ) f ON f.day = d.day
	   GROUP BY 1$q$,
	ARRAY['f2_col', 'f1_col', 'f2_tbl', 'f1_tbl'],
	'normal'
);
-- A jsonpath test as the condition of the derived table and as the filter of an aggregate, over days that have no row.
-- A table of format 1 has no column that answers it: the scan would read each row from the heap again, and PostgreSQL's plan is cheaper.
SELECT sift_helpers.assert_parity(
	'calendar derived jsonpath filter',
	$q$SELECT d.day, count(DISTINCT f.id) AS n, count(DISTINCT f.id) FILTER (WHERE f.actor IS TRUE) AS actor
	   FROM dates d LEFT JOIN (
	     SELECT f.id, f.day, jsonb_path_exists(f.notes, '$[*] ? (@.type == "actor")') AS actor
	     FROM @T f
	     WHERE f.deleted_at IS NULL AND jsonb_path_exists(f.notes, '$[*] ? (@.type == "type_a")')
	   ) f ON f.day = d.day
	   GROUP BY 1$q$,
	flavors,
	plan
) FROM (VALUES (ARRAY['f2_col', 'f1_col', 'f2_tbl'], 'pushed'), (ARRAY['f1_tbl'], 'normal')) AS expected(flavors, plan);
-- A computed test that is true for an absent input is NULL for the calendar's empty days, as the placeholder of the nullable input is: the scan runs it.
SELECT sift_helpers.assert_parity(
	'calendar absent input null flag (col plan)',
	$q$SELECT d.day, count(*) FILTER (WHERE f.none IS TRUE) AS n
	   FROM dates d LEFT JOIN (SELECT f.id, f.day, f.notes IS NULL AS none FROM @T f) f ON f.day = d.day
	   GROUP BY 1$q$,
	ARRAY['f2_col', 'f1_col'],
	'pushed'
);
SELECT sift_helpers.assert_parity(
	'calendar absent input null flag (all 4)',
	$q$SELECT d.day, count(*) FILTER (WHERE f.none IS TRUE) AS n
	   FROM dates d LEFT JOIN (SELECT f.id, f.day, f.notes IS NULL AS none FROM @T f) f ON f.day = d.day
	   GROUP BY 1$q$,
	ARRAY['f2_col', 'f1_col', 'f2_tbl', 'f1_tbl']
);

DROP TABLE facts_f2_col, facts_f1_col, facts_f2_tbl, facts_f1_tbl, facts_src, dim_a, dates;
DROP EXTENSION pg_sift_helpers;
