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

-- A row whose cast raises: rf 90001 joins a dimension but fails the WHERE test of its elements, rf 90002 has no dimension
SET client_min_messages = warning;
CREATE TABLE rdims (id int PRIMARY KEY, kind text, score float8);
INSERT INTO rdims SELECT g, 'k' || g % 3, g % 9 + 1 FROM generate_series(1, 40) g;
CREATE TABLE rf (id int, dim_id int, metrics jsonb, items jsonb);
INSERT INTO rf SELECT i, 1 + i % 40, jsonb_build_object('main', i % 9 + 1), CASE WHEN i % 3 = 0 THEN '[{"kind": "x"}]'::jsonb ELSE '[{"kind": "y"}]'::jsonb END
FROM generate_series(1, 30000) i;
INSERT INTO rf VALUES (90001, 1, '{"main": "bad"}', '[{"kind": "y"}]'), (90002, 999, '{"main": "bad"}', '[{"kind": "x"}]');
CREATE INDEX rf_col ON rf USING sift_col (id, dim_id, metrics, items) WITH (paths = 'metrics.* float8, items[]{kind text}');
VACUUM (FREEZE, ANALYZE) rf, rdims;
-- the test of the WHERE drops the row before its cast in the key
SELECT * FROM check_query('WHERE path test drops a raising row', $q$
 SELECT CASE WHEN (f.metrics ->> 'main')::float8 > 6 THEN 'hi' ELSE 'lo' END AS band, count(*) FROM rf f JOIN rdims d ON d.id = f.dim_id
 WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind == "x")') GROUP BY 1
$q$);
SELECT * FROM check_query('WHERE EXISTS drops a raising row', $q$
 SELECT CASE WHEN (f.metrics ->> 'main')::float8 > 6 THEN 'hi' ELSE 'lo' END AS band, count(*) FROM rf f JOIN rdims d ON d.id = f.dim_id
 WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.items) AS e(kind text) WHERE e.kind = 'x') GROUP BY 1
$q$);
-- a value computed from the cast of a row the join keeps raises the cast's error, not its own on the NULL; a row the join drops raises neither
SELECT * FROM check_query('derivation of a LEFT JOIN row, path FILTER', $q$
 SELECT d.kind, sum(100 / num_nonnulls((f.metrics ->> 'main')::float8)), count(f.id) FILTER (WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind == "x")'))
 FROM rf f LEFT JOIN rdims d ON d.id = f.dim_id WHERE f.id <> 90001 GROUP BY 1
$q$);
SELECT * FROM check_query('derivation of a LEFT JOIN row', $q$
 SELECT d.kind, sum(100 / num_nonnulls((f.metrics ->> 'main')::float8)), count(*) FROM rf f LEFT JOIN rdims d ON d.id = f.dim_id WHERE f.id <> 90001 GROUP BY 1
$q$);
SELECT * FROM check_query('derivation of a row the join drops', $q$
 SELECT d.kind, sum(100 / num_nonnulls((f.metrics ->> 'main')::float8)), count(*) FROM rf f JOIN rdims d ON d.id = f.dim_id WHERE f.id <> 90001 GROUP BY 1
$q$);
-- A non-first raising join key beside a nullable/indexed column key keeps the normal plan: PG can skip the raising key on NULL/non-matching earlier keys (error parity still holds)
SELECT * FROM check_query('cast join key beside a column key', $q$
 SELECT d.kind, count(*) FROM rf f JOIN rdims d ON d.id = f.dim_id AND d.score = (f.metrics ->> 'main')::float8 WHERE f.id <> 90001 GROUP BY 1
$q$);
SELECT * FROM check_query('cast join key beside a column key, path FILTER', $q$
 SELECT d.kind, count(*) FILTER (WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind == "x")')) FROM rf f JOIN rdims d ON d.id = f.dim_id AND d.score = (f.metrics ->> 'main')::float8
 WHERE f.id <> 90001 GROUP BY 1
$q$);
SELECT * FROM check_query('cast join key alone', $q$
 SELECT d.kind, count(*) FROM rf f JOIN rdims d ON d.score = (f.metrics ->> 'main')::float8 WHERE f.id <> 90001 GROUP BY 1
$q$);
-- a parallel scan whose row raises and is dropped by the join keeps every later row of its worker
CREATE TABLE pf (id int, dim_id int, metrics jsonb);
INSERT INTO pf VALUES (1, 999, '{"main": "bad"}');
-- 200000 rows, about 26 granules: the workers each read many morsels after the one that holds the raising row
INSERT INTO pf SELECT i, 1 + i % 40, jsonb_build_object('main', i % 9 + 1) FROM generate_series(2, 200000) i;
CREATE INDEX pf_col ON pf USING sift_col (id, dim_id, metrics) WITH (paths = 'metrics.* float8');
VACUUM (FREEZE, ANALYZE) pf;
SET max_parallel_workers_per_gather = 2;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_index_scan_size = 0;
SET min_parallel_table_scan_size = 0;
SELECT * FROM check_query('parallel star, a dropped raising row', $q$
 SELECT d.kind, avg((f.metrics ->> 'main')::float8), count(*) FROM pf f JOIN rdims d ON d.id = f.dim_id WHERE 100 / f.id >= 0 GROUP BY 1
$q$);
SET max_parallel_workers_per_gather = 0;
RESET parallel_setup_cost;
RESET parallel_tuple_cost;
RESET min_parallel_index_scan_size;
RESET min_parallel_table_scan_size;
-- a WHERE clause of the fact table that may raise runs on the rows the scope of the joined pairs would prune (hash joins: PostgreSQL scans every fact row)
CREATE TABLE tenant_entities (entity_id int NOT NULL, tenant_id int NOT NULL, PRIMARY KEY (entity_id, tenant_id));
INSERT INTO tenant_entities SELECT e, CASE WHEN e <= 100 THEN 7 ELSE 8 END FROM generate_series(1, 1000) e;
CREATE TABLE entities (id int PRIMARY KEY, group_id int NOT NULL);
INSERT INTO entities SELECT e, 1 + e % 7 FROM generate_series(1, 1000) e;
CREATE TABLE events (id bigint PRIMARY KEY, entity_id int NOT NULL, val int NOT NULL);
-- 100000 rows, 100 of each entity in key order: about 12 granules, so a route by the pairs of tenant 7 would prune the one of the raising row
INSERT INTO events SELECT i, 1 + (i - 1) / 100, i % 100 FROM generate_series(1, 100000) i;
CREATE INDEX events_col ON events USING sift_col (id, entity_id, val)
  WITH (key_order = 'entity_id', scope = 'tenant_id: entity_id -> tenant_entities(entity_id, tenant_id)');
VACUUM (FREEZE, ANALYZE) tenant_entities, entities, events;
SET enable_nestloop = off;
SET enable_mergejoin = off;
SELECT * FROM check_query('scope route, raising WHERE', $q$
 SELECT ent.group_id, count(*) FROM events e JOIN tenant_entities p ON p.entity_id = e.entity_id JOIN entities ent ON ent.id = e.entity_id
 WHERE p.tenant_id = 7 AND 100 / (e.id - 99950) > -1000 GROUP BY 1
$q$);
SELECT * FROM check_query('scope members scan, raising WHERE', $q$
 SELECT sum(e.val), count(*) FROM events e JOIN tenant_entities p ON p.entity_id = e.entity_id WHERE p.tenant_id = 7 AND 100 / (e.id - 99950) > -1000
$q$);
SELECT * FROM check_query('scope route, WHERE that raises nothing', $q$
 SELECT ent.group_id, count(*) FROM events e JOIN tenant_entities p ON p.entity_id = e.entity_id JOIN entities ent ON ent.id = e.entity_id
 WHERE p.tenant_id = 7 AND e.val > -1000 GROUP BY 1
$q$);
RESET enable_nestloop;
RESET enable_mergejoin;

-- A row whose read raises, against what the WHERE, the elements and the join drop first: rx 90001 fails the WHERE test, rx 90002 joins no dimension, rx 90003 has no element the
-- lateral keeps; the member n of rx 90002 holds no integer
CREATE TABLE rx (id int, dim_id int, metrics jsonb, items jsonb, tags jsonb);
INSERT INTO rx SELECT i, 1 + i % 40, jsonb_build_object('main', i % 9 + 1),
  CASE WHEN i % 3 = 0 THEN '[{"kind": "x", "n": "1"}]'::jsonb ELSE '[{"kind": "y", "n": "2"}]'::jsonb END, '[{"t": "a"}]'::jsonb
FROM generate_series(1, 30000) i;
INSERT INTO rx VALUES (90001, 1, '{"main": "bad"}', '[{"kind": "y", "n": "1"}]', '{"t": "obj"}'), (90002, 999, '{"main": "bad"}', '[{"kind": "x", "n": "bad"}]', '[{"t": "a"}]'),
  (90003, 2, '{"main": "bad"}', '[{"kind": "z", "n": "1"}]', '[{"t": "a"}]');
CREATE INDEX rx_col ON rx USING sift_col (id, dim_id, metrics, items, tags) WITH (paths = 'metrics.* float8, items[]{kind text, n text}, tags[]{t text}');
VACUUM (FREEZE, ANALYZE) rx;
-- the EXISTS of a FILTER runs on the rows the WHERE keeps
SELECT * FROM check_query('FILTER EXISTS of a row the WHERE drops', $q$
 SELECT d.kind, count(*) FILTER (WHERE EXISTS (SELECT 1 FROM jsonb_to_recordset(f.tags) AS t(t text) WHERE t.t = 'a')) FROM rx f JOIN rdims d ON d.id = f.dim_id
 WHERE jsonb_path_exists(f.items, '$[*] ? (@.kind == "x")') AND f.id <> 90002 GROUP BY 1
$q$);
-- a value computed from a member whose cast raised is computed with the cast: a pair the join drops raises nothing, one it keeps the cast's error
SELECT * FROM check_query('derivation of a raising member the join drops', $q$
 SELECT x ->> 'kind', sum(100 / num_nonnulls((x ->> 'n')::int)) FROM rx f JOIN rdims d ON d.id = f.dim_id CROSS JOIN LATERAL jsonb_array_elements(f.items) x GROUP BY 1
$q$);
SELECT * FROM check_query('derivation of a raising member the join keeps', $q$
 SELECT x ->> 'kind', sum(100 / num_nonnulls((x ->> 'n')::int)) FROM rx f LEFT JOIN rdims d ON d.id = f.dim_id CROSS JOIN LATERAL jsonb_array_elements(f.items) x GROUP BY 1
$q$);
-- the cast of the row is computed after the quals of the element
SELECT * FROM check_query('cast of a row the elements drop', $q$
 SELECT e.kind, avg((f.metrics ->> 'main')::float8), count(*) FROM rx f CROSS JOIN LATERAL jsonb_to_recordset(f.items) AS e(kind text, n text)
 WHERE e.kind IN ('x', 'y') AND f.id NOT IN (90001, 90002) GROUP BY 1
$q$);
-- an expression of the joined rows and a condition of an ON clause that is no key read the cast of a row the join keeps: its error, not one of their own
SELECT * FROM check_query('joined expression of a raising row', $q$
 SELECT d.kind, sum(coalesce(d.score, 1) + 100 / num_nonnulls((f.metrics ->> 'main')::float8)) FROM rx f LEFT JOIN rdims d ON d.id = f.dim_id WHERE f.id = 90002 OR f.id < 100 GROUP BY 1
$q$);
SELECT * FROM check_query('ON inequality of a raising row', $q$
 SELECT d.kind, count(*) FROM rx f LEFT JOIN rdims d ON d.id = f.dim_id AND d.score < (f.metrics ->> 'main')::float8 WHERE f.id = 90003 OR f.id < 100 GROUP BY 1
$q$);
SELECT * FROM check_query('ON inequality of a raising row no key matches', $q$
 SELECT d.kind, count(*) FROM rx f JOIN rdims d ON d.id = f.dim_id AND d.score < (f.metrics ->> 'main')::float8 WHERE f.id = 90002 OR f.id < 100 GROUP BY 1
$q$);
-- an ON condition that is no key reads the cast of a row no key matches: PostgreSQL never evaluates it, so the row joins nothing and counts
SELECT * FROM check_query('ON inequality of a raising row of a LEFT JOIN no key matches', $q$
 SELECT d.kind, count(*) FROM rx f LEFT JOIN rdims d ON d.id = f.dim_id AND d.score < (f.metrics ->> 'main')::float8 WHERE f.id = 90002 OR f.id < 100 GROUP BY 1
$q$);
-- an expression of the joined rows over a member whose cast raised: the cast's error, not one of the expression over its NULL
SELECT * FROM check_query('joined expression of a raising member', $q$
 SELECT d.kind, sum(coalesce(d.score, 1) + 100 / num_nonnulls((x ->> 'n')::int)) FROM rx f LEFT JOIN rdims d ON d.id = f.dim_id CROSS JOIN LATERAL jsonb_array_elements(f.items) x
 GROUP BY 1
$q$);
-- a row whose read raises, read again from the heap beside a lateral: an ON condition that reads it raises the cast's error, and a later join does not hide it
SELECT * FROM check_query('ON computed from a raising row beside a lateral', $q$
 SELECT d.kind, count(*) FROM rx f LEFT JOIN rdims d ON d.id = f.dim_id AND d.score < 100 / num_nonnulls((f.metrics ->> 'main')::float8)
 CROSS JOIN LATERAL jsonb_array_elements(f.items) x WHERE f.id = 90003 OR f.id < 100 GROUP BY 1
$q$);
SELECT * FROM check_query('ON of a raising row beside a lateral, then an inner join', $q$
 SELECT d.kind, count(*) FROM rx f LEFT JOIN rdims d ON d.id = f.dim_id AND d.score < (f.metrics ->> 'main')::float8 JOIN rdims d2 ON d2.id = d.id
 CROSS JOIN LATERAL jsonb_array_elements(f.items) x WHERE f.id = 90003 OR f.id < 100 GROUP BY 1
$q$);
SELECT * FROM check_query('joined expression of a raising row beside a lateral', $q$
 SELECT d.kind, sum(coalesce(d.score, 1) + 100 / num_nonnulls((f.metrics ->> 'main')::float8)) FROM rx f LEFT JOIN rdims d ON d.id = f.dim_id
 CROSS JOIN LATERAL jsonb_array_elements(f.items) x WHERE f.id NOT IN (90001, 90003) GROUP BY 1
$q$);
-- vars that are no object raise even in silent mode; float arithmetic, exp, regexp_replace and the like raise for some values
SELECT * FROM check_query('silent path with vars that are no object', $q$
 SELECT d.kind, count(*) FROM rx f JOIN rdims d ON d.id = f.dim_id WHERE d.id <= 3 AND jsonb_path_exists(f.items, '$[*] ? (@.kind == $k)', '[1]', true) GROUP BY 1
$q$);
SELECT * FROM check_query('float overflow in WHERE beside a join', $q$
 SELECT d.kind, count(*) FROM rx f JOIN rdims d ON d.id = f.dim_id WHERE d.id <= 3 AND f.id::float8 * 1e308 > 0 GROUP BY 1
$q$);
SELECT * FROM check_query('split_part and regexp_replace in WHERE beside a join', $q$
 SELECT d.kind, count(*) FROM rx f JOIN rdims d ON d.id = f.dim_id
 WHERE d.id <= 3 AND split_part(f.items ->> 0, ',', f.id - 1) <> 'q' AND regexp_replace(f.items ->> 0, 'k', 'K', 1, 0, 'i') <> '' GROUP BY 1
$q$);
-- a raising WHERE of the fact table: no join filter nor key aggregate prunes its rows first
SELECT * FROM check_query('join filter, raising WHERE', $q$
 SELECT f.id FROM rx f JOIN rdims d ON d.id = f.dim_id WHERE d.id <= 3 AND (f.metrics ->> 'main')::float8 > 5
$q$);
SELECT * FROM check_query('join key aggregate, raising WHERE', $q$
 SELECT f.dim_id, count(*) FROM rx f JOIN rdims d ON d.id = f.dim_id WHERE d.kind = 'k1' AND (f.metrics ->> 'main')::float8 > 5 GROUP BY 1
$q$);
-- A non-first raising equality in a LEFT JOIN ON beside a nullable/indexed column key keeps the normal plan (error parity still holds)
SELECT * FROM check_query('LEFT JOIN raising ON equality', $q$
 SELECT d.kind, count(*) FROM rx f LEFT JOIN rdims d ON d.id = f.dim_id AND d.score = (f.metrics ->> 'main')::float8 WHERE f.id <> 90001 GROUP BY 1
$q$);
-- ... and so does one written after the period of a LEFT JOIN beside a nullable key (the single-key period + equality without raising cast still runs in the scan)
CREATE TABLE rper (dim int, r int4range, score float8);
INSERT INTO rper SELECT g, int4range(0, 100000), g % 9 + 1 FROM generate_series(1, 40) g;
ANALYZE rper;
SELECT * FROM check_query('LEFT JOIN period, then raising equalities', $q$
 SELECT p.dim, count(*) FROM rx f LEFT JOIN rper p ON p.r @> f.id AND f.dim_id = p.dim AND (f.metrics ->> 'main')::float8 = p.score WHERE f.id <> 90001 GROUP BY 1
$q$);
SELECT * FROM check_query('LEFT JOIN period, then an equality', $q$
 SELECT p.dim, count(*) FROM rx f LEFT JOIN rper p ON p.r @> f.id AND f.dim_id = p.dim WHERE f.id < 1000 GROUP BY 1
$q$);
-- an integer sum that overflows may raise like a cast
SELECT * FROM check_query('overflow in WHERE beside a join', $q$
 SELECT d.kind, count(*) FROM rx f JOIN rdims d ON d.id = f.dim_id WHERE f.id::int8 + 9223372036854775807 > 0 GROUP BY 1
$q$);

-- element key with IS NOT DISTINCT FROM beside a strict fact key in a lateral lookup, in both clause orders
CREATE TABLE dim_two (a int, b int, val int);
INSERT INTO dim_two VALUES (1, 10, 5), (1, NULL, 7), (NULL, 10, 13), (NULL, NULL, 19), (2, 20, 23);
CREATE TABLE facts_two (id int, k1 int, doc jsonb);
INSERT INTO facts_two
SELECT i,
       CASE i % 5 WHEN 0 THEN 1 WHEN 1 THEN 1 WHEN 2 THEN NULL WHEN 3 THEN NULL ELSE 2 END,
       CASE i % 5 WHEN 0 THEN '[{"v": 10}]'::jsonb
                  WHEN 1 THEN '[{"v": null}]'::jsonb
                  WHEN 2 THEN '[{"v": 10}]'::jsonb
                  WHEN 3 THEN '[{"v": null}]'::jsonb
                  ELSE '[{"v": 20}]'::jsonb END
FROM generate_series(1, 6000) i;
CREATE INDEX facts_two_col ON facts_two USING sift_col (id, k1, doc) WITH (paths = 'doc[]{v int}');
VACUUM (FREEZE, ANALYZE) facts_two, dim_two;
SELECT * FROM check_query('elem key IS NOT DISTINCT FROM after strict key', $q$
 SELECT f.k1, e.v, count(*), sum(l.val)
 FROM facts_two f
 CROSS JOIN LATERAL jsonb_to_recordset(f.doc) AS e(v int)
 JOIN LATERAL (SELECT d.val FROM dim_two d WHERE d.a = f.k1 AND d.b IS NOT DISTINCT FROM e.v LIMIT 1) l ON true
 GROUP BY 1, 2
$q$);
SELECT * FROM check_query('elem key IS NOT DISTINCT FROM before strict key', $q$
 SELECT f.k1, e.v, count(*), sum(l.val)
 FROM facts_two f
 CROSS JOIN LATERAL jsonb_to_recordset(f.doc) AS e(v int)
 JOIN LATERAL (SELECT d.val FROM dim_two d WHERE d.b IS NOT DISTINCT FROM e.v AND d.a = f.k1 LIMIT 1) l ON true
 GROUP BY 1, 2
$q$);

SET client_min_messages = warning;
DROP SCHEMA pjc CASCADE;
RESET ALL;
