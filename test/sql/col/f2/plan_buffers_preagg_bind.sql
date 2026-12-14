\pset format unaligned
SET client_min_messages = warning;
CREATE EXTENSION pg_sift_test CASCADE;
SET sift.async_maintenance = off;
SET max_parallel_workers_per_gather = 0;
SET max_parallel_maintenance_workers = 0;
SET jit = off;
SET timezone = 'UTC';
SET sift.enable_agg = on;
SET sift.test_create_format1 = off;
SET sift.test_limits = 'f2_granule_rows=64';

CREATE TABLE dim_entities (entity_id int PRIMARY KEY, etype text NOT NULL);
CREATE TABLE dim_mappings (
  id int PRIMARY KEY, etype text, cat text, sub text, mapped_cat text, mapped_sub text
);
CREATE TABLE facts (
  id int PRIMARY KEY, entity_id int NOT NULL, event_date date NOT NULL,
  deleted_at timestamp, doc jsonb
);

CREATE INDEX dim_entities_journal ON dim_entities USING sift_col (entity_id) WITH (track_changes = 'entity_id');
CREATE INDEX dim_mappings_journal ON dim_mappings USING sift_col (id) WITH (track_changes = 'id');
CREATE INDEX dim_mappings_key ON dim_mappings (etype, cat, sub);

INSERT INTO dim_entities
SELECT g, CASE WHEN g % 2 = 0 THEN 'a' ELSE 'b' END
FROM generate_series(1, 64) g;

INSERT INTO dim_mappings VALUES
  (1, 'a', 'x', 'a', 'mapped_x', 'one'),
  (2, 'a', 'x', 'b', 'mapped_x', 'two'),
  (3, 'b', 'x', 'a', 'mapped_x', 'one'),
  (4, 'b', 'x', 'b', 'mapped_x', 'two');

-- Scale 1: 16 entities, 4,096 rows (256 rows/entity, 64-row granules)
INSERT INTO facts
SELECT g, 1 + ((g - 1) % 16), DATE '2025-01-01' + ((g / 16) % 59), NULL,
       CASE WHEN g % 7 = 0 THEN '{"mapped":"yes"}'::jsonb ELSE '{}'::jsonb END ||
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', 'x', 'sub', 'a', 'kind', 'hi', 'score', 4 + (g % 6)),
         jsonb_build_object('cat', 'x', 'sub', 'b', 'kind', 'lo', 'score', 5 + (g % 6))))
FROM generate_series(1, 4096) g;

VACUUM (FREEZE, ANALYZE) dim_entities, dim_mappings, facts;

CREATE INDEX facts_col ON facts USING sift_col (id, entity_id, event_date, deleted_at, doc)
WITH (key_order = 'entity_id, event_date',
      time_slice = '1 week',
      paths = 'doc.mapped astext, doc.items[]{cat astext, sub astext, kind astext, score float8}',
      preagg = 'off');

CREATE INDEX facts_items_preagg ON facts
  USING sift_preagg (entity_id, date_trunc('month', event_date::timestamp))
WITH (unnest = 'doc.items', dims = 'mapped_cat, mapped_sub',
      measures = 'avg(score), count(score), buckets(score, 6, 8), per_fact',
      element_enum = 'kind', granularity = 'granule',
      list_lookup = 'entity_id -> dim_entities(entity_id, etype) | dim_mappings(etype, cat=cat, sub=sub) -> (mapped_cat, mapped_sub) where mapped_cat IS NOT NULL bypass doc.mapped')
WHERE deleted_at IS NULL;

CREATE FUNCTION pg_temp.three_arm_query(entity_filter text) RETURNS text LANGUAGE sql AS $body$
SELECT format($query$
WITH periods AS (
  SELECT * FROM (VALUES ('cur', daterange('2025-02-01', '2025-02-28', '[]')),
                        ('prev', daterange('2025-01-01', '2025-01-31', '[]'))) p(period, rng)
),
all_dates AS (SELECT period FROM periods),
base_facts AS NOT MATERIALIZED (
  SELECT f.id, f.entity_id, p.period AS bperiod, e.etype, f.doc
  FROM facts f
  JOIN periods p ON f.event_date <@ p.rng
  JOIN dim_entities e ON e.entity_id = f.entity_id
  WHERE f.deleted_at IS NULL
    AND %s
    AND f.event_date BETWEEN '2025-01-01' AND '2025-02-28'
),
mapped_items AS NOT MATERIALIZED (
  SELECT bf.id, bf.entity_id, bf.bperiod, mi.cat, mi.sub, mi.kind, mi.score
  FROM base_facts bf
  JOIN LATERAL (
    SELECT CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.src_cat ELSE rm.mapped_cat END AS cat,
           CASE WHEN jsonb_exists(bf.doc, 'mapped') THEN it.src_sub ELSE rm.mapped_sub END AS sub,
           it.kind, it.score
    FROM LATERAL (
      SELECT cat AS src_cat, sub AS src_sub, kind, score
      FROM jsonb_to_recordset(bf.doc -> 'items') AS it(cat text, sub text, kind text, score float8)
      WHERE it.score IS NOT NULL
    ) it
    LEFT JOIN LATERAL (
      SELECT mapped_cat, mapped_sub
      FROM dim_mappings
      WHERE mapped_cat IS NOT NULL
        AND dim_mappings.etype = bf.etype
        AND dim_mappings.cat = it.src_cat
        AND dim_mappings.sub = it.src_sub
        AND NOT jsonb_exists(bf.doc, 'mapped')
      LIMIT 1
    ) rm ON true
  ) mi ON true
  WHERE mi.cat IS NOT NULL
),
arms AS (
  SELECT * FROM (
    SELECT * FROM (
      SELECT id, entity_id, bperiod, cat, sub,
             avg(score) AS score,
             count(*) FILTER (WHERE kind = 'hi') AS hi_count,
             count(*) FILTER (WHERE kind = 'lo') AS lo_count,
             count(*) AS items_cnt
      FROM mapped_items
      GROUP BY id, entity_id, bperiod, cat, sub
      UNION ALL
      (SELECT id, entity_id, bperiod, cat, NULL::text AS sub,
              avg(score) AS score,
              count(*) FILTER (WHERE kind = 'hi') AS hi_count,
              count(*) FILTER (WHERE kind = 'lo') AS lo_count,
              count(*) AS items_cnt
       FROM mapped_items
       GROUP BY id, entity_id, bperiod, cat)
    ) AS t1
    UNION ALL
    (SELECT bf.id, bf.entity_id, bf.bperiod, NULL::text AS cat, NULL::text AS sub,
            avg(it.score) AS score,
            count(*) FILTER (WHERE it.kind = 'hi') AS hi_count,
            count(*) FILTER (WHERE it.kind = 'lo') AS lo_count,
            count(*) AS items_cnt
     FROM base_facts bf
     JOIN LATERAL (
       SELECT kind, score
       FROM jsonb_to_recordset(bf.doc -> 'items') AS it(kind text, score float8)
       WHERE it.score IS NOT NULL
     ) it ON true
     GROUP BY bf.id, bf.entity_id, bf.bperiod)
  ) AS t1
)
SELECT a.cat, a.sub, ad.period,
       round(avg(a.score)::numeric, 6) AS avg_score,
       sum(a.hi_count) AS hi_cnt,
       sum(a.lo_count) AS lo_cnt,
       sum(a.items_cnt) AS a_count,
       coalesce(count(DISTINCT a.id), 0) AS c_id
FROM all_dates ad LEFT JOIN arms a ON a.bperiod = ad.period
GROUP BY a.cat, a.sub, ad.period
$query$, entity_filter);
$body$;

CREATE FUNCTION pg_temp.measure_plan_and_exec(
  q text,
  OUT preagg_grans bigint,
  OUT stored_arms bigint,
  OUT plan_bufs bigint,
  OUT exec_bufs bigint,
  OUT heap_reads bigint
) LANGUAGE plpgsql AS $$
DECLARE
  plan jsonb;
  node jsonb;
  h0 bigint;
  h1 bigint;
BEGIN
  SELECT coalesce(heap_blks_read, 0) + coalesce(heap_blks_hit, 0) INTO h0
  FROM pg_statio_user_tables WHERE relname = 'facts';
  EXECUTE 'EXPLAIN (ANALYZE, BUFFERS, TIMING OFF, FORMAT JSON) ' || q INTO plan;
  SELECT coalesce(heap_blks_read, 0) + coalesce(heap_blks_hit, 0) INTO h1
  FROM pg_statio_user_tables WHERE relname = 'facts';
  node := plan->0->'Plan';
  preagg_grans := coalesce((node->>'Pre-Aggregated Granules')::bigint, 0);
  stored_arms := coalesce((node->>'Stored Preaggregate Arms')::bigint, 0);
  plan_bufs := coalesce((plan->0->'Planning'->>'Shared Hit Blocks')::bigint, 0)
             + coalesce((plan->0->'Planning'->>'Shared Read Blocks')::bigint, 0);
  exec_bufs := coalesce((node->>'Shared Hit Blocks')::bigint, 0)
             + coalesce((node->>'Shared Read Blocks')::bigint, 0);
  heap_reads := h1 - h0;
END $$;

CREATE FUNCTION pg_temp.check_parity(q text) RETURNS bigint LANGUAGE plpgsql AS $$
DECLARE
  diff bigint;
BEGIN
  EXECUTE 'CREATE TEMP TABLE pg_temp.r_sift ON COMMIT DROP AS ' || q;
  SET LOCAL sift.enable_agg = off;
  EXECUTE 'CREATE TEMP TABLE pg_temp.r_pg ON COMMIT DROP AS ' || q;
  SET LOCAL sift.enable_agg = on;
  SELECT count(*) INTO diff FROM (
    (SELECT * FROM pg_temp.r_sift EXCEPT ALL SELECT * FROM pg_temp.r_pg)
    UNION ALL
    (SELECT * FROM pg_temp.r_pg EXCEPT ALL SELECT * FROM pg_temp.r_sift)
  ) d;
  DROP TABLE pg_temp.r_sift, pg_temp.r_pg;
  RETURN diff;
END $$;

-- Scale 1 (16 entities, 4,096 rows): parity + measure single-entity
SELECT pg_temp.check_parity(pg_temp.three_arm_query('f.entity_id = 1')) = 0 AS s16_single_parity;

SELECT preagg_grans > 0 AS preagg_used,
       stored_arms = 3 AS all_arms_stored,
       heap_reads = 0 AS zero_heap_reads,
       (current_setting('debug_assertions') = 'on' OR plan_bufs <= 256) AS plan_bufs_ok,
       exec_bufs AS exec_bufs_16
FROM pg_temp.measure_plan_and_exec(pg_temp.three_arm_query('f.entity_id = 1')) \gset
SELECT :'preagg_used'::bool AS s16_single_preagg,
       :'all_arms_stored'::bool AS s16_single_arms,
       :'zero_heap_reads'::bool AS s16_single_zero_heap,
       :'plan_bufs_ok'::bool AS s16_plan_ok;

-- Scale 2: grow unrelated entities 16 -> 64 (4,096 -> 16,384 rows, same 256 rows for entity 1)
INSERT INTO facts
SELECT 4096 + g, 17 + ((g - 1) % 48), DATE '2025-01-01' + ((g / 48) % 59), NULL,
       CASE WHEN g % 7 = 0 THEN '{"mapped":"yes"}'::jsonb ELSE '{}'::jsonb END ||
       jsonb_build_object('items', jsonb_build_array(
         jsonb_build_object('cat', 'x', 'sub', 'a', 'kind', 'hi', 'score', 4 + (g % 6)),
         jsonb_build_object('cat', 'x', 'sub', 'b', 'kind', 'lo', 'score', 5 + (g % 6))))
FROM generate_series(1, 12288) g;

VACUUM (FREEZE, ANALYZE) facts;
DO $$
BEGIN
  PERFORM sift.maintain('facts_col');
  PERFORM sift.maintain('facts_items_preagg');
END $$;

-- Scale 2 single-entity: first plan + repeated plan
SELECT preagg_grans > 0 AS s64_single_preagg,
       stored_arms = 3 AS s64_single_arms,
       heap_reads = 0 AS s64_single_zero_heap,
       plan_bufs AS plan_bufs_1,
       exec_bufs AS exec_bufs_64
FROM pg_temp.measure_plan_and_exec(pg_temp.three_arm_query('f.entity_id = 1')) \gset

SELECT plan_bufs AS plan_bufs_2
FROM pg_temp.measure_plan_and_exec(pg_temp.three_arm_query('f.entity_id = 1')) \gset

SELECT :'s64_single_preagg'::bool AS s64_single_preagg,
       :'s64_single_arms'::bool AS s64_single_arms,
       :'s64_single_zero_heap'::bool AS s64_single_zero_heap,
       (:exec_bufs_64 <= ceil(:exec_bufs_16 * 1.25)) AS single_exec_o1,
       (current_setting('debug_assertions') = 'on' OR :plan_bufs_1 <= 256) AS plan_bufs_1_ok,
       ((current_setting('debug_assertions') = 'on' OR :plan_bufs_2 <= 32) AND :plan_bufs_2 <= :plan_bufs_1) AS plan_bufs_2_cached,
       pg_temp.check_parity(pg_temp.three_arm_query('f.entity_id = 1')) = 0 AS s64_single_parity;

-- Scale 2 multi-entity (5 entities)
SELECT preagg_grans > 0 AS s64_multi_preagg,
       stored_arms = 3 AS s64_multi_arms,
       heap_reads = 0 AS s64_multi_zero_heap,
       (current_setting('debug_assertions') = 'on' OR plan_bufs <= 256) AS s64_multi_plan_ok,
       pg_temp.check_parity(pg_temp.three_arm_query('f.entity_id IN (1, 2, 3, 4, 5)')) = 0 AS s64_multi_parity
FROM pg_temp.measure_plan_and_exec(pg_temp.three_arm_query('f.entity_id IN (1, 2, 3, 4, 5)'));

-- Edge case: nonexistent entity_id must still match PG exactly
SELECT pg_temp.check_parity(pg_temp.three_arm_query('f.entity_id = 999')) = 0 AS missing_entity_parity;

DROP TABLE facts, dim_entities, dim_mappings;
DROP EXTENSION pg_sift_test CASCADE;
DROP EXTENSION pg_sift CASCADE;
