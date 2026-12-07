-- EXISTS over the elements of an array that reads a column of a joined table (or a lookup per element) is a test of the joined tuples:
-- PostgreSQL cannot pull it up, the scan resolves each distinct element once against the lookup and keeps the rows with one that passes.
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
CREATE TABLE dim_a (id int PRIMARY KEY, kind text);
INSERT INTO dim_a SELECT i, CASE WHEN i % 7 = 0 THEN NULL WHEN i % 2 = 0 THEN 'a' ELSE 'b' END FROM generate_series(0, 48) i;
CREATE TABLE mappings (kind text, category text, val text, derived_category text, derived_val text);
INSERT INTO mappings VALUES ('a', 'catg_l', '', 'catg_j', NULL), ('a', 'catg_l', '', 'duplicate', NULL), ('b', 'catg_l', '', 'catg_k', NULL),
 ('b', 'catg_a', 'x', 'catg_b', 'catg_i'), ('a', 'nul', NULL, 'never', NULL), ('a', 'catg_a', 'x', NULL, NULL), (NULL, 'catg_l', '', 'catg_j', NULL);
CREATE TABLE dates (day date PRIMARY KEY);
INSERT INTO dates SELECT d::date FROM generate_series('2026-01-01'::date, '2026-01-12', '1 day') d;
CREATE TABLE facts (id int, dim_a_id int, day date, document jsonb, metrics jsonb, payload text);
INSERT INTO facts
SELECT i, i % 52, '2026-01-01'::date + (i % 9),
 CASE WHEN i % 29 = 0 THEN NULL
      WHEN i % 31 = 0 THEN '{}'::jsonb
      ELSE jsonb_build_object('parts', CASE WHEN i % 7 = 0 THEN '[]'::jsonb
   WHEN i % 3 = 0 THEN '[{"category":"catg_l","val":"","dir_a":"up","score":8}]'::jsonb
   ELSE '[{"category":"catg_l","val":"","dir_a":"up","score":9},{"category":"catg_a","val":"x","dir_a":"down","score":3},{"category":"zzz","val":"","dir_a":"flat","score":null},{"category":"nul","val":null,"dir_a":"flat","score":1}]'::jsonb END)
   || CASE WHEN i % 5 = 0 THEN '{"flag_a":false}'::jsonb WHEN i % 11 = 0 THEN '{"flag_a":null}'::jsonb WHEN i % 13 = 0 THEN '{"flag_a":true}'::jsonb ELSE '{}'::jsonb END END,
 CASE WHEN i % 17 = 0 THEN '{}'::jsonb ELSE jsonb_build_object('m_total', i % 11, 'catg_j_catg_i', (i * 3) % 11) END,
 repeat('payload', 30)
FROM generate_series(1, 30000) i;
CREATE INDEX facts_col ON facts USING sift_col (id, dim_a_id, day, document, metrics, jsonb_exists(document, 'flag_a'))
 WITH (paths = 'document.parts[]{category text,val text,score float8,dir_a text}, metrics.* float8');
VACUUM (FREEZE, ANALYZE) facts;
ANALYZE dates;
ANALYZE dim_a;
ANALYZE mappings;
\ir test/common/sql/agg/check_query.sql
-- The lookup-per-element shape: a lookup per element chosen by the entity's kind, the unmapped category of a document that is not mapped, the element's own otherwise.
SELECT * FROM check_query($q$
 SELECT e.kind, count(*) AS n, avg(f.id) AS mean FROM facts f JOIN dim_a e ON e.id = f.dim_a_id
 WHERE EXISTS (SELECT 1 FROM LATERAL (
   SELECT (CASE WHEN jsonb_exists(f.document, 'flag_a') THEN o.category ELSE m.derived_category END) AS category
   FROM jsonb_to_recordset(f.document -> 'parts') AS o(category text, val text, score float8, dir_a text)
   LEFT JOIN LATERAL (SELECT lm.derived_category FROM mappings lm WHERE lm.kind = e.kind AND lm.category = o.category AND lm.val = o.val
     AND lm.derived_category IS NOT NULL AND NOT jsonb_exists(f.document, 'flag_a') LIMIT 1) m ON true
   WHERE o.score IS NOT NULL) x WHERE x.category IN ('catg_j', 'catg_b'))
 GROUP BY e.kind
$q$);
-- Another element condition beside it, and the aggregates over the filtered rows.
SELECT * FROM check_query($q$
 SELECT e.kind, count(*) AS n, count(DISTINCT f.id) AS items, sum(f.id) AS total FROM facts f JOIN dim_a e ON e.id = f.dim_a_id
 WHERE f.id > 100 AND EXISTS (SELECT 1 FROM LATERAL (
   SELECT (CASE WHEN jsonb_exists(f.document, 'flag_a') THEN o.category ELSE m.derived_category END) AS category, o.dir_a
   FROM jsonb_to_recordset(f.document -> 'parts') AS o(category text, val text, score float8, dir_a text)
   LEFT JOIN LATERAL (SELECT lm.derived_category FROM mappings lm WHERE lm.kind = e.kind AND lm.category = o.category AND lm.val = o.val
     AND lm.derived_category IS NOT NULL AND NOT jsonb_exists(f.document, 'flag_a') LIMIT 1) m ON true
   WHERE o.score IS NOT NULL) x WHERE x.category IN ('catg_j') AND x.dir_a IN ('up', 'flat'))
 GROUP BY e.kind
$q$);
-- The element is compared with a column of the joined table, without a lookup.
SELECT * FROM check_query($q$
 SELECT e.kind, count(*) AS n FROM facts f JOIN dim_a e ON e.id = f.dim_a_id
 WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.document -> 'parts') AS o(category text, val text, score float8, dir_a text)
   WHERE o.score IS NOT NULL AND o.category = CASE e.kind WHEN 'a' THEN 'catg_l' ELSE 'catg_a' END)
 GROUP BY e.kind
$q$);
-- Two of them, and a count of the elements of another array of the same rows (the tuples repeat the row).
SELECT * FROM check_query($q$
 SELECT r.key, count(*) AS n, avg(r.value::float8) AS mean FROM facts f JOIN dim_a e ON e.id = f.dim_a_id CROSS JOIN LATERAL jsonb_each(f.metrics) r
 WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.document -> 'parts') AS o(category text, val text, score float8, dir_a text)
   WHERE o.category = CASE e.kind WHEN 'a' THEN 'catg_l' ELSE 'catg_a' END)
   AND EXISTS (SELECT 1 FROM jsonb_to_recordset(f.document -> 'parts') AS o(category text, val text, score float8, dir_a text)
   WHERE o.dir_a = CASE e.kind WHEN 'a' THEN 'up' ELSE 'down' END)
 GROUP BY r.key
$q$);
-- The entities with no row, the ones with a NULL kind and the documents with no array: the same rows as PostgreSQL's.
SELECT * FROM check_query($q$
 SELECT e.id IS NULL AS no_entity, e.kind, count(*) AS n FROM facts f LEFT JOIN dim_a e ON e.id = f.dim_a_id
 WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.document -> 'parts') AS o(category text, val text, score float8, dir_a text)
   WHERE o.category = 'catg_l' AND (e.kind IS NULL OR o.dir_a <> 'down'))
 GROUP BY 1, 2
$q$);
-- The test in the nullable input of a preserved side: the buckets that no row reaches stay.
SELECT * FROM check_query($q$
 SELECT d.day, count(DISTINCT f.id) AS n, avg(f.id) AS mean FROM dates d
 LEFT JOIN (SELECT f.id, f.day FROM facts f JOIN dim_a e ON e.id = f.dim_a_id
   WHERE f.id % 4 <> 3 AND EXISTS (SELECT 1 FROM jsonb_to_recordset(f.document -> 'parts') AS o(category text, val text, score float8, dir_a text)
     WHERE o.category = CASE e.kind WHEN 'a' THEN 'catg_l' ELSE 'catg_a' END)) f ON f.day = d.day
 GROUP BY d.day
$q$);
-- A day whose rows all fail the test is a day of no match: the test runs before the calendar's day is matched.
SELECT * FROM check_query($q$
 SELECT d.day, count(DISTINCT f.id) AS n, count(f.kind) AS k FROM dates d
 LEFT JOIN (SELECT f.id, f.day, e.kind FROM facts f JOIN dim_a e ON e.id = f.dim_a_id
   WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.document -> 'parts') AS o(category text, val text, score float8, dir_a text)
     WHERE o.category = CASE e.kind WHEN 'a' THEN 'catg_l' ELSE 'catg_a' END AND o.score > CASE WHEN f.day = '2026-01-03' THEN 100 ELSE 0 END)) f ON f.day = d.day
 GROUP BY d.day
$q$);
-- A calendar without a unique day: a row that passed the test matches each of its copies.
CREATE TABLE days_dup AS SELECT day FROM dates UNION ALL SELECT day FROM dates WHERE day < '2026-01-04';
ANALYZE days_dup;
SELECT * FROM check_query($q$
 SELECT d.day, count(f.id) AS n, sum(f.id) AS total FROM days_dup d
 LEFT JOIN (SELECT f.id, f.day FROM facts f JOIN dim_a e ON e.id = f.dim_a_id
   WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.document -> 'parts') AS o(category text, val text, score float8, dir_a text)
     WHERE o.category = CASE e.kind WHEN 'a' THEN 'catg_l' ELSE 'catg_a' END)) f ON f.day = d.day
 GROUP BY d.day
$q$);
-- NOT EXISTS, and an EXISTS inside an aggregate's FILTER, stay with PostgreSQL.
SELECT * FROM check_query($q$
 SELECT e.kind, count(*) AS n FROM facts f JOIN dim_a e ON e.id = f.dim_a_id
 WHERE NOT EXISTS (SELECT 1 FROM jsonb_to_recordset(f.document -> 'parts') AS o(category text, val text, score float8, dir_a text)
   WHERE o.category = CASE e.kind WHEN 'a' THEN 'catg_l' ELSE 'catg_a' END)
 GROUP BY e.kind
$q$);
SELECT * FROM check_query($q$
 SELECT e.kind, count(*) FILTER (WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.document -> 'parts') AS o(category text, val text, score float8, dir_a text)
   WHERE o.category = CASE e.kind WHEN 'a' THEN 'catg_l' ELSE 'catg_a' END)) FROM facts f JOIN dim_a e ON e.id = f.dim_a_id
 GROUP BY e.kind
$q$);
-- EXPLAIN: the test, the lookup it resolves per element, and what the scan runs.
EXPLAIN (COSTS OFF)
SELECT e.kind, count(*) FROM facts f JOIN dim_a e ON e.id = f.dim_a_id
WHERE EXISTS (SELECT 1 FROM LATERAL (
  SELECT (CASE WHEN jsonb_exists(f.document, 'flag_a') THEN o.category ELSE m.derived_category END) AS category
  FROM jsonb_to_recordset(f.document -> 'parts') AS o(category text, val text, score float8, dir_a text)
  LEFT JOIN LATERAL (SELECT lm.derived_category FROM mappings lm WHERE lm.kind = e.kind AND lm.category = o.category AND lm.val = o.val
    AND lm.derived_category IS NOT NULL AND NOT jsonb_exists(f.document, 'flag_a') LIMIT 1) m ON true
  WHERE o.score IS NOT NULL) x WHERE x.category IN ('catg_j', 'catg_b'))
GROUP BY e.kind;
-- Errors come from PostgreSQL's evaluation, for the rows and elements it reaches: an expression that may raise keeps the normal plan, and the
-- row that raises is the same in both. The element that raises is after the one that passes in the rows below, which EXISTS never evaluates.
CREATE TABLE raising (id int, dim_a_id int, document jsonb);
INSERT INTO raising
SELECT i, i % 52, jsonb_build_object('parts', jsonb_build_array(jsonb_build_object('category', 'catg_l', 'val', '1'),
  jsonb_build_object('category', 'catg_a', 'val', CASE WHEN i % 1000 = 0 THEN 'x' ELSE '2' END)))
FROM generate_series(1, 20000) i;
CREATE INDEX raising_col ON raising USING sift_col (id, dim_a_id, document) WITH (paths = 'document.parts[]{category text,val text}');
VACUUM (FREEZE, ANALYZE) raising;
CREATE FUNCTION check_error(q text) RETURNS TABLE (pushed bool, same bool, message text) LANGUAGE plpgsql AS $$
DECLARE on_msg text; off_msg text; line text;
BEGIN
  SET LOCAL sift.enable_agg = off;
  BEGIN EXECUTE q; off_msg := 'no error'; EXCEPTION WHEN OTHERS THEN off_msg := SQLERRM; END;
  SET LOCAL sift.enable_agg = on;
  BEGIN EXECUTE q; on_msg := 'no error'; EXCEPTION WHEN OTHERS THEN on_msg := SQLERRM; END;
  pushed := false;
  FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP pushed := pushed OR line ~ 'Custom Scan \(Sift (Aggregate|Ordered Scan|Streaming Aggregate|Two-Level Aggregate|Top-N|Window|Distinct On|Join Filter|Hash Join|As-Of Join|Join Key Aggregate|Scope Scan|Scope Summary)\)'; END LOOP;
  same := on_msg = off_msg;
  message := on_msg;
  RETURN NEXT;
END $$;
-- A hash join can read the nullable input for a NULL calendar key. A merge join can skip it altogether.
BEGIN;
UPDATE facts SET document = '{"parts":{}}' WHERE id = 1;
DO $$
DECLARE q text := $q$
 SELECT d.day, count(f.id) FROM days_dup d
 LEFT JOIN (SELECT f.id, f.day FROM facts f JOIN dim_a e ON e.id = f.dim_a_id
   WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.document -> 'parts') AS o(category text, val text, score float8, dir_a text)
     WHERE o.category = CASE e.kind WHEN 'a' THEN 'catg_l' ELSE 'catg_a' END)) f ON f.day = d.day
 GROUP BY d.day ORDER BY d.day$q$;
  join_type text;
  calendar text;
BEGIN
  FOREACH calendar IN ARRAY ARRAY['unmatched', 'null', 'empty'] LOOP
    CASE calendar
      WHEN 'unmatched' THEN UPDATE days_dup SET day = DATE '2027-01-01';
      WHEN 'null' THEN UPDATE days_dup SET day = NULL;
      WHEN 'empty' THEN DELETE FROM days_dup;
    END CASE;
    FOREACH join_type IN ARRAY ARRAY['hash', 'merge'] LOOP
      PERFORM set_config('enable_hashjoin', (join_type = 'hash')::text, true);
      PERFORM set_config('enable_mergejoin', (join_type = 'merge')::text, true);
      IF NOT (SELECT same FROM check_error(q)) THEN
        RAISE EXCEPTION 'recordset error differs for % join and % calendar', join_type, calendar;
      END IF;
    END LOOP;
  END LOOP;
END $$;
ROLLBACK;
-- the cast reaches the element that raises (no element of the row passes before it)
SELECT * FROM check_error($q$
 SELECT e.kind, count(*) FROM raising r JOIN dim_a e ON e.id = r.dim_a_id
 WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(r.document -> 'parts') AS o(category text, val text)
   WHERE o.val::int > 100 AND o.category <> e.kind) GROUP BY e.kind
$q$);
-- the first element passes: the second, which raises, is not evaluated
SELECT * FROM check_error($q$
 SELECT e.kind, count(*) FROM raising r JOIN dim_a e ON e.id = r.dim_a_id
 WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(r.document -> 'parts') AS o(category text, val text)
   WHERE (o.category = 'catg_l' OR o.val::int > 0) AND e.kind IS DISTINCT FROM 'zz') GROUP BY e.kind
$q$);
-- the row that raises is dropped by another condition before the test
SELECT * FROM check_error($q$
 SELECT e.kind, count(*) FROM raising r JOIN dim_a e ON e.id = r.dim_a_id
 WHERE r.id % 1000 <> 0 AND EXISTS (SELECT 1 FROM jsonb_to_recordset(r.document -> 'parts') AS o(category text, val text)
   WHERE o.val::int > 100 AND o.category <> e.kind) GROUP BY e.kind
$q$);
-- A CASE of constants over the joined table beside an unnest of the row: a test of the row for each constant, the CASE over their answers a condition of the
-- pairs; with no ELSE the NULL of no branch passes no element, and a searched CASE may read the row too.
SELECT * FROM check_query($q$
 SELECT r.key, count(*) AS n, count(DISTINCT f.id) AS items, avg(r.value::float8) AS mean FROM facts f JOIN dim_a e ON e.id = f.dim_a_id CROSS JOIN LATERAL jsonb_each(f.metrics) r
 WHERE f.id > 100 AND EXISTS (SELECT 1 FROM jsonb_to_recordset(f.document -> 'parts') AS o(category text, val text, score float8, dir_a text)
   WHERE o.score IS NOT NULL AND o.category = CASE e.kind WHEN 'a' THEN 'catg_l' ELSE 'catg_a' END)
 GROUP BY r.key
$q$);
-- The CASE beside a map unnest needs separate element streams.
SELECT pushed AS expected_push, eligible AS expected_eligibility, differences
FROM check_query($q$
 SELECT e.kind, r.key, count(*) AS n FROM facts f JOIN dim_a e ON e.id = f.dim_a_id CROSS JOIN LATERAL jsonb_each(f.metrics) r
 WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.document -> 'parts') AS o(category text, val text, score float8, dir_a text)
   WHERE o.category = CASE e.kind WHEN 'a' THEN 'catg_l' END)
 GROUP BY 1, 2
$q$);
SELECT pushed AS expected_push, eligible AS expected_eligibility, differences
FROM check_query($q$
 SELECT e.kind, r.key, count(*) AS n FROM facts f JOIN dim_a e ON e.id = f.dim_a_id CROSS JOIN LATERAL jsonb_each(f.metrics) r
 WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.document -> 'parts') AS o(category text, val text, score float8, dir_a text)
   WHERE o.dir_a = CASE WHEN e.kind IS NULL THEN 'flat' WHEN e.kind = 'a' AND f.id > 15000 THEN 'up' ELSE 'down' END)
 GROUP BY 1, 2
$q$);
-- the same over rows whose list is no array: a row the join drops raises nothing, a row it keeps raises, with or without pairs of its unnest
CREATE TABLE dirty_facts AS SELECT id, dim_a_id, document, metrics FROM facts WHERE id <= 2000;
INSERT INTO dirty_facts VALUES (90001, 50, '{"parts": "x"}', '{"m_total": 1}');
CREATE INDEX dirty_facts_col ON dirty_facts USING sift_col (id, dim_a_id, document, metrics) WITH (paths = 'document.parts[]{category text,val text,score float8,dir_a text}, metrics.* float8');
VACUUM (FREEZE, ANALYZE) dirty_facts;
CREATE FUNCTION dq() RETURNS text LANGUAGE sql AS $f$
 SELECT 'SELECT r.key, count(*) AS n FROM dirty_facts f JOIN dim_a e ON e.id = f.dim_a_id CROSS JOIN LATERAL jsonb_each(f.metrics) r
  WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.document -> $$parts$$) AS o(category text, val text, score float8, dir_a text)
   WHERE o.category = CASE e.kind WHEN $$a$$ THEN $$catg_l$$ ELSE $$catg_a$$ END) GROUP BY r.key'
$f$;
SELECT 'dropped by the join' AS dirty_row, pushed AS expected_push, same, message FROM check_error(dq());
INSERT INTO dirty_facts VALUES (90002, 4, '{"parts": "x"}', '{}');
SELECT 'kept, no pair' AS dirty_row, pushed AS expected_push, same, message FROM check_error(dq());
UPDATE dirty_facts SET metrics = '{"m_total": 1}' WHERE id = 90002;
SELECT 'kept' AS dirty_row, pushed AS expected_push, same, message FROM check_error(dq());
DROP FUNCTION check_query(text), check_error(text), dq();
DROP TABLE facts, raising, dirty_facts, dim_a, mappings, dates, days_dup;
