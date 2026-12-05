-- The aggregate scan plans a JSONB mapping read through an inlined CTE, a mapping of jsonb_to_recordset and the other expansions it unnests, the casts of a typed wildcard path in WHERE,
-- GROUP BY and FILTER beside an inner join, and names the refusal of the fact table rather than the cost of a scan of a joined table. Each query runs with the scan off and on.
-- requires: build col
SET client_min_messages = warning;
SET max_parallel_workers_per_gather = 0;
CREATE SCHEMA pjc;
SET search_path = pjc, public;
CREATE TABLE dims (id int PRIMARY KEY, kind text, active bool);
INSERT INTO dims SELECT g, 'k' || g % 3, g % 5 <> 0 FROM generate_series(1, 40) g;
CREATE TABLE periods (period text, range daterange);
INSERT INTO periods VALUES ('p1', '[2026-01-01,2026-01-11)'), ('p2', '[2026-01-11,2026-01-21)');
CREATE TABLE metric_map (dim_id int, raw_key text, mapped_cat text);
INSERT INTO metric_map VALUES (1, 'main', 'primary'), (2, 'side', 'secondary'), (3, 'main', 'primary3');
CREATE TABLE elem_map (kind text, raw_cat text, raw_sub text, mapped_cat text, mapped_sub text);
INSERT INTO elem_map VALUES ('k1', 'a', 'x', 'A', 'X'), ('k1', 'a', 'x', 'A2', 'X2'), ('k2', 'b', NULL, 'B', 'Y'), ('k0', 'a', 'y', 'AY', NULL);
CREATE TABLE facts (id int, dim_id int, event_date date, deleted_at timestamptz, metrics jsonb, items jsonb, notes jsonb);
INSERT INTO facts
SELECT i, 1 + i % 40, date '2026-01-01' + i % 20, CASE WHEN i % 11 = 0 THEN timestamptz '2026-02-01' END,
       CASE i % 7 WHEN 0 THEN '{}'::jsonb WHEN 1 THEN NULL WHEN 2 THEN '{"main": 9, "side": 4}'::jsonb
                  WHEN 3 THEN '{"main": 6.5, "other": 2}'::jsonb ELSE jsonb_build_object('main', i % 10, 'side', i % 7) END,
       CASE WHEN i % 3 = 0 THEN '[{"kind": "x"}, {"kind": "y"}]'::jsonb WHEN i % 3 = 1 THEN '[{"kind": "y"}]'::jsonb END,
       CASE i % 5 WHEN 0 THEN '{"items": [{"cat": "a", "sub": "x"}, {"cat": "b", "sub": null}]}'::jsonb
                  WHEN 1 THEN '{"items": [{"cat": "a", "sub": "y"}], "mapped": true}'::jsonb
                  WHEN 2 THEN '{"items": []}'::jsonb WHEN 3 THEN NULL
                  ELSE '{"items": [{"cat": "z", "sub": "q"}, {"cat": "a", "sub": "x"}]}'::jsonb END
FROM generate_series(1, 6000) i;
-- a document whose key holds no number: on a row the WHERE drops, and on a row the join to dims drops
INSERT INTO facts (id, dim_id, event_date, deleted_at, metrics, items) VALUES
 (90001, 1, '2026-01-05', '2026-02-01', '{"main": "bad"}', '[{"kind": "x"}]'),
 (90002, 999, '2026-01-05', NULL, '{"main": "bad"}', '[{"kind": "x"}]');
CREATE INDEX facts_col ON facts USING sift_col (id, dim_id, event_date, deleted_at, metrics, items, notes)
  WITH (paths = 'metrics.* float8, items[]{kind text}, notes.mapped astext, notes.items[]{cat text, sub text}');
VACUUM (FREEZE, ANALYZE) facts;
ANALYZE dims, periods, metric_map, elem_map;
\ir test/common/sql/agg/base.sql
CREATE FUNCTION check_query(name text, q text) RETURNS TABLE (label text, scan bool, same bool, outcome text) LANGUAGE sql AS $$
  SELECT name, runs_in_scan(q), outcome(q, false) = outcome(q, true), left(outcome(q, true), 90)
$$;
-- the plan with the table scans off, without the lines of 18 that name them
CREATE FUNCTION plan_of(q text) RETURNS SETOF text LANGUAGE plpgsql AS $$
DECLARE line text;
BEGIN
  PERFORM set_config(s, 'off', true) FROM unnest(ARRAY['enable_seqscan', 'enable_indexscan', 'enable_bitmapscan', 'enable_indexonlyscan']) s;
  FOR line IN EXECUTE 'EXPLAIN (COSTS OFF) ' || q LOOP
    CONTINUE WHEN line ~ '^\s*Disabled: true$';
    RETURN NEXT line;
  END LOOP;
END $$;

-- A mapping of jsonb_each read through a CTE that PostgreSQL inlines: the lateral reads the document of the table the CTE selects
SELECT * FROM plan_of($q$
 WITH filtered AS (SELECT f.* FROM facts f JOIN dims d ON d.id = f.dim_id AND d.active WHERE f.deleted_at IS NULL AND f.id < 90000),
 parsed AS (
   SELECT filtered.id, m.cat, (m.val #>> '{}')::float8 AS v FROM filtered
   INNER JOIN LATERAL (SELECT coalesce(map.mapped_cat, r.key) AS cat, r.value AS val FROM jsonb_each(filtered.metrics) AS r(key, value)
                       LEFT JOIN metric_map map ON map.dim_id = filtered.dim_id AND map.raw_key = r.key) m ON true)
 SELECT cat, avg(v), count(DISTINCT id) FROM parsed GROUP BY 1
$q$);
SELECT * FROM check_query('inlined CTE', $q$
 WITH filtered AS (SELECT f.* FROM facts f JOIN dims d ON d.id = f.dim_id AND d.active WHERE f.deleted_at IS NULL AND f.id < 90000),
 parsed AS (
   SELECT filtered.id, m.cat, (m.val #>> '{}')::float8 AS v FROM filtered
   INNER JOIN LATERAL (SELECT coalesce(map.mapped_cat, r.key) AS cat, r.value AS val FROM jsonb_each(filtered.metrics) AS r(key, value)
                       LEFT JOIN metric_map map ON map.dim_id = filtered.dim_id AND map.raw_key = r.key) m ON true)
 SELECT cat, avg(v), count(DISTINCT id) FROM parsed GROUP BY 1
$q$);
-- the same through two CTEs, the inner one selecting a column under another name
SELECT * FROM check_query('nested CTEs', $q$
 WITH base AS (SELECT f.id, f.dim_id, f.metrics AS doc FROM facts f WHERE f.deleted_at IS NULL AND f.id < 90000),
 filtered AS (SELECT b.* FROM base b JOIN dims d ON d.id = b.dim_id),
 parsed AS (
   SELECT filtered.id, m.cat FROM filtered
   INNER JOIN LATERAL (SELECT coalesce(map.mapped_cat, r.key) AS cat FROM jsonb_each(filtered.doc) AS r(key, value)
                       LEFT JOIN metric_map map ON map.dim_id = filtered.dim_id AND map.raw_key = r.key) m ON true)
 SELECT cat, count(*) FROM parsed GROUP BY 1
$q$);
-- a MATERIALIZED CTE and one read twice stay shared copies: the answers are PostgreSQL's
SELECT label, same, outcome FROM check_query('materialized CTE', $q$
 WITH filtered AS MATERIALIZED (SELECT f.* FROM facts f JOIN dims d ON d.id = f.dim_id AND d.active WHERE f.deleted_at IS NULL AND f.id < 90000),
 parsed AS (
   SELECT filtered.id, m.cat, (m.val #>> '{}')::float8 AS v FROM filtered
   INNER JOIN LATERAL (SELECT coalesce(map.mapped_cat, r.key) AS cat, r.value AS val FROM jsonb_each(filtered.metrics) AS r(key, value)
                       LEFT JOIN metric_map map ON map.dim_id = filtered.dim_id AND map.raw_key = r.key) m ON true)
 SELECT cat, avg(v), count(DISTINCT id) FROM parsed GROUP BY 1
$q$);
SELECT label, same, outcome FROM check_query('CTE read twice', $q$
 WITH filtered AS (SELECT f.* FROM facts f WHERE f.deleted_at IS NULL AND f.id < 90000),
 parsed AS (
   SELECT filtered.id, m.cat FROM filtered
   INNER JOIN LATERAL (SELECT coalesce(map.mapped_cat, r.key) AS cat FROM jsonb_each(filtered.metrics) AS r(key, value)
                       LEFT JOIN metric_map map ON map.dim_id = filtered.dim_id AND map.raw_key = r.key) m ON true)
 SELECT cat, count(*), (SELECT count(*) FROM filtered) FROM parsed GROUP BY 1
$q$);
-- a body PostgreSQL does not pull up (DISTINCT) reads no table column for the lateral
SELECT label, same, outcome FROM check_query('distinct CTE', $q$
 WITH filtered AS (SELECT DISTINCT f.id, f.dim_id, f.metrics FROM facts f WHERE f.deleted_at IS NULL AND f.id < 90000),
 parsed AS (
   SELECT filtered.id, m.cat FROM filtered
   INNER JOIN LATERAL (SELECT coalesce(map.mapped_cat, r.key) AS cat FROM jsonb_each(filtered.metrics) AS r(key, value)
                       LEFT JOIN metric_map map ON map.dim_id = filtered.dim_id AND map.raw_key = r.key) m ON true)
 SELECT cat, count(*) FROM parsed GROUP BY 1
$q$);

-- A mapping of the elements of jsonb_to_recordset (a stable function), jsonb_array_elements and jsonb_each_text, in a lateral of the grouping query: NULL keys, no match and two matches
SELECT * FROM plan_of($q$
 SELECT s.cat, s.sub, count(*), count(DISTINCT f.id) FROM facts f JOIN dims d ON d.id = f.dim_id
 INNER JOIN LATERAL (SELECT coalesce(e.mapped_cat, i.cat) AS cat, coalesce(e.mapped_sub, i.sub) AS sub FROM jsonb_to_recordset(f.notes -> 'items') AS i(cat text, sub text)
                     LEFT JOIN elem_map e ON e.kind = d.kind AND e.raw_cat = i.cat AND e.raw_sub = i.sub) s ON true
 WHERE f.deleted_at IS NULL GROUP BY 1, 2
$q$);
SELECT * FROM check_query('recordset mapping', $q$
 SELECT s.cat, s.sub, count(*), count(DISTINCT f.id) FROM facts f JOIN dims d ON d.id = f.dim_id
 INNER JOIN LATERAL (SELECT coalesce(e.mapped_cat, i.cat) AS cat, coalesce(e.mapped_sub, i.sub) AS sub FROM jsonb_to_recordset(f.notes -> 'items') AS i(cat text, sub text)
                     LEFT JOIN elem_map e ON e.kind = d.kind AND e.raw_cat = i.cat AND e.raw_sub = i.sub) s ON true
 WHERE f.deleted_at IS NULL GROUP BY 1, 2
$q$);
SELECT * FROM check_query('recordset mapping by subscript', $q$
 SELECT s.cat, count(*) FROM facts f JOIN dims d ON d.id = f.dim_id
 INNER JOIN LATERAL (SELECT coalesce(e.mapped_cat, i.cat) AS cat FROM jsonb_to_recordset(f.notes['items']) AS i(cat text, sub text)
                     LEFT JOIN elem_map e ON e.kind = d.kind AND e.raw_cat = i.cat) s ON true
 GROUP BY 1
$q$);
SELECT * FROM check_query('array elements mapping', $q$
 SELECT s.cat, count(*) FROM facts f JOIN dims d ON d.id = f.dim_id
 INNER JOIN LATERAL (SELECT coalesce(e.mapped_cat, x ->> 'cat') AS cat FROM jsonb_array_elements(f.notes -> 'items') x
                     LEFT JOIN elem_map e ON e.kind = d.kind AND e.raw_cat = x ->> 'cat') s ON true
 GROUP BY 1
$q$);
SELECT * FROM check_query('each_text mapping', $q$
 SELECT s.cat, count(*), sum(s.v::float8) FROM facts f
 INNER JOIN LATERAL (SELECT coalesce(map.mapped_cat, r.key) AS cat, r.value AS v FROM jsonb_each_text(f.metrics) r
                     LEFT JOIN metric_map map ON map.dim_id = f.dim_id AND map.raw_key = r.key) s ON true
 WHERE f.deleted_at IS NULL AND f.id < 90000 GROUP BY 1
$q$);
-- a LEFT JOIN LATERAL (.. LIMIT 1) lookup of the elements, guarded by a key of the document: no match, one, and two of which LIMIT 1 takes the first
SELECT * FROM check_query('recordset first-row lookup', $q$
 SELECT coalesce(m.mapped_cat, i.cat) AS cat, coalesce(m.mapped_sub, i.sub) AS sub, count(*), count(DISTINCT f.id)
 FROM facts f JOIN dims d ON d.id = f.dim_id
 CROSS JOIN LATERAL jsonb_to_recordset(f.notes['items']) AS i(cat text, sub text)
 LEFT JOIN LATERAL (SELECT e.mapped_cat, e.mapped_sub FROM elem_map e
                    WHERE e.kind = d.kind AND e.raw_cat = i.cat AND e.raw_sub IS NOT DISTINCT FROM i.sub AND NOT jsonb_exists(f.notes, 'mapped')
                    ORDER BY e.mapped_cat LIMIT 1) m ON true
 WHERE f.deleted_at IS NULL GROUP BY 1, 2
$q$);
-- the CTE of the fact rows and the lookup of the elements together
SELECT * FROM check_query('recordset lookup through a CTE', $q$
 WITH filtered AS (SELECT f.*, d.kind FROM facts f JOIN dims d ON d.id = f.dim_id WHERE f.deleted_at IS NULL),
 parsed AS (SELECT filtered.id, coalesce(m.mapped_cat, i.cat) AS cat FROM filtered
            CROSS JOIN LATERAL jsonb_to_recordset(filtered.notes['items']) AS i(cat text, sub text)
            LEFT JOIN LATERAL (SELECT e.mapped_cat FROM elem_map e WHERE e.kind = filtered.kind AND e.raw_cat = i.cat
                               AND NOT jsonb_exists(filtered.notes, 'mapped') ORDER BY e.mapped_cat LIMIT 1) m ON true)
 SELECT cat, count(*), count(DISTINCT id) FROM parsed GROUP BY 1
$q$);

-- The casts of a typed wildcard path: in the WHERE and a FILTER of the same key, the WHERE is tested on every fact row before the join, as PostgreSQL does
SELECT * FROM check_query('WHERE and FILTER cast, rows kept', $q$
 SELECT p.period, avg((f.metrics ->> 'main')::float8), count(f.id) FILTER (WHERE (f.metrics ->> 'main')::float8 >= 8.0)
 FROM facts f JOIN periods p ON f.event_date <@ p.range JOIN dims d ON d.id = f.dim_id
 WHERE f.deleted_at IS NULL AND f.id < 90000 AND (f.metrics ->> 'main')::float8 IS NOT NULL GROUP BY p.period
$q$);
SELECT * FROM check_query('WHERE cast of a row the join drops', $q$
 SELECT p.period, avg((f.metrics ->> 'main')::float8), count(f.id) FILTER (WHERE (f.metrics ->> 'main')::float8 >= 8.0)
 FROM facts f JOIN periods p ON f.event_date <@ p.range JOIN dims d ON d.id = f.dim_id
 WHERE f.deleted_at IS NULL AND (f.metrics ->> 'main')::float8 IS NOT NULL GROUP BY p.period
$q$);
SELECT * FROM check_query('cast of a row the WHERE drops', $q$
 SELECT p.period, avg((f.metrics ->> 'main')::float8), count(f.id) FILTER (WHERE (f.metrics ->> 'main')::float8 >= 8.0)
 FROM facts f JOIN periods p ON f.event_date <@ p.range JOIN dims d ON d.id = f.dim_id
 WHERE f.deleted_at IS NULL AND jsonb_exists(f.metrics, 'main') GROUP BY p.period
$q$);
-- any qual of the fact table that may raise runs on the rows the join drops
SELECT * FROM check_query('division of a row the join drops', $q$
 SELECT d.kind, count(*) FROM facts f JOIN dims d ON d.id = f.dim_id WHERE f.deleted_at IS NULL AND 100 / (f.id - 90002) > -1000 GROUP BY 1
$q$);
SELECT * FROM check_query('division of the rows the join keeps', $q$
 SELECT d.kind, count(*) FROM facts f JOIN dims d ON d.id = f.dim_id WHERE f.deleted_at IS NULL AND 100 / (f.id - 90003) > -1000 GROUP BY 1
$q$);
-- GROUP BY a CASE of the cast beside a FILTER of jsonb_path_exists: the key is computed for the rows that reach the groups through the join
SELECT * FROM plan_of($q$
 SELECT CASE WHEN (f.metrics ->> 'main')::float8 > 6 THEN 'hi' ELSE 'lo' END AS band, count(f.id) FILTER (WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind == "x")'))
 FROM facts f JOIN dims d ON d.id = f.dim_id WHERE f.deleted_at IS NULL AND f.event_date BETWEEN '2026-01-03' AND '2026-01-15' GROUP BY 1
$q$);
SELECT * FROM check_query('CASE key and path FILTER', $q$
 SELECT CASE WHEN (f.metrics ->> 'main')::float8 > 6 THEN 'hi' ELSE 'lo' END AS band, count(f.id) FILTER (WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind == "x")')), count(*)
 FROM facts f JOIN dims d ON d.id = f.dim_id WHERE f.deleted_at IS NULL AND f.event_date BETWEEN '2026-01-03' AND '2026-01-15' GROUP BY 1
$q$);
SELECT * FROM check_query('CASE key of a row a join by an expression drops', $q$
 SELECT CASE WHEN (f.metrics ->> 'main')::float8 > 6 THEN 'hi' ELSE 'lo' END AS band, count(f.id) FILTER (WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind == "x")')), count(*)
 FROM facts f JOIN dims d ON d.id = f.dim_id + 0 WHERE f.deleted_at IS NULL GROUP BY 1
$q$);
SELECT * FROM check_query('CASE key of a row the join keeps', $q$
 SELECT CASE WHEN (f.metrics ->> 'main')::float8 > 6 THEN 'hi' ELSE 'lo' END AS band, count(f.id) FILTER (WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind == "x")')), count(*)
 FROM facts f LEFT JOIN dims d ON d.id = f.dim_id WHERE f.deleted_at IS NULL GROUP BY 1
$q$);
SELECT * FROM check_query('CASE key of a row the WHERE drops', $q$
 SELECT CASE WHEN (f.metrics ->> 'main')::float8 > 6 THEN 'hi' ELSE 'lo' END AS band, count(f.id) FILTER (WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind == "x")')), count(*)
 FROM facts f JOIN dims d ON d.id = f.dim_id WHERE f.dim_id < 100 AND f.id <> 90001 GROUP BY 1
$q$);

-- The refusal of the fact table is named, not the cost of the scan of the joined table that also has a sift_col index
CREATE TABLE dims_big AS SELECT g AS id, 'k' || g % 3 AS kind FROM generate_series(1, 400) g;
CREATE INDEX dims_big_col ON dims_big USING sift_col (id, kind);
CREATE INDEX facts_date ON facts (event_date);
ANALYZE dims_big, facts;
SELECT arm, used, slug, reason FROM sift.explain_why($q$
 SELECT f.event_date, count(*) FROM facts f JOIN dims_big d ON d.id = f.dim_id WHERE f.event_date = '2026-01-03' AND (f.metrics ->> 'side')::int > 1 GROUP BY 1
$q$);
SET sift.explain_refusals = on;
SET client_min_messages = notice;
SELECT f.event_date, count(*) FROM facts f JOIN dims_big d ON d.id = f.dim_id WHERE f.event_date = '2026-01-03' AND (f.metrics ->> 'side')::int > 1 GROUP BY 1;
RESET client_min_messages;
RESET sift.explain_refusals;
-- a fact table the scan plans is priced against the joined one as before
SELECT arm, used, slug FROM sift.explain_why($q$SELECT d.kind, sum(f.id) FROM facts f JOIN dims_big d ON d.id = f.dim_id GROUP BY 1$q$);

SET client_min_messages = warning;
DROP SCHEMA pjc CASCADE;
RESET ALL;
