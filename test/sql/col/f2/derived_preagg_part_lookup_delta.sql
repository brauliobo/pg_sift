\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET sift.enable_agg = on;
SET sift.enable_scan = on;
SET sift.enable_col_scan = on;
SET sift.agg_force = on;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=128';
SET maintenance_work_mem = '16MB';

CREATE SCHEMA pl_delta;
SET search_path = pl_delta, public;

CREATE FUNCTION pg_temp.check_parity(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
  diff_cnt bigint;
BEGIN
  PERFORM set_config('sift.enable_agg', 'off', true),
          set_config('sift.enable_scan', 'off', true),
          set_config('sift.enable_col_scan', 'off', true);
  EXECUTE 'CREATE TEMP TABLE pg_ref ON COMMIT DROP AS ' || q;
  PERFORM set_config('sift.enable_agg', 'on', true),
          set_config('sift.enable_scan', 'on', true),
          set_config('sift.enable_col_scan', 'on', true);
  EXECUTE 'CREATE TEMP TABLE sift_got ON COMMIT DROP AS ' || q;
  SELECT count(*) INTO diff_cnt FROM (
    (TABLE pg_ref EXCEPT ALL TABLE sift_got)
    UNION ALL
    (TABLE sift_got EXCEPT ALL TABLE pg_ref)
  ) d;
  DROP TABLE pg_ref, sift_got;
  RETURN diff_cnt = 0;
END $$;

CREATE FUNCTION pg_temp.maintain_rescanned(idx regclass) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
  before_rows bigint;
  after_rows bigint;
BEGIN
  SELECT coalesce(value, 0) INTO before_rows
  FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
  PERFORM sift.maintain(idx);
  SELECT coalesce(value, 0) INTO after_rows
  FROM sift.stats(local => true) WHERE name = 'base_rows_rescanned';
  RETURN after_rows - before_rows;
END $$;

CREATE TABLE dim_entity (
  id int PRIMARY KEY,
  kind text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO dim_entity SELECT i, 'k' || (i % 4) FROM generate_series(0, 15) i;

CREATE TABLE dim_rules (
  id int PRIMARY KEY,
  kind text NOT NULL,
  tag text NOT NULL,
  code text NOT NULL,
  label_a text,
  label_b text,
  ids int[]
) WITH (autovacuum_enabled = false);
INSERT INTO dim_rules
SELECT i, 'k' || (i % 4), 't' || (i / 4 % 8), 'c' || (i / 32),
       'a' || (i / 4 % 4), CASE WHEN i % 5 <> 0 THEN 'b' || (i / 32 % 4) END, NULL
FROM generate_series(0, 255) i;
CREATE UNIQUE INDEX dim_rules_key ON dim_rules (kind, tag, code);

CREATE TABLE facts (
  id int PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  doc jsonb NOT NULL,
  inactive timestamp
) WITH (autovacuum_enabled = false);
INSERT INTO facts
SELECT i, i % 16,
       CASE WHEN i < 1024 THEN date '2024-01-15' + (i % 180) ELSE date '2025-01-15' + (i % 30) END,
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('tag', 't' || (i % 8), 'code', 'c' || (i % 8), 'flag', 'x', 'val', (i % 9)::float8),
         jsonb_build_object('tag', 't' || (i % 8), 'code', 'c' || ((i + 1) % 8), 'flag', 'y', 'val', ((i % 9) + 1)::float8)
       )) || CASE WHEN i % 13 = 0 THEN '{"fixed":true}'::jsonb ELSE '{}'::jsonb END,
       NULL
FROM generate_series(0, 1087) i;

VACUUM (FREEZE, ANALYZE) dim_entity, dim_rules, facts;

CREATE INDEX entity_log ON dim_entity USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX rules_log ON dim_rules USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, doc, inactive)
  WITH (key_order = 'entity_id, event_date', time_slice = '1 year',
        paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}',
        preagg = 'off');

SELECT $$entity_id -> dim_entity(id, kind) | dim_rules(kind, tag=tag, code=code) -> (label_a, label_b) where COALESCE(ids, '{}'::int[]) = '{}'::int[] AND label_a IS NOT NULL bypass doc.fixed$$ AS lookup \gset

CREATE INDEX part_lookup ON facts USING sift_preagg (entity_id, date_trunc('month', event_date::timestamp))
  WITH (base = 'facts_col', unnest = 'doc.items', dims = 'label_a, label_b',
        measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
        element_enum = 'flag', list_lookup = :'lookup', granularity = 'part')
  WHERE inactive IS NULL;

SELECT $$
WITH active AS NOT MATERIALIZED (
  SELECT f.id, f.entity_id, e.kind, f.doc
  FROM facts f JOIN dim_entity e ON e.id = f.entity_id
  WHERE f.inactive IS NULL AND f.event_date BETWEEN '2024-01-01' AND '2025-12-31'
), expanded AS NOT MATERIALIZED (
  SELECT f.id, f.entity_id,
         CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.tag ELSE r.label_a END AS a,
         CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.code ELSE r.label_b END AS b,
         i.flag, i.val
  FROM active f
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') i(tag text, code text, flag text, val float8)
  LEFT JOIN LATERAL (
    SELECT label_a, label_b FROM dim_rules m
    WHERE COALESCE(m.ids, '{}'::int[]) = '{}'::int[] AND m.label_a IS NOT NULL
      AND m.kind = f.kind AND m.tag = i.tag AND m.code = i.code
      AND NOT jsonb_exists(f.doc, 'fixed')
    LIMIT 1
  ) r ON true
  WHERE i.val IS NOT NULL
)
SELECT a, b, round(avg(val)::numeric, 6) AS avg_val,
       count(*) FILTER (WHERE flag = 'x') AS cnt_x,
       count(*) FILTER (WHERE flag = 'y') AS cnt_y,
       count(DISTINCT id) AS cnt_id
FROM expanded WHERE a IS NOT NULL
GROUP BY 1, 2
ORDER BY 1, 2
$$ AS q \gset

SELECT 'clean', state, live_rows, dirty_granules,
       (SELECT count(*) FROM sift.check('part_lookup')) = 0 AS check_ok,
       pg_temp.check_parity(:'q') AS parity_ok
FROM sift.status('part_lookup');

-- Single-row update creating a column delta in the multi-granule 2024 part.
UPDATE facts SET inactive = '2026-01-01' WHERE id = 10;

SELECT 'after_update1',
       pg_temp.maintain_rescanned('part_lookup') BETWEEN 1 AND 128 AS one_gran_rescan,
       pg_temp.maintain_rescanned('part_lookup') = 0 AS noop_second;

SELECT 'patched1', state, live_rows, dirty_granules,
       (SELECT count(*) FROM sift.check('part_lookup')) = 0 AS check_ok,
       pg_temp.check_parity(:'q') AS parity_ok
FROM sift.status('part_lookup');

-- Second single-row update in another granule of the same patched part.
UPDATE facts SET inactive = '2026-01-01' WHERE id = 600;

SELECT 'after_update2',
       pg_temp.maintain_rescanned('part_lookup') BETWEEN 1 AND 128 AS one_gran_rescan,
       pg_temp.maintain_rescanned('part_lookup') = 0 AS noop_second;

SELECT 'patched2', state, live_rows, dirty_granules,
       (SELECT count(*) FROM sift.check('part_lookup')) = 0 AS check_ok,
       pg_temp.check_parity(:'q') AS parity_ok
FROM sift.status('part_lookup');

DROP SCHEMA pl_delta CASCADE;
DROP EXTENSION pg_sift_test;
DROP EXTENSION pg_sift;
