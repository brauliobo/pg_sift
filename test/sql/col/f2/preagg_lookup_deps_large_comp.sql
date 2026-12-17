\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION IF NOT EXISTS pg_sift;
SET jit = off;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET work_mem = '32MB';
SET maintenance_work_mem = '96MB';

CREATE SCHEMA preagg_deps_large;
SET search_path = preagg_deps_large, public;

CREATE TABLE dim_entity (
  id int PRIMARY KEY,
  kind text NOT NULL
);
INSERT INTO dim_entity
SELECT i, 'k' || (i % 4)
FROM generate_series(1, 32) i;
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
  repeat('tag_pad_', 18) || lpad(((i / 4) % 128)::text, 4, '0'),
  repeat('code_pad_', 18) || lpad(((i / 512) % 64)::text, 4, '0'),
  'lbl' || ((i / 4) % 4),
  'bnd' || ((i / 512) % 8)
FROM generate_series(1, 32768) i;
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

-- Batch 1: first half of rows (forms L2 part 1).
INSERT INTO facts
SELECT
  i,
  1 + (i % 32),
  date '2025-07-01' + ((i * 3) % 62),
  NULL,
  jsonb_build_object(
    'items',
    jsonb_build_array(
      jsonb_build_object(
        'tag', repeat('tag_pad_', 18) || lpad((i % 128)::text, 4, '0'),
        'code', repeat('code_pad_', 18) || lpad(((i / 128) % 64)::text, 4, '0'),
        'flag', CASE WHEN i % 3 = 0 THEN 'a' WHEN i % 3 = 1 THEN 'b' ELSE 'c' END,
        'val', (5 + (i % 6))::float8
      ),
      jsonb_build_object(
        'tag', repeat('tag_pad_', 18) || lpad(((i + 37) % 128)::text, 4, '0'),
        'code', repeat('code_pad_', 18) || lpad((((i + 11) * 5) % 64)::text, 4, '0'),
        'flag', CASE WHEN i % 2 = 0 THEN 'a' ELSE 'b' END,
        'val', (4 + ((i + 2) % 7))::float8
      ),
      jsonb_build_object(
        'tag', repeat('tag_pad_', 18) || lpad(((i + 73) % 128)::text, 4, '0'),
        'code', repeat('code_pad_', 18) || lpad((((i + 19) * 7) % 64)::text, 4, '0'),
        'flag', 'a',
        'val', 8.0::float8
      )
    )
  ) || CASE WHEN i % 4096 = 0 THEN '{"fixed":true}' ELSE '{}' END::jsonb
FROM generate_series(1, 12288) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, inactive, doc)
  WITH (
    key_order = 'entity_id, event_date',
    paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}'
  );

CREATE INDEX facts_items_lbl_preagg ON facts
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

-- Batch 2: append second half of rows, then compact/merge into one large L2 part (> 4 MiB raw DEPS).
INSERT INTO facts
SELECT
  i,
  1 + (i % 32),
  date '2025-07-01' + ((i * 3) % 62),
  NULL,
  jsonb_build_object(
    'items',
    jsonb_build_array(
      jsonb_build_object(
        'tag', repeat('tag_pad_', 18) || lpad((i % 128)::text, 4, '0'),
        'code', repeat('code_pad_', 18) || lpad(((i / 128) % 64)::text, 4, '0'),
        'flag', CASE WHEN i % 3 = 0 THEN 'a' WHEN i % 3 = 1 THEN 'b' ELSE 'c' END,
        'val', (5 + (i % 6))::float8
      ),
      jsonb_build_object(
        'tag', repeat('tag_pad_', 18) || lpad(((i + 37) % 128)::text, 4, '0'),
        'code', repeat('code_pad_', 18) || lpad((((i + 11) * 5) % 64)::text, 4, '0'),
        'flag', CASE WHEN i % 2 = 0 THEN 'a' ELSE 'b' END,
        'val', (4 + ((i + 2) % 7))::float8
      ),
      jsonb_build_object(
        'tag', repeat('tag_pad_', 18) || lpad(((i + 73) % 128)::text, 4, '0'),
        'code', repeat('code_pad_', 18) || lpad((((i + 19) * 7) % 64)::text, 4, '0'),
        'flag', 'a',
        'val', 8.0::float8
      )
    )
  ) || CASE WHEN i % 4096 = 0 THEN '{"fixed":true}' ELSE '{}' END::jsonb
FROM generate_series(12289, 24576) i;

VACUUM (FREEZE, ANALYZE) dim_entity, dim_rules, facts;
SELECT sift.maintain('facts_col') \g /dev/null
SELECT sift.maintain('facts_items_lbl_preagg') \g /dev/null

-- Verify merged L2 part stays well compressed (<= 2 MiB instead of > 4.6 MiB uncompressed).
SELECT COALESCE(sum(bytes), 0) <= 2097152 AS compressed_after_merge
FROM sift.parts('facts_items_lbl_preagg'::regclass);

SELECT count(*) AS check_problems
FROM sift.check('facts_items_lbl_preagg'::regclass);

CREATE FUNCTION pg_temp.target_sql() RETURNS text LANGUAGE sql IMMUTABLE AS $fn$
  SELECT $q$
    WITH ents AS MATERIALIZED (
      SELECT id, kind FROM dim_entity WHERE id <= 16
    ),
    mapped AS NOT MATERIALIZED (
      SELECT f.id, f.entity_id,
             CASE WHEN jsonb_exists(f.doc, 'fixed') THEN it.tag ELSE r.label END AS label,
             it.flag, it.val
      FROM facts f JOIN ents e ON e.id = f.entity_id
      CROSS JOIN LATERAL (
        SELECT tag, code, flag, val
        FROM jsonb_to_recordset(f.doc['items']) AS it(tag text, code text, flag text, val float8)
        WHERE val IS NOT NULL
      ) it
      LEFT JOIN LATERAL (
        SELECT label FROM dim_rules
        WHERE COALESCE(flags, '{}'::int[]) = '{}'::int[]
          AND label IS NOT NULL
          AND kind = e.kind AND tag = it.tag AND code = it.code
          AND NOT jsonb_exists(f.doc, 'fixed')
        LIMIT 1
      ) r ON true
      WHERE f.inactive IS NULL AND f.event_date BETWEEN '2025-08-01' AND '2025-08-31'
    ),
    inner_agg AS (
      SELECT id, entity_id, label,
             avg(val) AS score,
             count(id) FILTER (WHERE flag = 'a') AS a_cnt,
             count(id) FILTER (WHERE flag = 'b') AS b_cnt,
             count(id) AS item_cnt
      FROM mapped WHERE label IS NOT NULL
      GROUP BY id, entity_id, label
    )
    SELECT label,
           round(avg(score)::numeric, 6) AS avg_score,
           sum(a_cnt)::bigint AS a_cnt,
           sum(b_cnt)::bigint AS b_cnt,
           sum(item_cnt)::bigint AS item_cnt,
           count(DISTINCT id) AS fact_cnt
    FROM inner_agg
    GROUP BY label
  $q$;
$fn$;

-- Bidirectional EXCEPT ALL parity after merge.
BEGIN ISOLATION LEVEL REPEATABLE READ;
DO $$
DECLARE d bigint;
BEGIN
  SET LOCAL sift.enable_agg = off;
  SET LOCAL sift.enable_scan = off;
  SET LOCAL sift.enable_col_scan = off;
  EXECUTE 'CREATE TEMP TABLE ref_out ON COMMIT DROP AS ' || pg_temp.target_sql();
  SET LOCAL sift.enable_agg = on;
  SET LOCAL sift.enable_scan = on;
  SET LOCAL sift.enable_col_scan = on;
  EXECUTE 'CREATE TEMP TABLE sift_out ON COMMIT DROP AS ' || pg_temp.target_sql();
  SELECT count(*) INTO d FROM (
    (TABLE ref_out EXCEPT ALL TABLE sift_out)
    UNION ALL
    (TABLE sift_out EXCEPT ALL TABLE ref_out)
  ) x;
  IF d <> 0 THEN
    RAISE EXCEPTION 'Parity mismatch: % rows differ', d;
  END IF;
  DROP TABLE ref_out, sift_out;
END$$;
COMMIT;

-- Verify stored preagg arms are used (EXPLAIN (SIFT) guarded for PG 18+).
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
DO $$
DECLARE
  j jsonb;
  sto_arms int := 1;
BEGIN
  IF current_setting('server_version_num')::int >= 180000 THEN
    EXECUTE 'EXPLAIN (ANALYZE, TIMING OFF, SIFT, FORMAT JSON) ' || pg_temp.target_sql() INTO j;
    WITH RECURSIVE nodes(n) AS (
      SELECT j->0->'Plan'
      UNION ALL
      SELECT elem FROM nodes, LATERAL jsonb_array_elements(COALESCE(n->'Plans', '[]'::jsonb)) elem
    )
    SELECT COALESCE(MAX((n->>'Stored Preaggregate Arms')::int), 0)
    INTO sto_arms
    FROM nodes WHERE n->>'Custom Plan Provider' = 'Sift Two-Level Aggregate';
  END IF;
  IF sto_arms < 1 THEN
    RAISE EXCEPTION 'Expected Stored Preaggregate Arms >= 1, got %', sto_arms;
  END IF;
END$$;
COMMIT;

DROP SCHEMA preagg_deps_large CASCADE;
DROP EXTENSION pg_sift;
