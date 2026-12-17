-- Regression test for delete freshness in granularity=part derived preaggregates:
-- 1. A single pending delete on a key-ordered multi-granule part must not
--    false-positive untouched granules through the 64-bit blk_bloom.
-- 2. After DELETE + VACUUM + sift.maintain() bakes settled DVs into a
--    granularity=part preagg (SIFT_DERIVED_BATCH_DV), queries must serve all
--    granules from stored cubes with exact parity.

SET client_min_messages = warning;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '32MB';
SET maintenance_work_mem = '96MB';

CREATE SCHEMA preagg_part_dv_pend_fresh;
SET search_path = preagg_part_dv_pend_fresh, public;

CREATE TABLE dim_entity (
  id int PRIMARY KEY,
  kind text NOT NULL
);
INSERT INTO dim_entity
SELECT i, 'k' || (i % 4)
FROM generate_series(1, 24) i;
CREATE INDEX dim_entity_col ON dim_entity USING sift_col (id, kind) WITH (track_changes = id);

CREATE TABLE dim_rules (
  id int PRIMARY KEY,
  flags int[],
  kind text NOT NULL,
  tag text NOT NULL,
  code text NOT NULL,
  label text,
  band text
);
INSERT INTO dim_rules
SELECT
  i,
  NULL::int[],
  'k' || (i % 4),
  't' || ((i / 4) % 8),
  'c' || ((i / 32) % 8),
  'lbl' || ((i / 4) % 4),
  'bnd' || ((i / 32) % 4)
FROM generate_series(1, 256) i;
CREATE UNIQUE INDEX dim_rules_expr_uniq
  ON dim_rules (COALESCE(flags, '{}'::int[]), kind, tag, code);
CREATE INDEX dim_rules_journal
  ON dim_rules USING sift_col (id) WITH (track_changes = id);

CREATE TABLE facts (
  id bigint PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  inactive timestamp,
  doc jsonb NOT NULL
);

INSERT INTO facts
SELECT
  i,
  1 + (i % 24),
  date '2025-07-01' + ((i / 24) % 62),
  NULL,
  jsonb_build_object(
    'items',
    jsonb_build_array(
      jsonb_build_object('tag', 't' || (i % 8), 'code', 'c' || ((i / 8) % 8), 'flag', CASE WHEN i % 2 = 0 THEN 'a' ELSE 'b' END, 'val', (6 + (i % 5))::float8),
      jsonb_build_object('tag', 't' || ((i + 1) % 8), 'code', 'c' || (((i / 8) + 1) % 8), 'flag', 'a', 'val', 8.0::float8)
    ),
    'pad', repeat('p', 160)
  ) || CASE WHEN i % 4096 = 0 THEN '{"fixed":true}' ELSE '{}' END::jsonb
FROM generate_series(1, 32768) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, inactive, doc)
  WITH (
    key_order = 'entity_id, event_date',
    paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}'
  );

CREATE INDEX facts_items_part_preagg ON facts
  USING sift_preagg (entity_id, date_trunc('month'::text, event_date::timestamp))
  WITH (
    base = facts_col,
    unnest = 'doc.items',
    dims = label,
    measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
    element_enum = flag,
    list_lookup = 'entity_id -> dim_entity(id, kind) | dim_rules(kind, tag=tag, code=code) -> (label, band) where COALESCE(flags, ''{}''::int[]) = ''{}''::int[] AND label IS NOT NULL bypass doc.fixed',
    granularity = part
  ) WHERE inactive IS NULL;

VACUUM (FREEZE, ANALYZE) dim_entity, dim_rules, facts;

CREATE FUNCTION pg_temp.target_sql() RETURNS text LANGUAGE sql IMMUTABLE AS $fn$
  SELECT $q$
    WITH ents AS MATERIALIZED (
      SELECT id, kind FROM dim_entity WHERE id <= 12
    ),
    base AS NOT MATERIALIZED (
      SELECT f.id, f.entity_id, f.doc, e.kind
      FROM facts f JOIN ents e ON e.id = f.entity_id
      WHERE f.inactive IS NULL AND f.event_date BETWEEN '2025-08-01' AND '2025-08-31'
    ),
    mapped AS NOT MATERIALIZED (
      SELECT b.id, b.entity_id,
             CASE WHEN jsonb_exists(b.doc, 'fixed') THEN it.tag ELSE r.label END AS label,
             it.flag, it.val
      FROM base b
      CROSS JOIN LATERAL (
        SELECT tag, code, flag, val
        FROM jsonb_to_recordset(b.doc['items']) AS it(tag text, code text, flag text, val float8)
        WHERE val IS NOT NULL
      ) it
      LEFT JOIN LATERAL (
        SELECT label FROM dim_rules
        WHERE COALESCE(flags, '{}'::int[]) = '{}'::int[]
          AND label IS NOT NULL
          AND kind = b.kind AND tag = it.tag AND code = it.code
          AND NOT jsonb_exists(b.doc, 'fixed')
        LIMIT 1
      ) r ON true
    ),
    inner_agg AS (
      SELECT id, entity_id, label,
             avg(val) AS score,
             count(id) FILTER (WHERE flag = 'a') AS a_cnt,
             count(id) AS item_cnt
      FROM mapped WHERE label IS NOT NULL
      GROUP BY id, entity_id, label
    )
    SELECT label,
           round(avg(score)::numeric, 6) AS avg_score,
           sum(a_cnt)::bigint AS a_cnt,
           sum(item_cnt)::bigint AS item_cnt,
           count(DISTINCT id) AS fact_cnt
    FROM inner_agg
    GROUP BY label
  $q$;
$fn$;

CREATE FUNCTION pg_temp.check_parity() RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE d bigint;
BEGIN
  SET LOCAL sift.enable_agg = off;
  SET LOCAL sift.enable_scan = off;
  SET LOCAL sift.enable_col_scan = off;
  EXECUTE 'CREATE TEMP TABLE ref_out AS ' || pg_temp.target_sql();
  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  SET LOCAL sift.enable_col_scan = on;
  EXECUTE 'CREATE TEMP TABLE sift_out AS ' || pg_temp.target_sql();
  SELECT count(*) INTO d FROM (
    (TABLE ref_out EXCEPT ALL TABLE sift_out)
    UNION ALL
    (TABLE sift_out EXCEPT ALL TABLE ref_out)
  ) x;
  DROP TABLE ref_out, sift_out;
  RETURN d;
END$$;

CREATE FUNCTION pg_temp.probe_ok(max_raw int, min_sto int) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
  j jsonb;
  raw_g int;
  sto_g int;
BEGIN
  IF current_setting('server_version_num')::int < 180000 THEN
    EXECUTE pg_temp.target_sql();
    RETURN true;
  END IF;
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, SIFT, FORMAT JSON) ' || pg_temp.target_sql() INTO j;
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, SIFT, FORMAT JSON) ' || pg_temp.target_sql() INTO j;
  WITH RECURSIVE nodes(n) AS (
    SELECT j->0->'Plan'
    UNION ALL
    SELECT elem FROM nodes, LATERAL jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
  )
  SELECT COALESCE(SUM((n->'Sift'->'Granules'->>'Scanned')::int), 0),
         COALESCE(SUM((n->'Sift'->'Granules'->>'Answered From Stored Aggregates')::int), 0)
  INTO raw_g, sto_g
  FROM nodes WHERE n->>'Custom Plan Provider' LIKE 'Sift%';
  RETURN raw_g <= max_raw AND sto_g >= min_sto;
END$$;

-- Stage 0: clean baseline (all granules served from stored cubes)
BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT 'clean' AS stage, pg_temp.check_parity() AS diff, pg_temp.probe_ok(0, 4) AS coverage_ok;
COMMIT;

-- Stage 1: 1 pending delete (only the affected granule may fall back to raw)
DELETE FROM facts WHERE id = 100;

BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT 'del1_pend' AS stage, pg_temp.check_parity() AS diff, pg_temp.probe_ok(2, 3) AS coverage_ok;
COMMIT;

-- Stage 2: 200 more deletes + VACUUM + sift.maintain() (settled DV baked in)
DELETE FROM facts WHERE id > 100 AND id <= 300;
VACUUM facts;
SELECT sift.maintain('facts_col'::regclass) IS NOT NULL AS base_maintained;
SELECT sift.maintain('facts_items_part_preagg'::regclass) IS NOT NULL AS preagg_maintained;

BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT 'post_vac_settled_dv' AS stage,
       pg_temp.check_parity() AS diff,
       pg_temp.probe_ok(0, 4) AS coverage_ok,
       (SELECT dead_rows > 0 FROM sift.status() WHERE relation = 'facts_col'::regclass) AS has_settled_dv;
COMMIT;

DROP SCHEMA preagg_part_dv_pend_fresh CASCADE;
RESET search_path;
RESET maintenance_work_mem;
RESET work_mem;
RESET max_parallel_maintenance_workers;
RESET max_parallel_workers_per_gather;
RESET sift.async_maintenance;
RESET jit;
RESET client_min_messages;
