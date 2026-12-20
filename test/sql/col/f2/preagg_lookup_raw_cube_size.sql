\set ECHO none
\set ON_ERROR_STOP on
\pset format unaligned
\pset tuples_only on
SET client_min_messages = warning;
CREATE EXTENSION pg_sift;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET work_mem = '32MB';
SET maintenance_work_mem = '64MB';

CREATE SCHEMA raw_cube_sz;
SET search_path = raw_cube_sz, public;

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

CREATE TABLE dim_entity (
  id int PRIMARY KEY,
  kind text NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO dim_entity SELECT i, 'k' || (i % 4) FROM generate_series(1, 32) i;
CREATE INDEX dim_entity_col ON dim_entity USING sift_col (id, kind) WITH (track_changes = id);

CREATE TABLE dim_rules (
  id int PRIMARY KEY,
  flags int[],
  kind text NOT NULL,
  tag text NOT NULL,
  code text NOT NULL,
  label text,
  band text
) WITH (autovacuum_enabled = false);
INSERT INTO dim_rules
SELECT i, NULL::int[], 'k' || (i % 4),
       't' || ((i / 4) % 16), 'c' || ((i / 64) % 32),
       'lbl' || ((i / 4) % 4), 'bnd' || ((i / 64) % 6)
FROM generate_series(1, 2048) i;
CREATE UNIQUE INDEX dim_rules_uniq ON dim_rules (COALESCE(flags, '{}'::int[]), kind, tag, code);
CREATE INDEX dim_rules_j ON dim_rules USING sift_col (id) WITH (track_changes = id);

CREATE TABLE facts (
  id bigint PRIMARY KEY,
  entity_id int NOT NULL,
  event_date date NOT NULL,
  inactive timestamp,
  doc jsonb NOT NULL
) WITH (autovacuum_enabled = false);
INSERT INTO facts
SELECT i, 1 + (i % 32), date '2025-01-01' + ((i * 7) % 180), NULL,
  jsonb_build_object('items', jsonb_build_array(
    jsonb_build_object('tag', 't' || (i % 16), 'code', 'c' || ((i * 5) % 32), 'flag', CASE WHEN i % 3 = 0 THEN 'pos' ELSE 'neg' END, 'val', (5 + (i % 6))::float8),
    jsonb_build_object('tag', 't' || ((i + 5) % 16), 'code', 'c' || (((i + 11) * 5) % 32), 'flag', CASE WHEN i % 2 = 0 THEN 'pos' ELSE 'neu' END, 'val', (4 + ((i + 2) % 7))::float8),
    jsonb_build_object('tag', 't' || ((i + 11) % 16), 'code', 'c' || (((i + 19) * 5) % 32), 'flag', 'pos', 'val', (6 + ((i + 3) % 5))::float8)
  ))
FROM generate_series(1, 8192) i;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, inactive, doc)
  WITH (key_order = 'entity_id, event_date',
        paths = 'doc.fixed astext, doc.items[]{tag astext, code astext, flag astext, val float8}',
        preagg = 'off');

VACUUM (FREEZE, ANALYZE) dim_entity, dim_rules, facts;

SELECT $$entity_id -> dim_entity(id, kind) | dim_rules(kind, tag=tag, code=code) -> (label, band) where COALESCE(flags, '{}'::int[]) = '{}'::int[] AND label IS NOT NULL bypass doc.fixed$$ AS lookup \gset

-- 1. Multi-cube per_fact granularity=granule preagg: no raw_cube bloat and no excessive part shattering
CREATE INDEX pa_pf_gran ON facts USING sift_preagg (entity_id, event_date)
  WITH (base = facts_col, unnest = 'doc.items', dims = 'label, band',
        measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
        element_enum = flag, list_lookup = :'lookup', granularity = granule)
  WHERE inactive IS NULL;

-- 2. Multi-cube additive granularity=granule preagg: deduplicated raw_cube, bounded size
CREATE INDEX pa_add_gran ON facts USING sift_preagg (entity_id, event_date)
  WITH (base = facts_col, unnest = 'doc.items', dims = 'label, band',
        measures = 'avg(val), count(val), sum(val)',
        list_lookup = :'lookup', granularity = granule)
  WHERE inactive IS NULL;

-- 3. granularity=part under tight maintenance_work_mem: multi-batch flush, no empty granules
SET maintenance_work_mem = '1MB';
CREATE INDEX pa_part_tight ON facts USING sift_preagg (entity_id, event_date)
  WITH (base = facts_col, unnest = 'doc.items', dims = 'label, band',
        measures = 'avg(val), count(val), buckets(val, 6.0, 8.0), per_fact',
        element_enum = flag, list_lookup = :'lookup', granularity = part)
  WHERE inactive IS NULL;
SET maintenance_work_mem = '64MB';

SELECT $$
WITH chosen AS MATERIALIZED (
  SELECT id, kind FROM dim_entity WHERE id <= 8
),
raw_items AS (
  SELECT f.id AS fact_id, f.entity_id, e.kind,
         item->>'tag' AS tag, item->>'code' AS code, (item->>'val')::float8 AS val
  FROM facts f JOIN chosen e ON e.id = f.entity_id
  CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') item
  WHERE f.inactive IS NULL AND f.event_date BETWEEN date '2025-02-01' AND date '2025-04-30'
),
mapped AS (
  SELECT r.fact_id, r.entity_id, m.label, m.band, r.val
  FROM raw_items r
  LEFT JOIN LATERAL (
    SELECT dr.label, dr.band FROM dim_rules dr
    WHERE COALESCE(dr.flags, '{}'::int[]) = '{}'::int[]
      AND dr.kind = r.kind AND dr.tag = r.tag AND dr.code = r.code
    LIMIT 1
  ) m ON true
  WHERE m.label IS NOT NULL
),
per_fact AS (
  SELECT fact_id, entity_id, label, band, avg(val) AS fact_avg, count(val) AS fact_cnt
  FROM mapped GROUP BY fact_id, entity_id, label, band
)
SELECT label, band, round(avg(fact_avg)::numeric, 6) AS avg_val,
       sum(fact_cnt)::bigint AS total_items, count(DISTINCT fact_id)::bigint AS total_facts
FROM per_fact GROUP BY label, band ORDER BY label, band
$$ AS q_pf \gset

SELECT $$
WITH chosen AS MATERIALIZED (
  SELECT id, kind FROM dim_entity WHERE id <= 8
),
raw_items AS (
  SELECT f.id AS fact_id, f.entity_id, e.kind,
         item->>'tag' AS tag, item->>'code' AS code, (item->>'val')::float8 AS val
  FROM facts f JOIN chosen e ON e.id = f.entity_id
  CROSS JOIN LATERAL jsonb_array_elements(f.doc->'items') item
  WHERE f.inactive IS NULL AND f.event_date BETWEEN date '2025-02-01' AND date '2025-04-30'
),
mapped AS (
  SELECT r.entity_id, m.label, m.band, r.val
  FROM raw_items r
  LEFT JOIN LATERAL (
    SELECT dr.label, dr.band FROM dim_rules dr
    WHERE COALESCE(dr.flags, '{}'::int[]) = '{}'::int[]
      AND dr.kind = r.kind AND dr.tag = r.tag AND dr.code = r.code
    LIMIT 1
  ) m ON true
  WHERE m.label IS NOT NULL
)
SELECT label, band, round(sum(val)::numeric, 6) AS sum_val, count(val)::bigint AS cnt_val
FROM mapped GROUP BY label, band ORDER BY label, band
$$ AS q_add \gset

-- Check size ratios (per_fact granule must be <= 2.2x base, additive <= 1.25x base;
-- on base before fix per_fact is 3.25x and additive is 1.50x due to 3x duplicate raw cubes)
SELECT 'pf_gran_size_ok',
       pg_relation_size('pa_pf_gran') * 10 <= pg_relation_size('facts_col') * 22,
       (SELECT count(*) FROM sift.parts('pa_pf_gran')) <= 2,
       (SELECT count(*) FROM sift.check('pa_pf_gran')) = 0,
       pg_temp.check_parity(:'q_pf');

SELECT 'add_gran_size_ok',
       pg_relation_size('pa_add_gran') * 100 <= pg_relation_size('facts_col') * 125,
       (SELECT count(*) FROM sift.parts('pa_add_gran')) <= 2,
       (SELECT count(*) FROM sift.check('pa_add_gran')) = 0,
       pg_temp.check_parity(:'q_add');

-- Tight maintenance_work_mem granularity=part must flush multiple batches so every granule is populated,
-- storing no more than the granule-grain cube of the same spec plus the dictionaries each record repeats
SELECT 'part_tight_ok',
       (SELECT count(*) FROM sift.parts('pa_part_tight')) >= 2,
       (SELECT sum(granules) FROM sift.parts('pa_part_tight')) = (SELECT sum(granules) FROM sift.parts('facts_col')),
       (SELECT sum(rows) FROM sift.parts('pa_part_tight')) = 8192,
       (SELECT count(*) FROM sift.check('pa_part_tight')) = 0,
       (SELECT sum(bytes) FROM sift.parts('pa_part_tight')) * 4 <= (SELECT sum(bytes) FROM sift.parts('pa_pf_gran')) * 5;

CREATE FUNCTION pg_temp.check_stored_no_raw_fallback(q text) RETURNS boolean LANGUAGE plpgsql AS $$
DECLARE
  r record;
  txt text := '';
BEGIN
  IF current_setting('server_version_num')::int < 180000 THEN
    RETURN true;
  END IF;
  FOR r IN EXECUTE 'EXPLAIN (ANALYZE, SIFT) ' || q LOOP
    txt := txt || E'\n' || r."QUERY PLAN";
  END LOOP;
  RETURN txt ~ 'Decode Bytes: 0 bytes compressed, 0 bytes decoded';
END $$;

SELECT $$
WITH active AS NOT MATERIALIZED (
  SELECT f.id, f.entity_id, e.kind, f.doc
  FROM facts f JOIN dim_entity e ON e.id = f.entity_id
  WHERE f.inactive IS NULL AND f.event_date BETWEEN date '2025-02-01' AND date '2025-04-30'
), expanded AS NOT MATERIALIZED (
  SELECT f.id, f.entity_id,
         CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.tag ELSE r.label END AS label,
         CASE WHEN jsonb_exists(f.doc, 'fixed') THEN i.code ELSE r.band END AS band,
         i.flag, i.val
  FROM active f
  CROSS JOIN LATERAL jsonb_to_recordset(f.doc -> 'items') i(tag text, code text, flag text, val float8)
  LEFT JOIN LATERAL (
    SELECT label, band FROM dim_rules m
    WHERE COALESCE(m.flags, '{}'::int[]) = '{}'::int[] AND m.label IS NOT NULL
      AND m.kind = f.kind AND m.tag = i.tag AND m.code = i.code
      AND NOT jsonb_exists(f.doc, 'fixed')
    LIMIT 1
  ) r ON true
  WHERE i.val IS NOT NULL
)
SELECT label, band, round(avg(val)::numeric, 6) AS avg_val,
       count(*) FILTER (WHERE flag = 'pos') AS cnt_pos,
       count(DISTINCT id) AS cnt_id
FROM expanded WHERE label IS NOT NULL
GROUP BY 1, 2
ORDER BY 1, 2
$$ AS q_stored \gset

-- Verify granularity=part answers the query with stored preagg and exact parity (no empty granules)
DROP INDEX pa_pf_gran;
SELECT 'part_tight_parity',
       pg_temp.check_parity(:'q_stored'),
       pg_temp.check_stored_no_raw_fallback(:'q_stored');

-- Update a lookup rule and verify additive raw_cube remap + part_tight refresh maintain exact parity
UPDATE dim_rules SET label = 'lbl_new' WHERE tag = 't0' AND code = 'c0';
SELECT sift.maintain('pa_add_gran') IS NOT NULL;
SELECT sift.maintain('pa_part_tight') IS NOT NULL;
SELECT 'after_lookup_update',
       (SELECT count(*) FROM sift.check('pa_add_gran')) = 0,
       (SELECT count(*) FROM sift.check('pa_part_tight')) = 0,
       pg_temp.check_parity(:'q_add'),
       pg_temp.check_parity(:'q_pf');

DROP SCHEMA raw_cube_sz CASCADE;
DROP EXTENSION pg_sift;
