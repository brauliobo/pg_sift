-- A LATERAL LIMIT 1 lookup with no index order is planned as the first row of each key (DISTINCT ON); sift.agg_force
-- plans it with Sift Distinct On instead of PostgreSQL's Unique. Both plans keep the stored list_lookup granules and the answers.
DO $$ BEGIN IF current_setting('sift.test_create_format1', true) IS NOT NULL THEN PERFORM set_config('sift.test_create_format1', 'off', false); END IF; END $$;
SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;

CREATE SCHEMA list_lookup_forced_coverage;
SET search_path = list_lookup_forced_coverage, public;

CREATE TABLE dim_entity (id int PRIMARY KEY, kind text NOT NULL);
INSERT INTO dim_entity SELECT i, 'k' || (i % 4) FROM generate_series(1, 64) i;
CREATE INDEX dim_entity_col ON dim_entity USING sift_col (id, kind) WITH (track_changes = id);

CREATE TABLE dim_rules (id int PRIMARY KEY, flags int[], kind text NOT NULL, tag text NOT NULL, code text NOT NULL, label text, band text);
INSERT INTO dim_rules
SELECT i, NULL::int[], 'k' || (i % 4), 't' || ((i / 4) % 8), 'c' || ((i / 32) % 16), 'lbl' || ((i / 4) % 4), 'bnd' || ((i / 32) % 8)
FROM generate_series(0, 511) i;
CREATE INDEX dim_rules_journal ON dim_rules USING sift_col (id) WITH (track_changes = id);

CREATE TABLE facts (id bigint PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL, inactive timestamp, doc jsonb NOT NULL);
INSERT INTO facts
SELECT i, 1 + (i % 64), date '2025-01-01' + (i * 5) % 360, NULL,
       jsonb_build_object('items', jsonb_build_array(
           jsonb_build_object('tag', 't' || (i % 8), 'code', 'c' || (i % 16), 'flag', CASE WHEN i % 3 = 0 THEN 'x' ELSE 'y' END,
                              'val', CASE WHEN i % 17 = 0 THEN NULL ELSE (i % 10)::float8 END),
           jsonb_build_object('tag', 't' || ((i + 1) % 8), 'code', 'c' || ((i + 2) % 16), 'flag', 'x', 'val', ((i + 3) % 10)::float8)))
       || CASE WHEN i % 512 = 0 THEN '{"fixed":true}' ELSE '{}' END::jsonb
FROM generate_series(1, 2048) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, inactive, doc)
WITH (key_order = 'entity_id, event_date', paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}', preagg = 'off');

CREATE INDEX facts_items_preagg ON facts USING sift_preagg (entity_id, date_trunc('month'::text, event_date::timestamp))
WITH (base = facts_col, unnest = 'doc.items', dims = 'label, band', element_enum = flag,
      measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
      list_lookup = 'entity_id -> dim_entity(id, kind) | dim_rules(kind, tag=tag, code=code) -> (label, band) where COALESCE(flags, ''{}''::int[]) = ''{}''::int[] AND label IS NOT NULL bypass doc.fixed',
      granularity = part) WHERE inactive IS NULL;
VACUUM (ANALYZE) dim_entity, dim_rules, facts;

CREATE FUNCTION pg_temp.rows_of(q text) RETURNS SETOF text LANGUAGE plpgsql AS $$
BEGIN
    RETURN QUERY EXECUTE 'SELECT row_to_json(t)::text FROM (' || q || ') t';
END$$;

CREATE FUNCTION pg_temp.plan_of(q text) RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE
    j jsonb;
BEGIN
    EXECUTE 'EXPLAIN (ANALYZE, FORMAT JSON, COSTS OFF, TIMING OFF, SUMMARY OFF) ' || q INTO j;
    RETURN j->0->'Plan';
END$$;

CREATE FUNCTION pg_temp.stored_granules(q text) RETURNS boolean LANGUAGE sql AS $$
    WITH RECURSIVE nodes(n) AS (
        SELECT pg_temp.plan_of(q)
        UNION ALL
        SELECT e FROM nodes, jsonb_array_elements(COALESCE(n->'Plans', '[]')) e
    )
    SELECT coalesce(sum((n->>'Pre-Aggregated Granules')::int), 0) > 0 FROM nodes
$$;

CREATE TEMP TABLE probe(q text);
INSERT INTO probe VALUES ($q$
WITH items AS NOT MATERIALIZED (
  SELECT f.id, f.entity_id, date_trunc('month', f.event_date::timestamp) AS period,
         CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.tag ELSE r.label END AS label,
         CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.code ELSE r.band END AS band, i.val
  FROM facts f
  JOIN dim_entity e ON e.id = f.entity_id
  JOIN LATERAL (SELECT tag, code, val FROM jsonb_to_recordset(f.doc['items']) AS x(tag text, code text, val float8) WHERE val IS NOT NULL) i ON true
  LEFT JOIN LATERAL (
    SELECT m.label, m.band FROM dim_rules m
    WHERE COALESCE(m.flags, '{}'::int[]) = '{}'::int[] AND m.label IS NOT NULL
      AND m.kind = e.kind AND m.tag = i.tag AND m.code = i.code AND NOT jsonb_exists(f.doc, 'fixed')
    LIMIT 1) r ON true
  WHERE f.inactive IS NULL)
SELECT entity_id, period, label, band, round(avg(val)::numeric, 6) AS avg_val, count(DISTINCT id) AS facts
FROM (SELECT id, entity_id, period, label, band, avg(val) AS val FROM items WHERE label IS NOT NULL GROUP BY 1, 2, 3, 4, 5) a
GROUP BY 1, 2, 3, 4
$q$);

CREATE TEMP TABLE answers(mode text, r text);
INSERT INTO answers SELECT 'ordinary', pg_temp.rows_of(q) FROM probe;
SELECT 'ordinary' AS mode, pg_temp.stored_granules(q) FROM probe;

SET sift.agg_force = on;
INSERT INTO answers SELECT 'forced', pg_temp.rows_of(q) FROM probe;
SELECT 'forced' AS mode, pg_temp.stored_granules(q) FROM probe;
RESET sift.agg_force;

SET sift.enable_agg = off;
SET sift.enable_scan = off;
INSERT INTO answers SELECT 'postgres', pg_temp.rows_of(q) FROM probe;
RESET sift.enable_agg;
RESET sift.enable_scan;

SELECT a.mode, count(*) > 0 AS rows,
       NOT EXISTS (SELECT r FROM answers WHERE mode = a.mode EXCEPT ALL SELECT r FROM answers WHERE mode = 'postgres')
       AND NOT EXISTS (SELECT r FROM answers WHERE mode = 'postgres' EXCEPT ALL SELECT r FROM answers WHERE mode = a.mode) AS same_as_postgres
FROM answers a WHERE a.mode <> 'postgres' GROUP BY a.mode ORDER BY a.mode;

DROP SCHEMA list_lookup_forced_coverage CASCADE;
